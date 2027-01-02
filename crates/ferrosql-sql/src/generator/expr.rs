use super::{Expressions, Generator, PushKind, Sql, csv, is_space, prefixed, push_prefixed};
use std::borrow::Cow;

use crate::ast::{
    Ast, DType, FROM_DUCKDB, FROM_SPARK, JSON_ARROW, Kind, LIKE_ESCAPE, NO_LAMBDAS, NodeId, Value,
    WITHOUT_LAMBDAS, str_repr,
};
use crate::dialects::helpers::{generator_format_time, unit_to_str};
use crate::dialects::{Dialect, GeneratorClass};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name, PyScalar};
use crate::log::{Source, log};
use crate::optimizer::annotate_types::{annotate_types, inferred_type};
use crate::optimizer::schema::MappingSchema;
use crate::tokenizer_core::{py_int_valid, py_isspace};

/// What is known about the value a subscript reads.
#[derive(Clone, Copy)]
enum Shape {
    List,
    Typed(NodeId),
    Keyed,
    /// A struct literal, whose fields are looked up one by one.
    Struct(NodeId),
    Untyped,
    Opaque,
}

/// Recursive CTEs, and CTEs which read each other more than once, must end the lookup of a type.
fn spend(budget: &mut u32) -> bool {
    let left = budget.checked_sub(1);
    *budget = left.unwrap_or(0);
    left.is_some()
}

hooks! { expr;
    jsonpathsubscript_sql => jsonpathsubscript_sql_base(this: Value) -> Sql;
    column_parts => column_parts_base(id: NodeId) -> Sql;
    case_sql => case_sql_base(id: NodeId) -> Sql;
    cast_sql => cast_sql_base(id: NodeId, safe_prefix: Option<&str>) -> Sql;
    scope_resolution => scope_resolution_base(this: Value, rhs: String) -> Sql;
    native_dayofweek_sql => native_dayofweek_sql_base(id: NodeId) -> Sql;
    function_name => function_name_base(id: NodeId) -> String;
    extremum_coalesce_sql => extremum_coalesce_sql_base(args: &[Value]) -> Sql;
    in_unnest_op => in_unnest_op_base(id: NodeId) -> Sql;
}

const REAL_TYPES: [DType; 13] = [
    DType::DOUBLE,
    DType::FLOAT,
    DType::BIGDECIMAL,
    DType::DECIMAL,
    DType::DECIMAL32,
    DType::DECIMAL64,
    DType::DECIMAL128,
    DType::DECIMAL256,
    DType::DECFLOAT,
    DType::MONEY,
    DType::SMALLMONEY,
    DType::UDECIMAL,
    DType::UDOUBLE,
];
const TEXT_TYPES: [DType; 8] = [
    DType::CHAR,
    DType::NCHAR,
    DType::NVARCHAR,
    DType::TEXT,
    DType::TINYTEXT,
    DType::MEDIUMTEXT,
    DType::LONGTEXT,
    DType::VARCHAR,
];
pub(crate) const INTEGER_TYPES: [DType; 16] = [
    DType::BIGINT,
    DType::BIGNUM,
    DType::INT,
    DType::INT128,
    DType::INT256,
    DType::MEDIUMINT,
    DType::SMALLINT,
    DType::TINYINT,
    DType::UBIGINT,
    DType::UINT,
    DType::UINT128,
    DType::UINT256,
    DType::UMEDIUMINT,
    DType::USMALLINT,
    DType::UTINYINT,
    DType::BIT,
];

fn add_small(text: &str, offset: i64) -> String {
    if let Some(sum) = text
        .parse::<i128>()
        .ok()
        .and_then(|n| n.checked_add(offset.into()))
    {
        return sum.to_string();
    }
    let (sign, magnitude) = match text.strip_prefix('-') {
        Some(magnitude) => ("-", magnitude),
        None => ("", text),
    };
    let mut carry = i128::from(offset) * if sign.is_empty() { 1 } else { -1 };
    let mut digits: Vec<char> = magnitude
        .bytes()
        .rev()
        .map(|digit| {
            carry += i128::from(digit - b'0');
            let kept = char::from(b'0' + carry.rem_euclid(10) as u8);
            carry = carry.div_euclid(10);
            kept
        })
        .collect();
    if carry > 0 {
        digits.extend(carry.to_string().chars().rev());
    }
    let sum: String = digits.iter().rev().collect();
    format!("{sign}{}", sum.trim_start_matches('0'))
}

/// Functions which take a lambda and have no node of their own.
const LAMBDA_FUNCTIONS: &[&str] = &[
    "all_match",
    "any_match",
    "array_apply",
    "array_filter",
    "array_reduce",
    "array_sort",
    "array_transform",
    "arraysort",
    "filter_array",
    "forall",
    "list_apply",
    "list_filter",
    "list_reduce",
    "list_sort",
    "list_transform",
    "map_filter",
    "none_match",
    "transform_keys",
    "transform_values",
];

impl Generator {
    // py: generator.py::Generator.column_parts
    pub(crate) fn column_parts_base(&mut self, id: NodeId) -> Sql {
        let mut out = String::new();
        self.push_column_parts_base(id, &mut out)?;
        Ok(out)
    }

    pub(crate) fn push_column_parts_base(
        &mut self,
        id: NodeId,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        self.reach("column_parts");
        if self.class == GeneratorClass::Postgres {
            self.check_value_word(id)?;
        }
        let (mut catalog, mut db, mut table, mut this, mut shadow) =
            (None, None, None, None, false);
        let mut all_nodes = true;
        for (key, val) in self.ast[id].args.entries() {
            match key.as_ref() {
                "catalog" => match val {
                    Value::Node(n) => catalog = Some(*n),
                    Value::None => {}
                    _ => all_nodes = false,
                },
                "db" => match val {
                    Value::Node(n) => db = Some(*n),
                    Value::None => {}
                    _ => all_nodes = false,
                },
                "table" => match val {
                    Value::Node(n) => table = Some(*n),
                    Value::None => {}
                    _ => all_nodes = false,
                },
                "this" => match val {
                    Value::Node(n) => this = Some(*n),
                    Value::None => {}
                    _ => all_nodes = false,
                },
                "shadow" => shadow = val.truthy(),
                _ => {}
            }
        }
        if !all_nodes {
            if shadow && self.dialect.projection_aliases_shadow_source_names {
                if let Some(child) = self.ast.child(id, "this") {
                    return self.push_sql(child, out);
                }
                return self.push_sql_value(&self.ast.get(id, "this").clone(), out);
            }
            let mut first = true;
            for key in ["catalog", "db", "table", "this"] {
                let val = self.ast.get(id, key);
                if !val.truthy() {
                    continue;
                }
                if !first {
                    out.push('.');
                }
                first = false;
                let cloned = val.clone();
                self.push_sql_value(&cloned, out)?;
            }
            return Ok(());
        }
        if shadow && self.dialect.projection_aliases_shadow_source_names {
            if let Some(child) = this {
                return self.push_sql(child, out);
            }
            return Ok(());
        }
        let direct_ident = matches!(
            self.table.push_kinds[Kind::Identifier as usize],
            PushKind::Identifier
        );
        let mut first = true;
        for child in [catalog, db, table, this].into_iter().flatten() {
            if !first {
                out.push('.');
            }
            first = false;
            if direct_ident
                && self.ast[child].kind == Kind::Identifier
                && (!self.options.comments || self.ast[child].comments.is_empty())
            {
                self.push_identifier_sql(child, out);
            } else {
                self.push_sql(child, out)?;
            }
        }
        Ok(())
    }

    pub(crate) fn push_column_sql(
        &mut self,
        id: NodeId,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        self.push_column_parts_base(id, out)
    }

    // py: generator.py::Generator.column_sql
    pub fn column_sql(&mut self, id: NodeId) -> Sql {
        let mut join_mark = if self.flag(id, "join_mark") {
            " (+)"
        } else {
            ""
        };
        if !join_mark.is_empty() && !self.dialect.supports_column_join_marks {
            join_mark = "";
            self.unsupported("Outer join syntax using the (+) operator is not supported.")?;
        }
        let mut sql = self.column_parts(id)?;
        sql.push_str(join_mark);
        Ok(sql)
    }

    // py: generator.py::Generator.identifier_sql
    pub fn identifier_sql(&mut self, id: NodeId) -> Sql {
        let mut out = String::new();
        self.push_identifier_sql(id, &mut out);
        Ok(out)
    }

    pub(crate) fn push_identifier_sql(&self, id: NodeId, out: &mut String) {
        self.reach("identifier_sql");
        let mut name_opt = None;
        let mut quoted = false;
        for (key, value) in self.ast[id].args.entries() {
            match key.as_ref() {
                "this" => {
                    if let Value::Str(s) = value {
                        name_opt = Some(s.as_str());
                    }
                }
                "quoted" => quoted = value.truthy(),
                _ => {}
            }
        }
        let name = match name_opt {
            Some(s) => s,
            None => self.ast.name(id),
        };
        let bytes = name.as_bytes();
        let mut is_ascii = true;
        let mut is_plain_ascii = !bytes.is_empty();
        let mut has_upper = false;
        let mut lower_buf = [0u8; 64];
        if bytes.len() <= lower_buf.len() {
            for (i, &b) in bytes.iter().enumerate() {
                if b >= 0x80 {
                    is_ascii = false;
                    is_plain_ascii = false;
                    break;
                }
                if b.is_ascii_uppercase() {
                    has_upper = true;
                    lower_buf[i] = b + 32;
                } else {
                    lower_buf[i] = b;
                    if !b.is_ascii_lowercase() && !b.is_ascii_digit() && b != b'_' {
                        is_plain_ascii = false;
                    }
                }
            }
        } else {
            for &b in bytes {
                if b >= 0x80 {
                    is_ascii = false;
                    is_plain_ascii = false;
                    break;
                }
                if b.is_ascii_uppercase() {
                    has_upper = true;
                } else if !b.is_ascii_lowercase() && !b.is_ascii_digit() && b != b'_' {
                    is_plain_ascii = false;
                }
            }
        }
        let owned_lower;
        let lower: &str = if is_ascii && !has_upper {
            name
        } else if is_ascii && bytes.len() <= lower_buf.len() {
            std::str::from_utf8(&lower_buf[..bytes.len()]).unwrap_or(name)
        } else {
            owned_lower = name.to_lowercase();
            &owned_lower
        };
        let mut text: Cow<'_, str> = match self.options.normalize && !quoted {
            true => Cow::Borrowed(lower),
            false => Cow::Borrowed(name),
        };
        let (start, end) = (self.dialect.identifier_start, self.dialect.identifier_end);
        if !is_plain_ascii {
            for (char, escaped) in self.identifier_escapes() {
                if text.contains(char) {
                    text = Cow::Owned(text.replace(char, escaped));
                }
            }
            if text.contains(end) {
                text = Cow::Owned(text.replace(end, &self.escaped_identifier_end));
            }
        }
        let mut reserved = !self.table.reserved_keywords.is_empty()
            && self.table.reserved_keywords.contains(lower);
        // PostgreSQL folds a plain name to lower case
        if !quoted && self.class == GeneratorClass::Postgres && self.quotes_reserved(id, lower) {
            reserved = true;
            text = Cow::Borrowed(lower);
        }
        if quoted
            || (self.options.identify != crate::dialects::Identify::Never
                && self.dialect.can_quote(&self.ast, id, self.options.identify))
            || reserved
            || (!self.dialect.identifiers_can_start_with_digit
                && (text.as_bytes().first().is_some_and(u8::is_ascii_digit)
                    || (!is_plain_ascii && text.chars().next().is_some_and(char::is_numeric))))
        {
            if self.options.pretty && text.contains('\n') {
                text = Cow::Owned(self.replace_line_breaks(&text));
            }
            out.reserve(start.len() + text.len() + end.len());
            out.push_str(start);
            out.push_str(&text);
            out.push_str(end);
            return;
        }
        out.push_str(&text);
    }

    // py: generator.py::Generator.literal_sql
    pub fn literal_sql(&mut self, id: NodeId) -> Sql {
        let mut out = String::new();
        self.push_literal_sql(id, &mut out);
        Ok(out)
    }

    pub(crate) fn push_literal_sql(&self, id: NodeId, out: &mut String) {
        let mut text = "";
        let mut is_string = false;
        for (key, value) in self.ast[id].args.entries() {
            match key.as_ref() {
                "this" => {
                    if let Value::Str(s) = value {
                        text = s.as_str();
                    }
                }
                "is_string" => is_string = value.truthy(),
                _ => {}
            }
        }
        if !is_string {
            out.push_str(text);
            return;
        }
        let (start, end) = (self.dialect.quote_start, self.dialect.quote_end);
        // Fast path for plain printable strings without quotes or escapes.
        let single_end = (end.len() == 1).then(|| end.as_bytes()[0]);
        let plain_str = if single_end.is_some() && !self.literal_complex_escapes {
            text.bytes().all(|b| {
                b >= 0x20
                    && b != b'\\'
                    && Some(b) != single_end
                    && (b >= 128
                        || (self.literal_escape_mask[(b >> 6) as usize] & (1u64 << (b & 63))) == 0)
            })
        } else {
            !text
                .bytes()
                .any(|b| b < 0x20 || b == b'\\' || single_end == Some(b))
                && (single_end.is_some() || !text.contains(end))
                && (!self.dialect.strings_support_escaped_sequences
                    || self
                        .dialect
                        .escaped_sequences
                        .iter()
                        .all(|(from, _)| !text.contains(from)))
        };
        if plain_str {
            out.reserve(start.len() + text.len() + end.len());
            out.push_str(start);
            out.push_str(text);
            out.push_str(end);
            return;
        }
        let escaped = self.escape_str(text, true);
        out.reserve(start.len() + escaped.len() + end.len());
        out.push_str(start);
        out.push_str(&escaped);
        out.push_str(end);
    }

    // py: generator.py::Generator.escape_str
    pub fn escape_str(&self, text: &str, escape_backslash: bool) -> String {
        let mut text = text.to_owned();
        if self.dialect.strings_support_escaped_sequences {
            text = self.escape_sequences(&text, escape_backslash);
        }
        self.replace_line_breaks(&text)
            .replace(self.dialect.quote_end, self.escaped_quote_end())
    }

    pub(super) fn escape_sequences(&self, text: &str, escape_backslash: bool) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            let escaped = self
                .dialect
                .escaped_sequences
                .iter()
                .find(|(from, _)| from.chars().eq([c]));
            match escaped {
                Some((_, to)) if escape_backslash || c != '\\' => out.push_str(to),
                _ => out.push(c),
            }
        }
        out
    }

    // py: generator.py::Generator.star_sql
    pub fn star_sql(&mut self, id: NodeId) -> Sql {
        self.reach("star_sql");
        let mut sql = "*".to_owned();
        let ilike = self.sql_key(id, "ilike")?;
        if !ilike.is_empty() {
            sql.push_str(&format!("{} {ilike}", self.seg("ILIKE", " ")));
        }
        for (key, keyword) in [
            ("except_", self.flags.star_except),
            ("replace", "REPLACE"),
            ("rename", "RENAME"),
        ] {
            let list = self.expressions(id, Expressions::flat(key))?;
            if !list.is_empty() {
                // These have no `* RENAME`, and only BigQuery of them has `* REPLACE`
                let lacking = match self.dialect.data.name {
                    "databricks" | "spark" | "spark2" | "hive" | "postgres" => key != "except_",
                    "bigquery" => key == "rename",
                    _ => false,
                };
                if lacking {
                    self.unsupported(&format!("`* {keyword}` is not supported"))?;
                }
                sql.push_str(&format!("{} ({list})", self.seg(keyword, " ")));
            }
        }
        Ok(sql)
    }

    // py: generator.py::Generator.var_sql
    pub fn this_sql(&mut self, id: NodeId) -> Sql {
        let text = self.sql_key(id, "this")?;
        if self.ast[id].meta.get(crate::ast::MASK_CLAUSE).truthy() {
            return Ok(self.replace_line_breaks(&text));
        }
        Ok(text)
    }

    // py: generator.py::Generator.boolean_sql
    pub fn boolean_sql(&mut self, id: NodeId) -> Sql {
        self.reach("boolean_sql");
        let sql = if self.flag(id, "this") {
            "TRUE"
        } else {
            "FALSE"
        };
        Ok(sql.to_owned())
    }

    // py: generator.py::Generator.null_sql
    pub fn null_sql(&mut self, _: NodeId) -> Sql {
        Ok("NULL".to_owned())
    }

    // py: generator.py::Generator.placeholder_sql
    pub fn placeholder_sql(&mut self, id: NodeId) -> Sql {
        self.reach("placeholder_sql");
        Ok(match self.flag(id, "this") {
            true => format!(
                "{}{}",
                self.flags.named_placeholder_token,
                self.ast.name(id)
            ),
            false => "?".to_owned(),
        })
    }

    // py: generator.py::Generator.parameter_sql
    pub fn parameter_sql(&mut self, id: NodeId) -> Sql {
        self.reach("parameter_sql");
        let this = self.sql_key(id, "this")?;
        Ok(format!("{}{this}", self.flags.parameter_token))
    }

    // py: generator.py::Generator.dot_sql
    pub fn dot_sql(&mut self, id: NodeId) -> Sql {
        self.reach("dot_sql");
        let mut out = String::with_capacity(16);
        if let Some(this) = self.ast.child(id, "this") {
            self.push_sql(this, &mut out)?;
        } else {
            out.push_str(&self.sql_key(id, "this")?);
        }
        out.push('.');
        if let Some(expr) = self.ast.child(id, "expression") {
            self.push_sql(expr, &mut out)?;
        } else {
            out.push_str(&self.sql_key(id, "expression")?);
        }
        Ok(out)
    }

    // py: generator.py::Generator.bracket_sql
    pub fn bracket_sql(&mut self, id: NodeId) -> Sql {
        self.reach("bracket_sql");
        let items = self.bracket_offset_expressions(id, None)?;
        let mut sqls = Vec::with_capacity(items.len());
        for item in items {
            sqls.push(self.sql(item)?);
        }
        Ok(format!(
            "{}[{}]",
            self.sql_key(id, "this")?,
            sqls.join(", ")
        ))
    }

    // py: generator.py::Generator.bracket_offset_expressions
    pub fn bracket_offset_expressions(
        &mut self,
        id: NodeId,
        index_offset: Option<i64>,
    ) -> Result<Vec<NodeId>, SqlglotError> {
        let items = self.nodes(id, "expressions");
        if self.flag(id, "json_access") {
            return Ok(items);
        }
        let own = match self.ast.index_offset(id) {
            Value::Int(value) => value,
            Value::Bool(value) => i64::from(value),
            // only a lone index is shifted, so any other count is returned as it is
            _ if items.len() != 1 => return Ok(items),
            // ponytail: sqlglot subtracts whatever node `offset` is; only numbers are ported
            _ => {
                return Err(SqlglotError::Value(
                    "Bracket offset is not an integer".to_owned(),
                ));
            }
        };
        let base = index_offset.filter(|&offset| offset != 0);
        let delta = base.unwrap_or(self.dialect.index_offset) - own;
        let positional = !self.ast.get(id, "offset").is_none();
        let this = self.ast.child(id, "this");
        // The generator names no dialect, so the index is typed as the base dialect types it
        let types = Dialect::get_or_raise("")?;
        let shifted = self.apply_index_offset(this, items.clone(), delta, positional, types)?;
        if shifted == items
            && !positional
            && let &[item] = &items[..]
            && let Some(index) = self.hidden_list_index(id, item, delta)?
        {
            return Ok(vec![self.ast.number(&(index + delta).to_string())]);
        }
        if shifted == items && delta != 0 && self.dialect.data.name == "postgres" {
            self.warn_unshifted(this, &items)?;
        }
        Ok(shifted)
    }

    /// PostgreSQL reads `(f(x))[0]` and answers NULL, so an index left as it was is reported.
    fn warn_unshifted(
        &mut self,
        this: Option<NodeId>,
        items: &[NodeId],
    ) -> Result<(), SqlglotError> {
        let (Some(this), &[item]) = (this, items) else {
            return Ok(());
        };
        let mut base = this;
        while self.ast.is(base, Kind::Bracket)
            && let Some(inner) = self.ast.child(base, "this")
        {
            base = inner;
        }
        let parens = [Kind::Paren, Kind::Subquery];
        if self.takes_field(base) && !self.ast.is_any(base, &parens) || self.ast.is_string(item) {
            return Ok(());
        }
        let json = [DType::JSON, DType::JSONB, DType::VARIANT];
        match self.shape_of(this, &mut 256)? {
            Shape::Typed(data_type) if self.ast.is_type(data_type, &json) => Ok(()),
            _ => self.unsupported("The index of this expression may be off by one"),
        }
    }

    /// The index to shift of `this[item]` where `apply_index_offset` sees no list: its type is
    /// behind a CTE, subquery or subscript, or it is nowhere and a list is assumed (`docs/fixes.md`).
    fn hidden_list_index(
        &mut self,
        id: NodeId,
        item: NodeId,
        delta: i64,
    ) -> Result<Option<i64>, SqlglotError> {
        // not `hive` or BigQuery as the target: sqlglot's tests pin `col[1]` there
        let towards_spark =
            delta == -1 && ["spark2", "spark", "databricks"].contains(&self.dialect.data.name);
        let from_spark = delta == 1 && self.ast[id].meta.get(FROM_SPARK).truthy();
        // a negative index is a `Neg`, not a `Literal`
        if !(towards_spark || from_spark)
            || !(self.ast.is(item, Kind::Literal) && self.ast.is_int(item))
        {
            return Ok(None);
        }
        let Some(index) = self.ast.name(item).parse::<i64>().ok() else {
            return Ok(None);
        };
        let Some(this) = self.ast.child(id, "this") else {
            return Ok(None);
        };
        match self.shape_of(this, &mut 256)? {
            Shape::List => Ok(Some(index)),
            Shape::Typed(data_type)
                if self.ast.this(data_type).as_dtype() == Some(DType::ARRAY) =>
            {
                Ok(Some(index))
            }
            Shape::Typed(_) | Shape::Keyed | Shape::Struct(_) => Ok(None),
            // a list is assumed at every level of a chain or at none
            Shape::Untyped if self.chain_is_shiftable(id, delta) => {
                self.warn_once("Assumed a list and shifted its index");
                Ok(Some(index))
            }
            Shape::Untyped | Shape::Opaque => {
                self.warn_once("Index left as written: cannot assume a list at every level");
                Ok(None)
            }
        }
    }

    /// A list by what is known of its value, also behind a CTE, subquery or subscript.
    pub(crate) fn is_known_list(&mut self, this: Option<NodeId>) -> Result<bool, SqlglotError> {
        if self.shifts_container(this)? {
            return Ok(true);
        }
        let Some(this) = this else {
            return Ok(false);
        };
        Ok(match self.shape_of(this, &mut 256)? {
            Shape::List => true,
            Shape::Typed(data_type) => self.ast.this(data_type).as_dtype() == Some(DType::ARRAY),
            _ => false,
        })
    }

    /// Whether `this` is a map, as far as names can be followed to what made them.
    pub(crate) fn is_known_map(&mut self, this: NodeId) -> Result<bool, SqlglotError> {
        Ok(match self.shape_of(this, &mut 256)? {
            Shape::Keyed => true,
            Shape::Typed(data_type) => self.ast.this(data_type).as_dtype() == Some(DType::MAP),
            _ => false,
        })
    }

    /// Whether every subscript of the chain `id` is part of is a field name or a literal index.
    fn chain_is_shiftable(&self, id: NodeId, delta: i64) -> bool {
        let link = [Kind::Bracket, Kind::Dot, Kind::Paren];
        let mut node = id;
        while let Some(parent) = self.ast[node].parent.filter(|&parent| {
            self.ast.is_any(parent, &link) && self.ast.child(parent, "this") == Some(node)
        }) {
            node = parent;
        }
        loop {
            if self.ast.is(node, Kind::Bracket) {
                let &[Value::Node(item)] = self.ast.expressions(node) else {
                    return false;
                };
                let first = i64::from(delta < 0);
                let literal = self.ast.is(item, Kind::Literal)
                    && self
                        .ast
                        .name(item)
                        .parse::<i64>()
                        .is_ok_and(|index| index >= first);
                if !(literal || self.ast.is_string(item)) {
                    return false;
                }
            }
            match self.ast.child(node, "this") {
                Some(this) if self.ast.is_any(node, &link) => node = this,
                _ => return true,
            }
        }
    }

    /// What is known about the value of `node`, followed through subscripts, CTEs and subqueries.
    fn shape_of(&mut self, node: NodeId, budget: &mut u32) -> Result<Shape, SqlglotError> {
        if !spend(budget) {
            return Ok(Shape::Opaque);
        }
        if let Some(data_type) = self.ast.type_of(node)
            && let shape @ Shape::Typed(_) = self.typed(data_type)
        {
            return Ok(shape);
        }
        let this = self.ast.child(node, "this");
        Ok(match (self.ast[node].kind, this) {
            (Kind::Paren | Kind::Alias, Some(this)) => self.shape_of(this, budget)?,
            (Kind::Cast | Kind::TryCast, _) => match self.ast.child(node, "to") {
                Some(to) => self.typed(to),
                None => Shape::Opaque,
            },
            (Kind::Bracket, Some(this)) => {
                let key = match *self.ast.expressions(node) {
                    [Value::Node(item)] if self.ast.is_string(item) => {
                        Some(self.ast.name(item).to_owned())
                    }
                    [Value::Node(item)] if self.ast.is(item, Kind::Slice) => {
                        return self.shape_of(this, budget);
                    }
                    _ => None,
                };
                let outer = self.shape_of(this, budget)?;
                self.element(outer, key.as_deref(), budget)?
            }
            (Kind::Dot, Some(this)) => {
                let field = self
                    .ast
                    .child(node, "expression")
                    .map(|field| self.ast.name(field).to_owned());
                let outer = self.shape_of(this, budget)?;
                self.element(outer, field.as_deref(), budget)?
            }
            (Kind::Column, _) => {
                let name = self.ast.name(node).to_owned();
                let table = self
                    .ast
                    .child(node, "table")
                    .map(|table| self.ast.name(table).to_owned());
                self.column_shape(node, &name, table.as_deref(), budget)?
            }
            (
                Kind::Map
                | Kind::VarMap
                | Kind::ToMap
                | Kind::StarMap
                | Kind::MapFromEntries
                | Kind::StrToMap
                | Kind::MapCat
                | Kind::MapDelete
                | Kind::MapInsert
                | Kind::MapPick,
                _,
            ) => Shape::Keyed,
            (Kind::Anonymous, _)
                if matches!(
                    self.ast.name(node).to_ascii_uppercase().as_str(),
                    "MAP_FILTER" | "TRANSFORM_KEYS" | "TRANSFORM_VALUES"
                ) =>
            {
                Shape::Keyed
            }
            (Kind::Struct, _) => Shape::Struct(node),
            (Kind::ArrayAgg | Kind::ArrayUniqueAgg, _) => Shape::List,
            (Kind::Filter, Some(this)) => self.shape_of(this, budget)?,
            _ => {
                let copy = self.ast.copy(node);
                let mut schema = MappingSchema::empty(Dialect::get_or_raise("")?)?;
                let annotated = annotate_types(&mut self.ast, copy, &mut schema, true)?;
                match self.ast.type_of(annotated).map(|dtype| self.typed(dtype)) {
                    Some(shape @ Shape::Typed(_)) => shape,
                    _ if self.is_shiftable_container(node) => Shape::List,
                    _ => Shape::Opaque,
                }
            }
        })
    }

    fn typed(&self, data_type: NodeId) -> Shape {
        match self.ast.this(data_type).as_dtype() {
            Some(DType::UNKNOWN) => Shape::Untyped,
            _ => Shape::Typed(data_type),
        }
    }

    /// The value one subscript below `outer`, by the field name `key` if there is one.
    fn element(
        &mut self,
        outer: Shape,
        key: Option<&str>,
        budget: &mut u32,
    ) -> Result<Shape, SqlglotError> {
        let is_key = |name: &str| key.is_some_and(|key| name.eq_ignore_ascii_case(key));
        let data_type = match outer {
            Shape::Untyped | Shape::List => return Ok(Shape::Untyped),
            Shape::Typed(data_type) => data_type,
            Shape::Struct(literal) => {
                let value = self
                    .nodes(literal, "expressions")
                    .into_iter()
                    .find_map(|field| {
                        let value = self.ast.child(field, "expression");
                        match (self.ast.is(field, Kind::PropertyEQ), value) {
                            (true, Some(value)) => {
                                let name = self.ast.child(field, "this")?;
                                is_key(self.ast.name(name)).then_some(value)
                            }
                            _ => is_key(self.ast.alias_or_name(field)).then_some(field),
                        }
                    });
                return match value {
                    Some(value) => self.shape_of(value, budget),
                    None => Ok(Shape::Opaque),
                };
            }
            _ => return Ok(Shape::Opaque),
        };
        let nested: Vec<NodeId> = self
            .ast
            .expressions(data_type)
            .iter()
            .filter_map(Value::as_node)
            .collect();
        let element = match self.ast.this(data_type).as_dtype() {
            Some(DType::ARRAY) => nested.first().copied(),
            Some(DType::MAP) => nested.get(1).copied(),
            Some(DType::STRUCT) => nested
                .iter()
                .find(|&&field| is_key(self.ast.name(field)))
                .and_then(|&field| self.ast.child(field, "kind")),
            _ => None,
        };
        Ok(element.map_or(Shape::Opaque, |element| self.typed(element)))
    }

    /// The shape of the projection a column reads, `Untyped` where it reads a table.
    fn column_shape(
        &mut self,
        column: NodeId,
        name: &str,
        table: Option<&str>,
        budget: &mut u32,
    ) -> Result<Shape, SqlglotError> {
        let readers = [Kind::Select, Kind::Update, Kind::Delete, Kind::Merge];
        let mut scope = self.ast.find_ancestor(column, &readers);
        while let Some(select) = scope {
            let sources: Vec<NodeId> = self
                .sources_of(select)
                .into_iter()
                .filter(|&source| {
                    table.is_none_or(|t| self.ast.alias_or_name(source).eq_ignore_ascii_case(t))
                })
                .collect();
            let found = !sources.is_empty();
            for source in sources {
                match self.source_shape(source, name, table.is_some(), budget)? {
                    Shape::Untyped => {}
                    shape => return Ok(shape),
                }
            }
            if table.is_none() {
                // a lateral column alias
                let alias = self.nodes(select, "expressions").into_iter().find(|&p| {
                    self.ast.is(p, Kind::Alias) && self.ast.alias(p).eq_ignore_ascii_case(name)
                });
                let inside = |alias| {
                    std::iter::successors(Some(column), |&node| self.ast[node].parent)
                        .any(|node| node == alias)
                };
                if let Some(alias) = alias.filter(|&alias| !inside(alias)) {
                    return self.shape_of(alias, budget);
                }
            }
            if found {
                break;
            }
            // only a subquery expression reads the sources of an outer query
            let mut outer = self.ast[select].parent;
            while let Some(node) =
                outer.filter(|&node| self.ast.is_any(node, &[Kind::Subquery, Kind::SetOperation]))
            {
                outer = self.ast[node].parent;
            }
            scope = outer
                .filter(|&node| !self.ast.is_any(node, &[Kind::From, Kind::Join, Kind::CTE]))
                .and_then(|_| self.ast.find_ancestor(select, &readers));
        }
        // `s.y` may also be the field `y` of a column `s`
        let Some(table) = table else {
            return Ok(Shape::Untyped);
        };
        let outer = self.column_shape(column, table, None, budget)?;
        self.element(outer, Some(name), budget)
    }

    fn sources_of(&self, select: NodeId) -> Vec<NodeId> {
        let using = self.ast.child(select, "using");
        self.ast
            .child(select, "from_")
            .into_iter()
            .chain(self.nodes(select, "joins"))
            .filter_map(|from_or_join| self.ast.child(from_or_join, "this"))
            .chain(using)
            .chain(self.nodes(select, "laterals"))
            .collect()
    }

    fn source_shape(
        &mut self,
        source: NodeId,
        name: &str,
        qualified: bool,
        budget: &mut u32,
    ) -> Result<Shape, SqlglotError> {
        if !spend(budget) {
            return Ok(Shape::Opaque);
        }
        if self.ast.is(source, Kind::Subquery) {
            return match self.ast.child(source, "this") {
                Some(query) => self.projection_shape(query, source, name, budget),
                None => Ok(Shape::Opaque),
            };
        }
        let exploded = self
            .ast
            .child(source, "this")
            .filter(|&this| self.ast.is(source, Kind::Lateral) && self.ast.is(this, Kind::Explode))
            .and_then(|this| self.ast.child(this, "this"));
        if exploded.is_some() || self.ast.is_any(source, &[Kind::Unnest, Kind::Values]) {
            let at = self
                .ast
                .alias_column_names(source)
                .iter()
                .position(|column| column.eq_ignore_ascii_case(name));
            let Some(at) = at else {
                return Ok(Shape::Untyped);
            };
            if self.ast.is(source, Kind::Values) {
                let row = self.nodes(source, "expressions").first().copied();
                let value = row.and_then(|row| self.nodes(row, "expressions").get(at).copied());
                return match value {
                    Some(value) => self.shape_of(value, budget),
                    None => Ok(Shape::Opaque),
                };
            }
            let list = exploded.or_else(|| self.nodes(source, "expressions").get(at).copied());
            return match list {
                Some(list) => {
                    let list = self.shape_of(list, budget)?;
                    self.element(list, None, budget)
                }
                None => Ok(Shape::Opaque),
            };
        }
        let function = self.ast.child(source, "this");
        if !self.ast.is(source, Kind::Table)
            || function.is_some_and(|this| self.ast.is(this, Kind::Func))
        {
            // UNNEST, VALUES and table functions: opaque for the columns they are known to have
            let named = self.ast.alias_column_names(source);
            return Ok(
                match qualified || named.iter().any(|c| c.eq_ignore_ascii_case(name)) {
                    true => Shape::Opaque,
                    false => Shape::Untyped,
                },
            );
        }
        if self.ast.child(source, "db").is_some() {
            return Ok(Shape::Untyped);
        }
        let table = self.ast.name(source).to_owned();
        let renames = !self.ast.alias_column_names(source).is_empty();
        let mut inner = source;
        while let Some(node) = self.ast[inner].parent {
            // inside a CTE only the ones before it are visible, elsewhere under `WITH` all are
            let ctes = if self.ast.is(node, Kind::With) {
                let mut ctes = self.nodes(node, "expressions");
                if !self.ast.get(node, "recursive").truthy()
                    && let Some(at) = ctes.iter().position(|&cte| cte == inner)
                {
                    ctes.truncate(at);
                }
                ctes
            } else {
                match self.ast.child(node, "with_") {
                    Some(with) if with != inner => self.nodes(with, "expressions"),
                    _ => Vec::new(),
                }
            };
            let cte = ctes
                .into_iter()
                .rev()
                .find(|&cte| self.ast.alias(cte).eq_ignore_ascii_case(&table));
            if let Some(cte) = cte
                && let Some(query) = self.ast.child(cte, "this")
            {
                let holder = if renames { source } else { cte };
                return self.projection_shape(query, holder, name, budget);
            }
            inner = node;
        }
        Ok(Shape::Untyped)
    }

    /// The shape of the column `name` of `query`, which `holder` may rename.
    fn projection_shape(
        &mut self,
        query: NodeId,
        holder: NodeId,
        name: &str,
        budget: &mut u32,
    ) -> Result<Shape, SqlglotError> {
        if !spend(budget) {
            return Ok(Shape::Opaque);
        }
        if self.ast.is(query, Kind::SetOperation) {
            for side in ["this", "expression"] {
                if let Some(side) = self.ast.child(query, side) {
                    match self.projection_shape(side, holder, name, budget)? {
                        Shape::Untyped => {}
                        shape => return Ok(shape),
                    }
                }
            }
            return Ok(Shape::Untyped);
        }
        if !self.ast.is(query, Kind::Select) {
            return Ok(Shape::Opaque);
        }
        let projections = self.nodes(query, "expressions");
        let renamed = self
            .ast
            .alias_column_names(holder)
            .iter()
            .position(|&column| column.eq_ignore_ascii_case(name));
        let projection = match renamed {
            Some(at) => projections.get(at).copied(),
            None => projections
                .iter()
                .copied()
                .find(|&p| self.ast.alias_or_name(p).eq_ignore_ascii_case(name)),
        };
        if let Some(projection) = projection {
            return self.shape_of(projection, budget);
        }
        // a star passes the column through
        if projections.iter().any(|&p| self.ast.is_star(p)) {
            for source in self.sources_of(query) {
                match self.source_shape(source, name, false, budget)? {
                    Shape::Untyped => {}
                    shape => return Ok(shape),
                }
            }
        }
        Ok(Shape::Untyped)
    }

    // py: expressions/builders.py::apply_index_offset
    pub fn apply_index_offset(
        &mut self,
        this: Option<NodeId>,
        items: Vec<NodeId>,
        offset: i64,
        positional: bool,
        dialect: Dialect,
    ) -> Result<Vec<NodeId>, SqlglotError> {
        let items = self.integer_index(this, items)?;
        let &[item] = &items[..] else {
            return Ok(items);
        };
        if offset == 0 {
            return Ok(items);
        }
        let index = self.ast.unnest(item);
        if self.ast.is(index, Kind::Slice)
            || self.ast.is_string(index)
            || self.ast.is_type(index, &TEXT_TYPES)
        {
            return Ok(items);
        }
        let this = this.map(|this| self.container_of(this));
        if positional {
            let keyed = [DType::MAP, DType::JSON, DType::JSONB];
            if this.is_some_and(|this| self.ast.is_type(this, &keyed)) {
                return Ok(items);
            }
        } else {
            if self.ast.type_of(index).is_none() && !self.ast.is_int(index) {
                let mut schema = MappingSchema::empty(dialect)?;
                annotate_types(&mut self.ast, index, &mut schema, false)?;
            }
            if !self.shifts_index(this, index)? {
                return Ok(items);
            }
        }
        log(
            Source::BuilderInfo,
            format!("Applying array index offset ({offset})"),
        );
        let literal = self.ast.is_int(index).then(|| self.ast.to_py(index));
        let adjusted = if let Some(Ok(PyScalar::Int(value))) = literal {
            self.ast.number(&add_small(&value, offset))
        } else {
            let kind = if offset > 0 { Kind::Add } else { Kind::Sub };
            let shift = self.ast.number(&offset.unsigned_abs().to_string());
            self.ast.binop(index, kind, &Convert::Node(shift), false)
        };
        Ok(vec![adjusted])
    }

    fn shifts_index(&mut self, this: Option<NodeId>, index: NodeId) -> Result<bool, SqlglotError> {
        if !self.ast.is_int(index) {
            let kind = self.literal_type(index)?;
            if !self.ast.is_type(kind, &INTEGER_TYPES) {
                return Ok(false);
            }
        }
        self.shifts_container(this)
    }

    pub(crate) fn shifts_container(&mut self, this: Option<NodeId>) -> Result<bool, SqlglotError> {
        let Some(this) = this else {
            return Ok(false);
        };
        if self.is_shiftable_container(this) {
            return Ok(true);
        }
        let annotated = self.literal_type(this)?;
        Ok(self.is_shiftable_container(annotated))
    }

    // py: expressions/builders.py::_literal_type
    fn literal_type(&mut self, expression: NodeId) -> Result<NodeId, SqlglotError> {
        let leaves = [
            Kind::Column,
            Kind::Identifier,
            Kind::Placeholder,
            Kind::Parameter,
        ];
        if self.ast.type_of(expression).is_some()
            || self.ast.find(expression, &leaves, true).is_some()
        {
            return Ok(expression);
        }
        let copy = self.ast.copy(expression);
        let mut schema = MappingSchema::empty(Dialect::get_or_raise("")?)?;
        annotate_types(&mut self.ast, copy, &mut schema, true)
    }

    // py: expressions/builders.py::_is_shiftable_container
    fn is_shiftable_container(&self, this: NodeId) -> bool {
        let containers = [
            Kind::Array,
            Kind::ArraySort,
            Kind::Split,
            Kind::RegexpSplit,
            Kind::RegexpExtractAll,
        ];
        if self.ast.is_type(this, &[DType::ARRAY]) || containers.contains(&self.ast[this].kind) {
            return true;
        }
        // their index lambdas are rebased, which a subscript left as written would not cancel
        if self.ast.is_any(this, &[Kind::Transform, Kind::ArrayFilter]) {
            let meta = &self.ast[this].meta;
            return meta.get(FROM_SPARK).truthy() || meta.get(FROM_DUCKDB).truthy();
        }
        if !self.ast.is_type(this, &[DType::VARIANT, DType::STRUCT]) {
            return false;
        }
        // py: expressions/builders.py::_is_parsed_json
        let mut inner = this;
        while self
            .ast
            .is_any(inner, &[Kind::Bracket, Kind::Dot, Kind::Paren])
        {
            match self.ast.child(inner, "this") {
                Some(child) => inner = child,
                None => break,
            }
        }
        !self.ast.is(inner, Kind::ParseJSON)
    }

    pub(super) fn container_of(&self, mut this: NodeId) -> NodeId {
        if self.ast.is(this, Kind::Paren) && self.ast[this].dtype.is_none() {
            this = self.ast.unnest(this);
        }
        if self.ast[this].dtype.is_none()
            && self.ast.is(this, Kind::Subquery)
            && let Some(select) = self.ast.child(this, "this")
            && self.ast.is(select, Kind::Select)
            && let &[Value::Node(projection)] = self.ast.expressions(select)
        {
            this = self.ast.unnest(self.ast.unalias(projection));
        }
        // A single inline source can supply the container type without a schema
        if self.ast.is(this, Kind::Column)
            && self.ast[this].dtype.is_none()
            && let Some(query) = self.ast.find_ancestor(this, &[Kind::Select])
            && let Some(from) = self.ast.child(query, "from_")
            && let Some(source) = self.ast.child(from, "this")
            && self.ast.is(source, Kind::Subquery)
            && let Some(inner) = self.ast.child(source, "this")
            && self.ast.is(inner, Kind::Select)
            && !self.ast.get(query, "joins").truthy()
            && !self.ast.get(query, "laterals").truthy()
            && self.ast.alias_column_names(source).is_empty()
        {
            let table = self
                .ast
                .child(this, "table")
                .map_or("", |table| self.ast.name(table));
            if table.is_empty() || table == self.ast.alias(source) {
                let name = self.ast.name(this);
                let mut matching = self
                    .ast
                    .expressions(inner)
                    .iter()
                    .filter_map(Value::as_node)
                    .filter(|&projection| self.ast.alias_or_name(projection) == name);
                if let (Some(projection), None) = (matching.next(), matching.next()) {
                    this = self.ast.unnest(self.ast.unalias(projection));
                }
            }
        }
        this
    }

    // py: generator.py::Generator.slice_sql
    pub fn slice_sql(&mut self, id: NodeId) -> Sql {
        let brackets = &self.dialect.tokenizer_config()?.identifiers;
        if brackets.iter().any(|(start, _)| start == "[") {
            self.unsupported("Slices are not supported")?;
        }
        let step = self.sql_key(id, "step")?;
        let mut end = self.sql_key(id, "expression")?;
        if end.is_empty() && !step.is_empty() {
            end = "-".to_owned();
        }
        let begin = self.sql_key(id, "this")?;
        let sql = match step.is_empty() {
            true => end,
            false => format!("{end}:{step}"),
        };
        Ok(format!("{begin}:{sql}"))
    }

    // py: generator.py::Generator.in_unnest_op
    fn in_unnest_op_base(&mut self, unnest: NodeId) -> Sql {
        self.reach("in_unnest_op");
        Ok(format!("(SELECT {})", self.sql(unnest)?))
    }

    // py: generator.py::Generator.in_sql
    pub fn in_sql(&mut self, id: NodeId) -> Sql {
        self.reach("in_sql");
        let is_global = if self.flag(id, "is_global") {
            " GLOBAL"
        } else {
            ""
        };
        let set = if self.flag(id, "query") {
            self.sql_key(id, "query")?
        } else if self.flag(id, "unnest") {
            let unnest = self.required(self.ast.child(id, "unnest"))?;
            self.in_unnest_op(unnest)?
        } else if self.flag(id, "field") {
            self.sql_key(id, "field")?
        } else {
            let list = self.expressions(
                id,
                Expressions {
                    dynamic: true,
                    new_line: true,
                    skip_first: true,
                    skip_last: true,
                    ..Expressions::default()
                },
            )?;
            let mut s = String::with_capacity(list.len() + 2);
            s.push('(');
            s.push_str(&list);
            s.push(')');
            s
        };
        let mut this = self.sql_key(id, "this")?;
        this.reserve(is_global.len() + 4 + set.len());
        this.push_str(is_global);
        this.push_str(" IN ");
        this.push_str(&set);
        Ok(this)
    }

    pub(crate) fn push_in_sql(
        &mut self,
        id: NodeId,
        out: &mut String,
    ) -> Result<bool, SqlglotError> {
        if self.flag(id, "unnest") || self.flag(id, "field") {
            return Ok(false);
        }
        self.reach("in_sql");
        self.push_key(id, "this", out)?;
        if self.flag(id, "is_global") {
            out.push_str(" GLOBAL");
        }
        out.push_str(" IN ");
        if self.flag(id, "query") {
            self.push_key(id, "query", out)?;
        } else {
            out.push('(');
            self.push_expressions(
                id,
                Expressions {
                    dynamic: true,
                    new_line: true,
                    skip_first: true,
                    skip_last: true,
                    ..Expressions::default()
                },
                out,
            )?;
            out.push(')');
        }
        Ok(true)
    }

    // py: generator.py::Generator.between_sql
    pub fn between_sql(&mut self, id: NodeId) -> Sql {
        let mut out = String::with_capacity(24);
        self.push_between_sql(id, &mut out)?;
        Ok(out)
    }

    pub(crate) fn push_between_sql(
        &mut self,
        id: NodeId,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        self.reach("between_sql");
        let symmetric = self.ast.get(id, "symmetric").clone();
        let supported = self.flags.supports_between_flags;
        if symmetric.truthy() && !supported {
            out.push('(');
            self.push_key(id, "this", out)?;
            out.push_str(" BETWEEN ");
            self.push_key(id, "low", out)?;
            out.push_str(" AND ");
            self.push_key(id, "high", out)?;
            out.push_str(" OR ");
            self.push_key(id, "this", out)?;
            out.push_str(" BETWEEN ");
            self.push_key(id, "high", out)?;
            out.push_str(" AND ");
            self.push_key(id, "low", out)?;
            out.push(')');
            return Ok(());
        }
        let flag = match symmetric {
            value if value.truthy() => " SYMMETRIC",
            Value::Bool(false) if supported => " ASYMMETRIC",
            _ => "",
        };
        self.push_key(id, "this", out)?;
        out.push_str(" BETWEEN");
        out.push_str(flag);
        out.push(' ');
        self.push_key(id, "low", out)?;
        out.push_str(" AND ");
        self.push_key(id, "high", out)
    }

    // py: generator.py::Generator._like_sql
    pub fn like_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.supports_like_quantifiers && self.is_quantified(id) {
            return self.expanded_like_sql(id, None);
        }
        let op = match (self.ast.is(id, Kind::Like), self.flag(id, "negate")) {
            (true, false) => "LIKE",
            (true, true) => "NOT LIKE",
            (false, false) => "ILIKE",
            (false, true) => "NOT ILIKE",
        };
        self.binary(id, op)
    }

    // py: generator.py::Generator._like_sql
    fn expanded_like_sql(&mut self, id: NodeId, escape: Option<NodeId>) -> Sql {
        let rhs = self.ast.child(id, "expression");
        let patterns = rhs.and_then(|rhs| self.ast.child(rhs, "this"));
        let (Some(rhs), Some(patterns)) = (rhs, patterns) else {
            return Err(SqlglotError::Value("LIKE without patterns".to_owned()));
        };
        let patterns = self.ast.unnest(patterns);
        let patterns: Vec<NodeId> = match self.ast.is(patterns, Kind::Tuple) {
            true => {
                let items = self.ast.expressions(patterns).iter();
                items.filter_map(Value::as_node).collect()
            }
            false => vec![patterns],
        };

        let kind = self.ast[id].kind;
        let mut likes = Vec::with_capacity(patterns.len());
        for pattern in patterns {
            let this = self.ast.get(id, "this").clone();
            let this = match this.as_node() {
                Some(this) => self.ast.copy(this).into(),
                None => this,
            };
            let negate = self.ast.get(id, "negate").clone();
            let pattern = self.ast.copy(pattern);
            let mut like = make!(self.ast, kind, this, expression = pattern, negate);
            if let &Value::Bool(escapes) = self.ast[id].meta.get(LIKE_ESCAPE) {
                self.ast[like].meta.insert(LIKE_ESCAPE.into(), escapes);
            }
            if let Some(escape) = escape.and_then(|e| self.ast.child(e, "expression")) {
                let escape = self.ast.copy(escape);
                like = make!(self.ast, Kind::Escape, this = like, expression = escape);
            }
            likes.push(like);
        }
        let Some(&first) = likes.first() else {
            return Err(SqlglotError::Value("LIKE without patterns".to_owned()));
        };
        let mut expanded = first;
        for &like in &likes[1..] {
            expanded = if self.ast.is(rhs, Kind::Any) {
                self.ast.or_(&[expanded, like], false, true)?
            } else {
                self.ast.and_(&[expanded, like], false, true)?
            };
        }

        let parent = self.ast[escape.unwrap_or(id)].parent;
        let joined = self.ast[expanded].kind;
        if parent.is_some_and(|parent| {
            !self.ast.is(parent, joined)
                && !self.ast.is(parent, Kind::Paren)
                && self.ast.is(parent, Kind::Condition)
        }) {
            expanded = self.ast.paren(expanded, false);
        }
        self.sql(expanded)
    }

    fn is_quantified(&self, id: NodeId) -> bool {
        self.ast
            .child(id, "expression")
            .is_some_and(|rhs| self.ast.is_any(rhs, &[Kind::All, Kind::Any]))
    }

    // py: generator.py::Generator.escape_sql
    pub fn escape_sql(&mut self, id: NodeId) -> Sql {
        self.reach("escape_sql");
        if !self.flags.supports_like_quantifiers
            && let Some(this) = self.ast.child(id, "this")
            && self.ast.is_any(this, &[Kind::Like, Kind::ILike])
            && self.is_quantified(this)
        {
            return self.expanded_like_sql(this, Some(id));
        }
        self.binary(id, "ESCAPE")
    }

    // py: generator.py::Generator.is_sql
    pub fn is_sql(&mut self, id: NodeId) -> Sql {
        self.reach("is_sql");
        let negate = self.flag(id, "negate");
        if !self.flags.is_bool_allowed
            && let Some(boolean) = self.ast.child(id, "expression")
            && self.ast.is(boolean, Kind::Boolean)
        {
            if self.flag(boolean, "this") != negate {
                return self.sql_key(id, "this");
            }
            let this = self
                .ast
                .child(id, "this")
                .ok_or_else(|| SqlglotError::parse("SQL cannot be None".to_owned()))?;
            let negated = self.ast.not_(this, true);
            return self.sql(negated);
        }
        self.binary(id, if negate { "IS NOT" } else { "IS" })
    }

    // py: generator.py::Generator.binary
    pub fn binary(&mut self, expression: NodeId, op: &str) -> Sql {
        let mut out = String::with_capacity(op.len() + 10);
        self.push_binary_sql(expression, op, &mut out)?;
        Ok(out)
    }

    pub(crate) fn push_binary_sql(
        &mut self,
        expression: NodeId,
        op: &str,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        let has_comments = self.options.comments && !self.ast[expression].comments.is_empty();
        let kind = self.ast[expression].kind;
        if !has_comments && let [(k1, v1), (k2, v2)] = self.ast[expression].args.entries() {
            let pair = match (k1.as_ref(), v1, k2.as_ref(), v2) {
                ("this", Value::Node(l), "expression", Value::Node(r))
                | ("expression", Value::Node(r), "this", Value::Node(l)) => Some((*l, *r)),
                _ => None,
            };
            if let Some((left, right)) = pair {
                let bitwise = kind.is_bitwise_binary();
                let left_chained =
                    self.ast[left].kind == kind && (!bitwise || !self.loses_grouping(left));
                let right_chained =
                    self.ast[right].kind == kind && (!bitwise || !self.loses_grouping(right));
                if !left_chained && !right_chained {
                    let wrap = bitwise && self.loses_grouping(expression);
                    if wrap {
                        out.push('(');
                    }
                    self.push_sql(left, out)?;
                    out.push(' ');
                    out.push_str(op);
                    out.push(' ');
                    self.push_sql(right, out)?;
                    if wrap {
                        out.push(')');
                    }
                    return Ok(());
                }
            }
        }
        self.text_operands(expression, &["this", "expression"])?;
        let is_is = kind == Kind::Is && (op == "IS" || op == "IS NOT");
        let has_op_flag = self.flag(expression, "operator");
        // Fast path for non-chained binary expressions without comments or custom operator flags.
        if !has_op_flag && !has_comments {
            let left = self.ast.child(expression, "this");
            let right = self.ast.child(expression, "expression");
            let bitwise = kind.is_bitwise_binary();
            let left_chained = left
                .is_some_and(|n| self.ast[n].kind == kind && (!bitwise || !self.loses_grouping(n)));
            let right_chained = right
                .is_some_and(|n| self.ast[n].kind == kind && (!bitwise || !self.loses_grouping(n)));
            if !left_chained && !right_chained {
                let eff_op = if is_is {
                    if self.flag(expression, "negate") {
                        "IS NOT"
                    } else {
                        "IS"
                    }
                } else {
                    op
                };
                let wrap = bitwise && self.loses_grouping(expression);
                if wrap {
                    out.push('(');
                }
                if let Some(n) = left {
                    self.push_sql(n, out)?;
                }
                out.push(' ');
                out.push_str(eff_op);
                out.push(' ');
                if let Some(n) = right {
                    self.push_sql(n, out)?;
                }
                if wrap {
                    out.push(')');
                }
                return Ok(());
            }
        }

        enum Step {
            Node(Option<NodeId>),
            Op(Cow<'static, str>),
        }
        let wrap = self.loses_grouping(expression);
        if wrap {
            out.push('(');
        }
        let mut op_owned: Option<String> = None;
        let mut stack = vec![Step::Node(Some(expression))];
        let negate = self.ast.get(expression, "negate").clone();

        while let Some(step) = stack.pop() {
            let node = match step {
                Step::Op(op_text) => {
                    out.push(' ');
                    out.push_str(&op_text);
                    out.push(' ');
                    continue;
                }
                Step::Node(None) => continue,
                Step::Node(Some(node)) => node,
            };
            let chained = self.ast[node].kind == kind
                && !(node != expression && self.loses_grouping(node))
                && (node == expression
                    || (is_is
                        && !self
                            .ast
                            .child(node, "expression")
                            .is_some_and(|e| self.ast.is(e, Kind::Boolean)))
                    || *self.ast.get(node, "negate") == negate);
            if !chained {
                self.push_sql(node, out)?;
                continue;
            }
            self.text_operands(node, &["this", "expression"])?;
            if node != expression
                && kind == Kind::Div
                && let Some(sql) = self.prepare_division(node, self.flag(expression, "typed"))?
            {
                out.push_str(&sql);
                continue;
            }
            if self.flag(node, "operator") {
                let mut text = self.sql_key(node, "operator")?;
                if !self.flags.bare_operators.contains(&text.as_str()) {
                    text = format!("OPERATOR({text})");
                }
                op_owned = Some(text);
            } else if is_is {
                op_owned = Some(
                    if self.flag(node, "negate") {
                        "IS NOT"
                    } else {
                        "IS"
                    }
                    .to_owned(),
                );
            }
            let current_op = op_owned.as_deref().unwrap_or(op);
            let op_step = if self.options.comments && !self.ast[node].comments.is_empty() {
                let comments = self.ast[node].comments.clone();
                Cow::Owned(self.comment_with(current_op.to_owned(), None, &comments, false))
            } else {
                Cow::Owned(current_op.to_owned())
            };
            stack.push(Step::Node(self.ast.child(node, "expression")));
            stack.push(Step::Op(op_step));
            stack.push(Step::Node(self.ast.child(node, "this")));
        }
        if wrap {
            out.push(')');
        }
        Ok(())
    }

    // py: generator.py::Generator.connector_sql
    pub fn connector_sql(&mut self, id: NodeId) -> Sql {
        if !self.options.pretty {
            let mut out = String::with_capacity(16);
            self.push_connector_sql(id, &mut out)?;
            return Ok(out);
        }
        let connector_op = |kind: Kind| -> Cow<'static, str> {
            match kind {
                Kind::And => Cow::Borrowed("AND"),
                Kind::Or => Cow::Borrowed("OR"),
                Kind::Xor => Cow::Borrowed("XOR"),
                _ => Cow::Owned(kind.info().key.to_uppercase()),
            }
        };
        self.text_operands(id, &["this", "expression"])?;

        enum Step {
            Node(NodeId),
            Op(Cow<'static, str>),
        }
        let mut stack = vec![Step::Node(id)];
        let mut sqls: Vec<String> = Vec::new();
        let mut prev_is_op = false;
        while let Some(step) = stack.pop() {
            let (is_op, sql) = match step {
                Step::Op(op) => (true, op.into_owned()),
                Step::Node(node) if self.ast.is(node, Kind::Connector) => {
                    let mut op = connector_op(self.ast[node].kind);
                    self.text_operands(node, &["this", "expression"])?;
                    if let Some(right) = self.ast.child(node, "expression") {
                        stack.push(Step::Node(right));
                    }
                    if !self.ast[node].comments.is_empty() && self.options.comments {
                        let comments = self.ast[node].comments.clone();
                        op = Cow::Owned(self.comment_with(op.into_owned(), None, &comments, false));
                    }
                    stack.push(Step::Op(op));
                    if let Some(left) = self.ast.child(node, "this") {
                        stack.push(Step::Node(left));
                    }
                    continue;
                }
                Step::Node(node) => (false, self.sql(node)?),
            };
            match sqls.last_mut() {
                Some(last) if prev_is_op => {
                    last.push(' ');
                    last.push_str(&sql);
                }
                _ => sqls.push(sql),
            }
            prev_is_op = is_op;
        }
        let sep = match self.options.pretty && self.too_wide(&sqls) {
            true => "\n",
            false => " ",
        };
        Ok(sqls.join(sep))
    }

    pub(crate) fn push_connector_sql(
        &mut self,
        id: NodeId,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        let connector_op = |kind: Kind| -> Cow<'static, str> {
            match kind {
                Kind::And => Cow::Borrowed("AND"),
                Kind::Or => Cow::Borrowed("OR"),
                Kind::Xor => Cow::Borrowed("XOR"),
                _ => Cow::Owned(kind.info().key.to_uppercase()),
            }
        };
        let has_comments = self.options.comments && !self.ast[id].comments.is_empty();
        if self.ast.is(id, Kind::Connector)
            && !has_comments
            && let [(k1, v1), (k2, v2)] = self.ast[id].args.entries()
        {
            let pair = match (k1.as_ref(), v1, k2.as_ref(), v2) {
                ("this", Value::Node(l), "expression", Value::Node(r))
                | ("expression", Value::Node(r), "this", Value::Node(l)) => Some((*l, *r)),
                _ => None,
            };
            if let Some((left, right)) = pair
                && !self.ast.is(left, Kind::Connector)
                && !self.ast.is(right, Kind::Connector)
            {
                let op = connector_op(self.ast[id].kind);
                self.push_sql(left, out)?;
                out.push(' ');
                out.push_str(&op);
                out.push(' ');
                self.push_sql(right, out)?;
                return Ok(());
            }
        }
        self.text_operands(id, &["this", "expression"])?;
        if self.ast.is(id, Kind::Connector) {
            let left = self.ast.child(id, "this");
            let right = self.ast.child(id, "expression");
            let simple = !has_comments
                && !left.is_some_and(|n| self.ast.is(n, Kind::Connector))
                && !right.is_some_and(|n| self.ast.is(n, Kind::Connector));
            if simple {
                let op = connector_op(self.ast[id].kind);
                if let Some(n) = left {
                    self.push_sql(n, out)?;
                }
                out.push(' ');
                out.push_str(&op);
                out.push(' ');
                if let Some(n) = right {
                    self.push_sql(n, out)?;
                }
                return Ok(());
            }
        }

        enum Step {
            Node(NodeId),
            Op(Cow<'static, str>),
        }
        const EMPTY_STEP: Option<Step> = None;
        let base = out.len();
        let mut stack_buf = [EMPTY_STEP; 32];
        let mut stack_len = 1usize;
        stack_buf[0] = Some(Step::Node(id));
        let mut overflow: Option<Vec<Step>> = None;
        let pop_step = |buf: &mut [Option<Step>; 32],
                        len: &mut usize,
                        ov: &mut Option<Vec<Step>>|
         -> Option<Step> {
            if let Some(vec) = ov {
                vec.pop()
            } else if *len > 0 {
                *len -= 1;
                buf[*len].take()
            } else {
                None
            }
        };
        let push_step = |buf: &mut [Option<Step>; 32],
                         len: &mut usize,
                         ov: &mut Option<Vec<Step>>,
                         step: Step| {
            if let Some(vec) = ov {
                vec.push(step);
            } else if *len < buf.len() {
                buf[*len] = Some(step);
                *len += 1;
            } else {
                let mut vec = Vec::with_capacity(64);
                for slot in &mut buf[..*len] {
                    if let Some(item) = slot.take() {
                        vec.push(item);
                    }
                }
                *len = 0;
                vec.push(step);
                *ov = Some(vec);
            }
        };
        while let Some(step) = pop_step(&mut stack_buf, &mut stack_len, &mut overflow) {
            match step {
                Step::Op(op) => {
                    if out.len() > base {
                        out.push(' ');
                    }
                    out.push_str(&op);
                }
                Step::Node(node) if self.ast.is(node, Kind::Connector) => {
                    let mut op = connector_op(self.ast[node].kind);
                    let fast_pair = match self.ast[node].args.entries() {
                        [(k1, v1), (k2, v2)] => match (k1.as_ref(), v1, k2.as_ref(), v2) {
                            ("this", Value::Node(l), "expression", Value::Node(r))
                            | ("expression", Value::Node(r), "this", Value::Node(l)) => {
                                Some((Some(*l), Some(*r)))
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                    let (left, right) = match fast_pair {
                        Some(pair) => pair,
                        None => {
                            self.text_operands(node, &["this", "expression"])?;
                            (
                                self.ast.child(node, "this"),
                                self.ast.child(node, "expression"),
                            )
                        }
                    };
                    if let Some(right) = right {
                        push_step(
                            &mut stack_buf,
                            &mut stack_len,
                            &mut overflow,
                            Step::Node(right),
                        );
                    }
                    if !self.ast[node].comments.is_empty() && self.options.comments {
                        let comments = self.ast[node].comments.clone();
                        op = Cow::Owned(self.comment_with(op.into_owned(), None, &comments, false));
                    }
                    push_step(&mut stack_buf, &mut stack_len, &mut overflow, Step::Op(op));
                    if let Some(left) = left {
                        push_step(
                            &mut stack_buf,
                            &mut stack_len,
                            &mut overflow,
                            Step::Node(left),
                        );
                    }
                }
                Step::Node(node) => {
                    if out.len() > base {
                        out.push(' ');
                    }
                    let start = out.len();
                    self.push_sql(node, out)?;
                    if out.len() == start && start > base {
                        // Preserve exact empty-operand spacing of `connector_sql`
                        let _ = start;
                    }
                }
            }
        }
        Ok(())
    }

    // py: generator.py::Generator.not_sql
    pub fn not_sql(&mut self, id: NodeId) -> Sql {
        self.reach("not_sql");
        let this = self.sql_key(id, "this")?;
        let mut out = String::with_capacity(4 + this.len());
        out.push_str("NOT ");
        out.push_str(&this);
        Ok(out)
    }

    // py: generator.py::Generator.paren_sql
    pub fn paren_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        if !self.options.pretty {
            let mut out = String::with_capacity(this.len() + 2);
            out.push('(');
            out.push_str(&this);
            out.push(')');
            return Ok(out);
        }
        let indented = self.indent(&this, 0, None, false, false);
        let sql = self.seg(&indented, "");
        Ok(format!("({sql}{}", self.seg(")", "")))
    }

    // py: generator.py::Generator.neg_sql
    pub fn neg_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        // `--` is a comment and `-~` one operator
        let sep = if this.starts_with(['-', '~']) {
            " "
        } else {
            ""
        };
        let mut out = String::with_capacity(1 + sep.len() + this.len());
        out.push('-');
        out.push_str(sep);
        out.push_str(&this);
        Ok(out)
    }

    // py: generator.py::Generator.alias_sql
    pub fn alias_sql(&mut self, id: NodeId) -> Sql {
        if !self.options.pretty
            && let Some(alias_node) = self.ast.child(id, "alias")
            && self.ast.is(alias_node, Kind::Identifier)
            && self.user.is_none()
            && !(self.options.comments && !self.ast[alias_node].comments.is_empty())
            && matches!(
                self.table.kinds[Kind::Identifier as usize].0,
                super::DispatchTransform::None
            )
            && let super::DispatchMethod::Fn(fun) = self.table.kinds[Kind::Identifier as usize].1
            && std::ptr::fn_addr_eq(fun, Generator::identifier_sql as super::SqlFn)
        {
            let mut sql = self.sql_key(id, "this")?;
            let start_len = sql.len();
            sql.reserve(4 + self.ast.name(alias_node).len());
            sql.push_str(" AS ");
            self.push_identifier_sql(alias_node, &mut sql);
            if sql.len() == start_len + 4 {
                sql.truncate(start_len);
            }
            return Ok(sql);
        }
        let alias = self.sql_key(id, "alias")?;
        let mut sql = self.sql_key(id, "this")?;
        if !alias.is_empty() {
            sql.reserve(4 + alias.len());
            sql.push_str(" AS ");
            sql.push_str(&alias);
        }
        Ok(sql)
    }

    // py: generator.py::Generator.aliases_sql
    pub fn aliases_sql(&mut self, id: NodeId) -> Sql {
        self.reach("aliases_sql");
        let this = self.sql_key(id, "this")?;
        let list = self.expressions(id, Expressions::flat("expressions"))?;
        Ok(format!("{this} AS ({list})"))
    }

    // py: generator.py::Generator.distinct_sql
    pub fn distinct_sql(&mut self, id: NodeId) -> Sql {
        let this = self.expressions(id, Expressions::flat("expressions"))?;
        let mut this = this;
        if !self.flags.multi_arg_distinct && self.ast.expressions(id).len() > 1 {
            let items = self.nodes(id, "expressions");
            let case = self.ast.case(None, false);
            for &item in &items {
                let condition = self.ast.is_(item, &Convert::Null);
                let null = make!(self.ast, Kind::Null);
                self.ast.when(case, condition, null, false);
            }
            let tuple = self.ast.array(Kind::Tuple, &items, true);
            self.ast.else_(case, tuple, false);
            this = self.sql(case)?;
        }
        let this = prefixed(" ", this);
        let on = prefixed(" ON ", self.sql_key(id, "on")?);
        Ok(format!("DISTINCT{this}{on}"))
    }

    // py: generator.py::Generator.case_sql
    fn case_sql_base(&mut self, id: NodeId) -> Sql {
        if !self.options.pretty {
            let mut out = String::with_capacity(24);
            self.push_case_sql(id, &mut out)?;
            return Ok(out);
        }
        let this = self.sql_key(id, "this")?;
        let mut statements = vec![match this.is_empty() {
            true => "CASE".to_owned(),
            false => format!("CASE {this}"),
        }];
        for branch in self.nodes(id, "ifs") {
            statements.push(format!("WHEN {}", self.sql_key(branch, "this")?));
            statements.push(format!("THEN {}", self.sql_key(branch, "true")?));
        }
        let default = self.sql_key(id, "default")?;
        if !default.is_empty() {
            statements.push(format!("ELSE {default}"));
        }
        statements.push("END".to_owned());
        if self.too_wide(&statements) {
            return Ok(self.indent(&statements.join("\n"), 0, None, true, true));
        }
        Ok(statements.join(" "))
    }

    pub(crate) fn push_case_sql(
        &mut self,
        id: NodeId,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        out.push_str("CASE");
        let before = out.len();
        out.push(' ');
        self.push_key(id, "this", out)?;
        if out.len() == before + 1 {
            out.truncate(before);
        }
        let items = self.ast.get(id, "ifs").items();
        let mut stack_ifs = [id; 16];
        let count = items.len();
        if count <= 16 && items.iter().all(|v| v.as_node().is_some()) {
            for (slot, item) in stack_ifs.iter_mut().zip(items.iter()) {
                if let Some(n) = item.as_node() {
                    *slot = n;
                }
            }
            for &branch in &stack_ifs[..count] {
                out.push_str(" WHEN ");
                self.push_key(branch, "this", out)?;
                out.push_str(" THEN ");
                self.push_key(branch, "true", out)?;
            }
        } else {
            for branch in self.nodes(id, "ifs") {
                out.push_str(" WHEN ");
                self.push_key(branch, "this", out)?;
                out.push_str(" THEN ");
                self.push_key(branch, "true", out)?;
            }
        }
        let before_else = out.len();
        out.push_str(" ELSE ");
        self.push_key(id, "default", out)?;
        if out.len() == before_else + 6 {
            out.truncate(before_else);
        }
        out.push_str(" END");
        Ok(())
    }

    pub(crate) fn push_if_sql(&mut self, id: NodeId, out: &mut String) -> Result<(), SqlglotError> {
        self.reach("if_sql");
        out.push_str("CASE WHEN ");
        self.push_key(id, "this", out)?;
        out.push_str(" THEN ");
        self.push_key(id, "true", out)?;
        let before_else = out.len();
        out.push_str(" ELSE ");
        self.push_key(id, "false", out)?;
        if out.len() == before_else + 6 {
            out.truncate(before_else);
        }
        out.push_str(" END");
        Ok(())
    }

    pub(crate) fn case_entry(&mut self, id: NodeId) -> Sql {
        self.case_sql(id)
    }

    // py: generator.py::Generator.if_sql
    pub fn if_sql(&mut self, id: NodeId) -> Sql {
        self.reach("if_sql");
        let default = self.ast.get(id, "false").clone();
        // the CASE takes over `id`, so its place has to be read first
        let parent = self.ast[id].parent;
        let case = make!(self.ast, Kind::Case, ifs = vec![id], default);
        self.ast[case].parent = parent;
        self.case_sql(case)
    }

    // py: generator.py::Generator.interval_sql
    pub fn interval_sql(&mut self, id: NodeId) -> Sql {
        self.reach("interval_sql");
        let include_keyword = !self.flags.auto_refresh_bare_intervals
            || !self
                .ast
                .find_ancestor(id, &[Kind::AutoRefreshProperty, Kind::Select])
                .is_some_and(|found| self.ast.is(found, Kind::AutoRefreshProperty));
        let mut keyword = if include_keyword { "INTERVAL" } else { "" }.to_owned();
        let unit_node = self.ast.child(id, "unit");
        let mut unit = self.sql_key(id, "unit")?;
        if !self.flags.interval_allows_plural_form {
            let singular = self.flags.time_part_singulars.iter();
            if let Some((_, singular)) = singular.clone().find(|(plural, _)| *plural == unit) {
                unit = (*singular).to_owned();
            }
        }
        let unit = prefixed(" ", unit);
        let value = self.ast.child(id, "this");

        if self.flags.single_string_interval {
            let this = value.map_or("", |value| self.ast.name(value)).to_owned();
            if this.is_empty() {
                return Ok(format!("{keyword}{unit}"));
            }
            if !keyword.is_empty() {
                keyword.push(' ');
            }
            let span = unit_node.is_some_and(|node| self.ast.is(node, Kind::IntervalSpan));
            let text = match span {
                true => this,
                false => format!("{this}{unit}"),
            };
            let literal = self.ast.string(&text);
            let literal = self.sql(literal)?;
            let rest = if span { unit.as_str() } else { "" };
            return Ok(format!("{keyword}{literal}{rest}"));
        }

        let mut this = self.sql_key(id, "this")?;
        if !this.is_empty()
            && let Some(value) = value
        {
            if !include_keyword && self.ast.is_string(value) {
                this = self.ast.name(value).to_owned();
            }
            if !self.ast.is_any(value, self.flags.unwrapped_interval_values) {
                this = format!("({this})");
            }
            if include_keyword {
                this = format!(" {this}");
            }
        }
        Ok(format!("{keyword}{this}{unit}"))
    }

    // py: generator.py::Generator.cast_sql
    pub(crate) fn cast_sql_base(&mut self, id: NodeId, safe_prefix: Option<&str>) -> Sql {
        self.reach("cast_sql");
        let format = self.sql_key(id, "format")?;
        let to = self.sql_key(id, "to")?;
        let action = self.sql_key(id, "action")?;
        let default = self.sql_key(id, "default")?;
        let this = self.sql_key(id, "this")?;
        let prefix = safe_prefix.unwrap_or("");
        let mut out = String::with_capacity(
            prefix.len() + 9 + this.len() + to.len() + default.len() + format.len() + action.len(),
        );
        out.push_str(prefix);
        out.push_str("CAST(");
        out.push_str(&this);
        out.push_str(" AS");
        push_prefixed(&mut out, " ", &to);
        if !default.is_empty() {
            out.push_str(" DEFAULT ");
            out.push_str(&default);
            out.push_str(" ON CONVERSION ERROR");
        }
        push_prefixed(&mut out, " FORMAT ", &format);
        push_prefixed(&mut out, " ", &action);
        out.push(')');
        Ok(out)
    }

    pub(crate) fn cast_entry(&mut self, id: NodeId) -> Sql {
        self.cast_sql(id, None)
    }

    // py: generator.py::Generator.trycast_sql
    pub fn trycast_sql(&mut self, id: NodeId) -> Sql {
        self.reach("trycast_sql");
        self.cast_sql(id, Some("TRY_"))
    }

    // py: generator.py::Generator.function_name
    fn function_name_base(&mut self, id: NodeId) -> String {
        let original = self
            .dialect
            .original_name_meta_key
            .map(|key| self.ast[id].meta.get(key))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        match original {
            Some(name) => name.to_owned(),
            None => match self.ast[id]
                .subclass
                .and_then(|class| class.sql_name.clone())
            {
                Some(name) => name,
                None => self.ast[id]
                    .kind
                    .info()
                    .sql_names
                    .first()
                    .map_or_else(String::new, |name| (*name).to_owned()),
            },
        }
    }

    // py: generator.py::Generator.function_fallback_sql
    pub fn function_fallback_sql(&mut self, id: NodeId) -> Sql {
        if !self.options.pretty {
            let mut out = String::with_capacity(16);
            self.push_function_fallback_sql(id, &mut out)?;
            return Ok(out);
        }
        let mut args = Vec::new();
        for &(key, _) in self.ast.signature(id).arg_types {
            match self.ast.get(id, key) {
                Value::List(values) => args.extend(values.iter().cloned()),
                Value::None => {}
                value => args.push(value.clone()),
            }
        }
        let name = self.function_name(id);
        self.func(&name, &args)
    }

    pub(crate) fn push_function_fallback_sql(
        &mut self,
        id: NodeId,
        out: &mut String,
    ) -> Result<(), SqlglotError> {
        let static_name = if self.table.base_function_name {
            let original = self
                .dialect
                .original_name_meta_key
                .map(|key| self.ast[id].meta.get(key))
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty());
            match original {
                Some(name) => Some(Cow::Borrowed(name)),
                None if self.ast[id]
                    .subclass
                    .and_then(|c| c.sql_name.as_deref())
                    .is_none() =>
                {
                    Some(Cow::Borrowed(
                        self.ast[id]
                            .kind
                            .info()
                            .sql_names
                            .first()
                            .copied()
                            .unwrap_or(""),
                    ))
                }
                None => None,
            }
        } else {
            None
        };
        let owned_name;
        let name = match static_name {
            Some(n) => n,
            None => {
                owned_name = self.function_name(id);
                Cow::Borrowed(owned_name.as_str())
            }
        };
        let norm = self.normalize_func_cow(&name);
        out.push_str(&norm);
        drop(norm);
        out.push('(');
        if let [(key, Value::Node(child))] = self.ast[id].args.entries()
            && key.as_ref() == "this"
            && self
                .ast
                .signature(id)
                .arg_types
                .first()
                .is_some_and(|&(k, _)| k == "this")
        {
            if !super::is_missing(&self.ast, *child) {
                self.push_sql(*child, out)?;
            }
            out.push(')');
            return Ok(());
        }
        let mut first = true;
        for &(key, _) in self.ast.signature(id).arg_types {
            match self.ast.get(id, key) {
                Value::List(values) if values.len() <= 8 => {
                    let mut nodes = [id; 8];
                    let len = values.len();
                    let mut all_nodes = true;
                    for (slot, val) in nodes.iter_mut().zip(values.iter()) {
                        match val.as_node() {
                            Some(node) => *slot = node,
                            None => {
                                all_nodes = false;
                                break;
                            }
                        }
                    }
                    if all_nodes {
                        for &node in &nodes[..len] {
                            if !super::is_missing(&self.ast, node) {
                                if !first {
                                    out.push_str(", ");
                                }
                                first = false;
                                self.push_sql(node, out)?;
                            }
                        }
                    } else {
                        let cloned = values.clone();
                        for val in &cloned {
                            self.push_format_arg(val, ", ", &mut first, out)?;
                        }
                    }
                }
                Value::List(values) => {
                    let cloned = values.clone();
                    for val in &cloned {
                        self.push_format_arg(val, ", ", &mut first, out)?;
                    }
                }
                Value::None => {}
                value => {
                    let cloned = value.clone();
                    self.push_format_arg(&cloned, ", ", &mut first, out)?;
                }
            }
        }
        out.push(')');
        Ok(())
    }

    // py: generator.py::Generator.anonymous_sql
    pub fn anonymous_sql(&mut self, id: NodeId) -> Sql {
        let qualified = self.ast[id].parent.is_some_and(|parent| {
            self.ast.is(parent, Kind::Dot) && self.ast.child(parent, "expression") == Some(id)
        });
        let name = self.sql_key(id, "this")?;
        let args = self.ast.expressions(id);
        if args.is_empty() {
            return if qualified {
                self.call(&name, &[])
            } else {
                let norm = self.normalize_func_cow(&name);
                let mut out = String::with_capacity(norm.len() + 2);
                out.push_str(&norm);
                out.push_str("()");
                Ok(out)
            };
        }
        if !self.options.pretty && args.len() == 1 {
            let arg = args[0].clone();
            if qualified {
                return self.call(&name, &[arg]);
            }
            let norm = self.normalize_func_cow(&name);
            let mut out = String::with_capacity(norm.len() + 12);
            out.push_str(&norm);
            out.push('(');
            self.push_format_args(&[arg], ", ", &mut out)?;
            out.push(')');
            return Ok(out);
        }
        let args = args.to_vec();
        match qualified {
            true => self.call(&name, &args),
            false => self.func(&name, &args),
        }
    }

    // py: generator.py::Generator.dateadd_sql
    pub fn dateadd_sql(&mut self, id: NodeId) -> Sql {
        let unit = unit_to_str(&mut self.ast, id, "DAY");
        let this = self.ast.get(id, "this").clone();
        let expression = self.ast.get(id, "expression").clone();
        self.func("DATE_ADD", &[this, expression, unit.into()])
    }

    // py: generator.py::Generator.strtodate_sql
    pub fn strtodate_sql(&mut self, id: NodeId) -> Sql {
        let this = self.ast.get(id, "this").clone();
        let format = self.ast.get(id, "format").clone();
        self.func("STR_TO_DATE", &[this, format])
    }

    // py: generator.py::Generator.concat_sql
    pub fn concat_sql(&mut self, id: NodeId) -> Sql {
        self.reach("concat_sql");
        let coalescing = self.dialect.concat_coalesce && !self.flag(id, "coalesce");
        let args = self.nodes(id, "expressions");
        let args = self.convert_concat_args(id, args)?;
        if coalescing {
            return self.concat_to_dpipe_sql(id, &args);
        }
        if !self.flags.supports_single_arg_concat && args.len() == 1 {
            return self.sql(args[0]);
        }
        self.func(
            "CONCAT",
            &args.into_iter().map(Value::from).collect::<Vec<_>>(),
        )
    }

    // py: generator.py::Generator.convert_concat_args
    pub(crate) fn convert_concat_args(
        &mut self,
        id: NodeId,
        mut args: Vec<NodeId>,
    ) -> Result<Vec<NodeId>, SqlglotError> {
        let concat_ws = self.ast.is(id, Kind::ConcatWs);
        if self.dialect.strict_string_concat && self.flag(id, "safe") {
            for arg in &mut args {
                *arg = self.cast_node(*arg, DType::TEXT, false)?;
            }
        }
        let coalesces = match concat_ws {
            true => self.dialect.concat_ws_coalesce,
            false => self.dialect.concat_coalesce,
        };
        if coalesces || !self.flag(id, "coalesce") {
            return Ok(args);
        }
        for arg in &mut args {
            if self.ast.is_string(*arg) || self.is_array_arg(*arg)? {
                continue;
            }
            let empty = self.ast.literal_string("");
            *arg = make!(
                self.ast,
                Kind::Coalesce,
                this = *arg,
                expressions = vec![empty]
            );
        }
        Ok(args)
    }

    pub(super) fn is_array_arg(&mut self, id: NodeId) -> Result<bool, SqlglotError> {
        inferred_type(&mut self.ast, id, &self.dialect)?;
        Ok(self.ast.is_type(id, &[DType::ARRAY]))
    }

    // py: dialects/dialect.py::concat_to_dpipe_sql
    fn concat_to_dpipe_sql(&mut self, id: NodeId, args: &[NodeId]) -> Sql {
        let Some((&first, rest)) = args.split_first() else {
            return Err(SqlglotError::Value(
                "reduce() of empty iterable with no initial value".to_owned(),
            ));
        };
        let mut result = first;
        for &arg in rest {
            result = make!(self.ast, Kind::DPipe, this = result, expression = arg);
        }
        let subscripted = self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is(parent, Kind::Bracket))
            && self.ast[id].arg_key.as_deref() == Some("this");
        if self.ast.is(result, Kind::DPipe) && subscripted {
            result = make!(self.ast, Kind::Paren, this = result);
        }
        self.sql(result)
    }

    // py: generator.py::Generator.trim_sql
    pub fn trim_sql(&mut self, id: NodeId) -> Sql {
        self.reach("trim_sql");
        let name = match self.sql_key(id, "position")?.as_str() {
            "LEADING" => "LTRIM",
            "TRAILING" => "RTRIM",
            _ => "TRIM",
        };
        let args = [self.ast.this(id).clone(), self.ast.expression(id).clone()];
        self.func(name, &args)
    }

    // py: generator.py::Generator.extract_sql
    pub fn extract_sql(&mut self, id: NodeId) -> Sql {
        self.reach("extract_sql");
        self.text_operands(id, &["this", "expression"])?;
        let this = match self.extract_date_part(id)? {
            None => String::new(),
            Some(part) => match self.flags.extract_allows_quotes {
                true => self.sql(part)?,
                false if self.ast.is(part, Kind::WeekStart) => {
                    crate::dialects::helpers::weekstart_name(self, part)?.to_owned()
                }
                false => {
                    let name = self.ast.name(part);
                    match !name.ends_with('\n') && crate::dialects::is_safe_identifier(name) {
                        true => name.to_owned(),
                        false => self.sql(part)?,
                    }
                }
            },
        };
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("EXTRACT({this} FROM {expression})"))
    }

    // py: generator.py::Generator.extract_date_part
    pub(crate) fn extract_date_part(
        &mut self,
        extract: NodeId,
    ) -> Result<Option<NodeId>, SqlglotError> {
        let Some(part) = self.ast.child(extract, "this") else {
            return Ok(None);
        };
        let name = self.ast.name(part).to_uppercase();
        let extract = self.dialect.extract_date_part_mapping.iter();
        let mut found = { extract }.find(|(from, _)| *from == name).map(|e| e.1);
        if found.is_none() && self.flags.normalize_extract_date_parts {
            found = self.dialect.date_part(&name);
        }
        // py: dialects/dialect.py::map_date_part
        if self.ast.is(part, Kind::Column) && self.ast.parts(part)?.len() != 1 {
            return Ok(Some(part));
        }
        Ok(Some(match found.filter(|mapped| !mapped.is_empty()) {
            Some(mapped) if self.ast.is_string(part) => self.ast.string(mapped),
            Some(mapped) => self.ast.var(Name::Str(mapped))?,
            None => part,
        }))
    }

    // py: generator.py::Generator.window_sql
    pub fn window_sql(&mut self, id: NodeId) -> Sql {
        self.reach("window_sql");
        let function = self.ast.child(id, "this");
        if let Some(function) = function
            && self.ast.is(function, Kind::Variance)
            && self.flag(function, "single_value_returns_zero")
            && self.ast.text(id, "over") != "KEEP"
            && !self.flags.variance_returns_zero_on_single_value
        {
            return self.variance_over(function, Some(id));
        }
        let this = self.sql_key(id, "this")?;
        let partition = self.partition_by_sql(id)?;
        let mut order = self.ast.child(id, "order");
        if order.is_none()
            && !self.flags.window_funcs_requiring_order.is_empty()
            && !self.flag(id, "alias")
            && let Some(mut function) = function
        {
            if self
                .ast
                .is_any(function, &[Kind::IgnoreNulls, Kind::RespectNulls])
            {
                function = self.ast.child(function, "this").unwrap_or(function);
            }
            if self
                .ast
                .is_any(function, self.flags.window_funcs_requiring_order)
            {
                let mut by: Vec<NodeId> = self.nodes(id, "partition_by");
                by = by.iter().map(|&e| self.ast.copy(e)).collect();
                if by.is_empty() {
                    by.push(make!(self.ast, Kind::Null));
                }
                order = Some(make!(self.ast, Kind::Order, expressions = by));
            }
        }
        let order = match order {
            Some(order) => self.order_sql(order, true)?,
            None => String::new(),
        };
        let spec = self.sql_key(id, "spec")?;
        let alias = self.sql_key(id, "alias")?;
        let mut over = self.sql_key(id, "over")?;
        if over.is_empty() {
            over = "OVER".to_owned();
        }
        let named = self.ast[id].arg_key.as_deref() == Some("windows");
        let this = format!("{this} {}", if named { "AS" } else { over.as_str() });
        let first = match self.ast.get(id, "first") {
            Value::None => "",
            value if value.truthy() => "FIRST",
            _ => "LAST",
        };
        if partition.is_empty() && order.is_empty() && spec.is_empty() && !alias.is_empty() {
            return Ok(match named {
                true => format!("{this} ({alias})"),
                false => format!("{this} {alias}"),
            });
        }
        let args: Vec<String> = [alias, first.to_owned(), partition, order, spec]
            .into_iter()
            .filter(|arg| !arg.is_empty())
            .collect();
        Ok(format!("{this} ({})", self.join_args(args, " ")))
    }

    // py: generator.py::Generator.partition_by_sql
    pub fn partition_by_sql(&mut self, id: NodeId) -> Sql {
        let partition = self.expressions(id, Expressions::flat("partition_by"))?;
        Ok(prefixed("PARTITION BY ", partition))
    }

    // py: generator.py::Generator.windowspec_sql
    pub fn windowspec_sql(&mut self, id: NodeId) -> Sql {
        self.reach("windowspec_sql");
        let kind = self.sql_key(id, "kind")?;
        let start = [self.sql_key(id, "start")?, self.sql_key(id, "start_side")?];
        let start = csv(&start, " ");
        let end = [self.sql_key(id, "end")?, self.sql_key(id, "end_side")?];
        let mut end = csv(&end, " ");
        if end.is_empty() {
            end = "CURRENT ROW".to_owned();
        }
        let mut spec = format!("{kind} BETWEEN {start} AND {end}");
        let exclude = self.sql_key(id, "exclude")?;
        if !exclude.is_empty() {
            if self.flags.supports_window_exclude {
                spec.push_str(" EXCLUDE ");
                spec.push_str(&exclude);
            } else {
                self.unsupported("EXCLUDE clause is not supported in the WINDOW clause")?;
            }
        }
        Ok(spec)
    }

    // py: generator.py::Generator.filter_sql
    pub fn filter_sql(&mut self, id: NodeId) -> Sql {
        self.reach("filter_sql");
        let this = self.sql_key(id, "this")?;
        let condition = self.sql_key(id, "expression")?;
        Ok(format!(
            "{this} FILTER({})",
            condition.trim_matches(is_space)
        ))
    }

    // py: generator.py::Generator.withingroup_sql
    pub fn withingroup_sql(&mut self, id: NodeId) -> Sql {
        self.reach("withingroup_sql");
        let this = self.sql_key(id, "this")?;
        let order = self.sql_key(id, "expression")?;
        let mut chars = order.chars();
        chars.next(); // order has a leading space
        Ok(format!("{this} WITHIN GROUP ({})", chars.as_str()))
    }

    // py: generator.py::Generator.exists_sql
    pub fn exists_sql(&mut self, id: NodeId) -> Sql {
        self.reach("exists_sql");
        if !self.flag(id, "expression") {
            return Ok(format!("EXISTS{}", self.wrap(id)?));
        }
        self.exists_lambda_sql(id)
    }

    // py: generator.py::Generator.any_sql
    pub fn any_sql(&mut self, id: NodeId) -> Sql {
        let mut this = self.sql_key(id, "this")?;
        let Some(node) = self.ast.child(id, "this") else {
            return Ok(format!("ANY {this}"));
        };
        let query = self.ast.is_any(node, &[Kind::Select, Kind::SetOperation]);
        if query || self.ast.is(node, Kind::Paren) {
            if query {
                this = self.wrap_sql(&this);
            }
            return Ok(format!("ANY{this}"));
        }
        Ok(format!("ANY {this}"))
    }

    // py: generator.py::Generator.lambda_sql
    pub fn lambda_sql(&mut self, id: NodeId) -> Sql {
        self.reach("lambda_sql");
        if WITHOUT_LAMBDAS.contains(&self.dialect.data.name)
            && !self.marked(id, JSON_ARROW)
            && self.surely_a_lambda(id)
            && !self
                .unsupported_messages
                .iter()
                .any(|seen| seen == NO_LAMBDAS)
        {
            self.unsupported(NO_LAMBDAS)?;
        }
        let mut args = self.expressions(id, Expressions::flat("expressions"))?;
        if args.contains(',') {
            args = format!("({args})");
        }
        Ok(format!("{args} -> {}", self.sql_key(id, "this")?))
    }

    /// `x -> 'a'` may read JSON. A lambda for sure has several parameters, uses its parameter or
    /// is what a function takes after its collection.
    fn surely_a_lambda(&self, id: NodeId) -> bool {
        let node = &self.ast[id];
        let takes_one = node
            .parent
            .is_some_and(|parent| match self.ast[parent].kind {
                Kind::Transform
                | Kind::ArrayFilter
                | Kind::ArraySort
                | Kind::ArrayAny
                | Kind::ArrayAll
                | Kind::ArrayFirst
                | Kind::ArrayLast
                | Kind::Exists
                | Kind::Reduce
                | Kind::ZipWith => node.arg_key.as_deref() != Some("this"),
                Kind::Anonymous => {
                    node.index > Some(0)
                        && LAMBDA_FUNCTIONS
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(self.ast.name(parent)))
                }
                _ => false,
            });
        let params = self.ast.expressions(id);
        takes_one
            || params.len() > 1
            || self.ast.child(id, "this").is_some_and(|body| {
                self.ast
                    .find_all(body, &[Kind::Identifier], true)
                    .any(|used| {
                        params.iter().filter_map(Value::as_node).any(|param| {
                            self.ast
                                .name(param)
                                .eq_ignore_ascii_case(self.ast.name(used))
                        })
                    })
            })
    }

    // py: generator.py::Generator.mod_sql
    pub fn mod_sql(&mut self, id: NodeId) -> Sql {
        self.reach("mod_sql");
        self.nullif_zero_divisor(id);
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        let comments = self.ast[id].comments.clone();
        let op = self.comment_with(self.flags.mod_operator.to_owned(), None, &comments, false);
        let sql = format!("{this} {op} {expression}");
        let wrapped = self.ast[id].parent.is_some_and(|parent| {
            self.ast.is_any(parent, self.flags.mod_paren_parent_types)
                && self.ast.child(parent, "expression") == Some(id)
        });
        Ok(match wrapped {
            true => format!("({sql})"),
            false => sql,
        })
    }

    // py: generator.py::Generator.nullif_zero_divisor
    pub(crate) fn nullif_zero_divisor(&mut self, id: NodeId) {
        if !self.dialect.safe_division
            && self.flag(id, "safe")
            && let Some(divisor) = self.ast.child(id, "expression")
        {
            let copy = self.ast.copy(divisor);
            let zero = self.ast.number("0");
            let nullif = make!(self.ast, Kind::Nullif, this = copy, expression = zero);
            self.ast.replace(divisor, nullif);
        }
    }

    // py: generator.py::Generator.div_sql
    pub fn div_sql(&mut self, id: NodeId) -> Sql {
        self.reach("div_sql");
        match self.prepare_division(id, true)? {
            Some(sql) => Ok(sql),
            None => self.binary(id, "/"),
        }
    }

    /// Fits a division to the dialect, or writes it where `/` does not do. Without `truncate` an
    /// integer quotient stays fractional: `truncated_div_sql` truncates the whole chain once.
    fn prepare_division(
        &mut self,
        id: NodeId,
        truncate: bool,
    ) -> Result<Option<String>, SqlglotError> {
        let (left, right) = (self.ast.child(id, "this"), self.ast.child(id, "expression"));
        self.nullif_zero_divisor(id);
        let typed = self.flag(id, "typed");
        if let (Some(left), Some(right)) = (left, right) {
            let divisor = self.ast.child(id, "expression").unwrap_or(right);
            if self.dialect.typed_division && !typed {
                if !self.ast.is_type(left, &REAL_TYPES) && !self.ast.is_type(right, &REAL_TYPES) {
                    let copy = self.ast.copy(left);
                    let cast = self.cast_node(copy, DType::DOUBLE, false)?;
                    self.ast.replace(left, cast);
                }
            } else if truncate
                && !self.dialect.typed_division
                && typed
                && self.ast.is_type(left, &INTEGER_TYPES)
                && self.ast.is_type(right, &INTEGER_TYPES)
            {
                let exact = |id| self.ast.is_int(id) || self.ast.is(id, Kind::Cast);
                if exact(left)
                    && exact(right)
                    && (self.flag(id, "safe") || !self.flags.safe_int_division)
                {
                    let int_div = make!(self.ast, Kind::IntDiv, this = left, expression = divisor);
                    return self.sql(int_div).map(Some);
                }
                return self.truncated_div_sql(left, divisor).map(Some);
            }
        }
        Ok(None)
    }

    // py: generator.py::Generator._truncated_div_sql
    fn truncated_div_sql(&mut self, this: NodeId, divisor: NodeId) -> Sql {
        let mut div = self
            .ast
            .binop(this, Kind::Div, &Convert::Node(divisor), false);
        if self.flags.cast_to_int_rounds {
            div = make!(self.ast, Kind::Trunc, this = div);
        }
        let to = self.ast.data_type(DType::BIGINT);
        let cast = make!(self.ast, Kind::Cast, this = div, to);
        self.sql(cast)
    }

    // py: generator.py::Generator.dpipe_sql
    pub fn dpipe_sql(&mut self, id: NodeId) -> Sql {
        self.reach("dpipe_sql");
        if self.dialect.strict_string_concat && self.flag(id, "safe") {
            let parts: Vec<NodeId> = self.ast.flatten(id, true).collect();
            let mut args = Vec::with_capacity(parts.len());
            for part in parts {
                args.push(Value::from(self.cast_node(part, DType::TEXT, false)?));
            }
            return self.func("CONCAT", &args);
        }
        self.binary(id, "||")
    }

    // py: generator.py::Generator.intdiv_sql
    pub fn intdiv_sql(&mut self, id: NodeId) -> Sql {
        self.reach("intdiv_sql");
        self.text_operands(id, &["this", "expression"])?;
        let Some(operator) = self.flags.int_div_operator else {
            // `None / x` and `x / None` both put a NULL where the operand is missing
            let this = self.child_or_null(id, "this");
            let divisor = self.child_or_null(id, "expression");
            return self.truncated_div_sql(this, divisor);
        };
        let mut node = Some(id);
        while let Some(int_div) = node.filter(|&node| self.ast.is(node, Kind::IntDiv)) {
            self.text_operands(int_div, &["this", "expression"])?;
            let this = self.ast.child(int_div, "this");
            if let Some(this) = this
                && !self
                    .flags
                    .mod_paren_parent_types
                    .contains(&self.ast[this].kind)
            {
                self.wrap_binary(int_div, "this", this);
            }
            if let Some(expression) = self.ast.child(int_div, "expression") {
                self.wrap_binary(int_div, "expression", expression);
            }
            node = this;
        }
        let sql = self.binary(id, operator)?;
        let wrapped = self.ast[id].parent.is_some_and(|parent| {
            self.ast.is(parent, Kind::Neg)
                || self.ast.is(parent, Kind::BitwiseNot)
                || (self
                    .flags
                    .mod_paren_parent_types
                    .contains(&self.ast[parent].kind)
                    && self.ast.child(parent, "expression") == Some(id))
        });
        Ok(match wrapped {
            true => format!("({sql})"),
            false => sql,
        })
    }

    fn wrap_binary(&mut self, node: NodeId, key: &'static str, child: NodeId) {
        if self.ast.is(child, Kind::Binary) {
            let paren = make!(self.ast, Kind::Paren, this = child);
            self.ast.set(node, key, paren);
        }
    }

    // py: generator.py::Generator.collate_sql
    pub fn collate_sql(&mut self, id: NodeId) -> Sql {
        self.reach("collate_sql");
        // Spark's operator takes only a name, a quoted collation needs the function form
        let quoted = self.ast[id].meta.get(FROM_SPARK).truthy()
            && self.class.lineage().contains(&GeneratorClass::Spark)
            && self
                .ast
                .child(id, "expression")
                .is_some_and(|name| self.ast.is_string(name));
        match self.flags.collate_is_func || quoted {
            true => self.function_fallback_sql(id),
            false => self.binary(id, "COLLATE"),
        }
    }

    // py: generator.py::Generator.attimezone_sql
    pub fn attimezone_sql(&mut self, id: NodeId) -> Sql {
        self.reach("attimezone_sql");
        let this = self.sql_key(id, "this")?;
        Ok(format!("{this} AT TIME ZONE {}", self.sql_key(id, "zone")?))
    }

    // py: generator.py::Generator.currentdate_sql
    pub fn currentdate_sql(&mut self, id: NodeId) -> Sql {
        self.reach("currentdate_sql");
        let zone = self.sql_key(id, "this")?;
        Ok(match zone.is_empty() {
            true => "CURRENT_DATE".to_owned(),
            false => format!("CURRENT_DATE({zone})"),
        })
    }

    // py: generator.py::Generator.command_sql
    pub fn command_sql(&mut self, id: NodeId) -> Sql {
        let args = self.ast.text(id, "expression").trim_start_matches(is_space);
        let args = args.to_owned();
        let sql = format!("{} {args}", self.sql_key(id, "this")?);
        Ok(sql.trim_end_matches([' ', '\t']).to_owned())
    }

    // py: generator.py::Generator.national_sql
    pub fn national_sql(&mut self, id: NodeId) -> Sql {
        let name = self.ast.name(id).to_owned();
        let string = self.ast.string(&name);
        Ok(format!("N{}", self.sql(string)?))
    }

    // py: generator.py::Generator.bitstring_sql
    pub fn bitstring_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        match self.dialect.bit_start.filter(|start| !start.is_empty()) {
            Some(start) => Ok(format!(
                "{start}{this}{}",
                self.dialect.bit_end.unwrap_or("")
            )),
            None => radix(&this, 2),
        }
    }

    // py: generator.py::Generator.hexstring_sql
    pub fn hexstring_sql(&mut self, id: NodeId) -> Sql {
        self.reach("hexstring_sql");
        if self.flag(id, "is_character") {
            self.unsupported("Hexadecimal character literals are only supported in Teradata")?;
            let this = self.ast.this(id).as_str().unwrap_or("").replace('\'', "''");
            return Ok(format!("'{this}'XC"));
        }
        let this = self.sql_key(id, "this")?;
        let integer = self.flag(id, "is_integer");
        let start = self.dialect.hex_start.filter(|start| !start.is_empty());
        let Some(start) = start.filter(|_| !integer || self.dialect.hex_string_is_integer_type)
        else {
            return radix(&this, 16);
        };
        if !integer && self.dialect.hex_string_is_integer_type {
            self.unsupported("Unsupported transpilation from BINARY/BLOB hex string")?;
        }
        Ok(format!(
            "{start}{this}{}",
            self.dialect.hex_end.unwrap_or("")
        ))
    }

    // py: generator.py::Generator.rawstring_sql
    pub fn rawstring_sql(&mut self, id: NodeId) -> Sql {
        let mut string = self.ast.this(id).as_str().unwrap_or("").to_owned();
        let escapes = &self.dialect.tokenizer_config()?.string_escapes;
        if escapes.iter().any(|escape| escape == "\\") {
            string = string.replace('\\', "\\\\");
        }
        let string = self.escape_str(&string, false);
        let (start, end) = (self.dialect.quote_start, self.dialect.quote_end);
        Ok(format!("{start}{string}{end}"))
    }

    // py: generator.py::Generator.ceil_floor
    pub fn ceil_floor(&mut self, id: NodeId) -> Sql {
        let to = self.sql_key(id, "to")?;
        if to.is_empty() {
            return self.function_fallback_sql(id);
        }
        let this = self.sql_key(id, "this")?;
        let name = self.ast[id].kind.info().sql_names.first().copied();
        Ok(format!("{}({this} TO {to})", name.unwrap_or("")))
    }
}

fn radix(text: &str, radix: u32) -> Sql {
    if !py_int_valid(text, radix) {
        let shown: String = str_repr(text).chars().take(200).collect();
        return Err(SqlglotError::Value(format!(
            "invalid literal for int() with base {radix}: {shown}"
        )));
    }
    let text = text.trim_matches(py_isspace);
    let negative = text.starts_with('-');
    let text = text.strip_prefix(['+', '-']).unwrap_or(text);
    let prefix = if radix == 2 { "0b" } else { "0x" };
    let text = match text.get(..2) {
        Some(start) if start.eq_ignore_ascii_case(prefix) => &text[2..],
        _ => text,
    };

    // Base 10^9 limbs, least significant first.
    const LIMB: u64 = 1_000_000_000;
    let mut limbs: Vec<u64> = Vec::new();
    for digit in text.chars().filter_map(|c| c.to_digit(radix)) {
        let mut carry = u64::from(digit);
        for limb in &mut limbs {
            let next = *limb * u64::from(radix) + carry;
            (*limb, carry) = (next % LIMB, next / LIMB);
        }
        if carry > 0 {
            limbs.push(carry);
        }
        // More than 4300 decimal digits: stop before the quadratic work grows further.
        if limbs.len() > 4300 / 9 + 1 {
            break;
        }
    }

    let mut limbs = limbs.iter().rev();
    let mut out = limbs.next().map_or("0".to_owned(), u64::to_string);
    out.extend(limbs.map(|limb| format!("{limb:09}")));
    if out.len() > 4300 {
        return Err(SqlglotError::Value(
            "Exceeds the limit (4300 digits) for integer string conversion; \
             use sys.set_int_max_str_digits() to increase the limit"
                .to_owned(),
        ));
    }
    if negative && out != "0" {
        out.insert(0, '-');
    }
    Ok(out)
}

// py: generator.py::UNSUPPORTED_TEMPLATE
fn unsupported_argument(arg: &str, expression: &str, dialect: &str) -> String {
    format!(
        "Argument '{arg}' is not supported for expression '{expression}' when targeting {dialect}."
    )
}

impl Generator {
    // py: generator.py::Generator._warn_unsupported_arg
    pub(crate) fn warn_unsupported_arg(
        &mut self,
        id: NodeId,
        arg: &str,
    ) -> Result<(), SqlglotError> {
        if !self.flag(id, arg) {
            return Ok(());
        }
        let name = self.ast[id].kind.info().name;
        let message = unsupported_argument(arg, name, self.dialect.data.class_name);
        self.unsupported(&message)
    }

    pub(crate) fn cast_node(
        &mut self,
        node: NodeId,
        to: DType,
        dialect: bool,
    ) -> Result<NodeId, SqlglotError> {
        let to = self.ast.data_type(to);
        let mapping = match dialect {
            true => self.flags.type_mapping,
            false => crate::dialects::GeneratorClass::Root.flags().type_mapping,
        };
        Ok(self.ast.cast(node, &to.into(), mapping, true)?)
    }

    fn cast_to(&mut self, node: Option<NodeId>, to: DType, dialect: bool) -> Sql {
        let node = self.required(node)?;
        let cast = self.cast_node(node, to, dialect)?;
        self.sql(cast)
    }

    fn child_or_null(&mut self, id: NodeId, key: &str) -> NodeId {
        match self.ast.child(id, key) {
            Some(child) => child,
            None => make!(self.ast, Kind::Null),
        }
    }

    pub(super) fn required(&self, node: Option<NodeId>) -> Result<NodeId, SqlglotError> {
        node.ok_or_else(|| SqlglotError::parse("SQL cannot be None".to_owned()))
    }

    fn arg(&self, id: NodeId, key: &str) -> Value {
        self.ast.get(id, key).clone()
    }

    fn generated<const N: usize>(&mut self, kind: Kind, args: [(&'static str, Value); N]) -> Sql {
        let node = self.ast.create(kind, args);
        self.sql(node)
    }

    // py: generator.py::Generator.unicodestring_sql
    pub fn unicodestring_sql(&mut self, id: NodeId) -> Sql {
        let mut this = self.sql_key(id, "this")?;
        let escape = self.ast.child(id, "escape");
        let unicode_start = self.dialect.unicode_start;
        // SingleStore alone sets UNICODE_SUBSTITUTE, to a function
        self.reach("unicodestring_sql");
        let (left, right) = match unicode_start {
            Some(start) if !start.is_empty() => (start, self.dialect.unicode_end.unwrap_or("")),
            _ => (self.dialect.quote_start, self.dialect.quote_end),
        };
        let has_start = unicode_start.is_some_and(|start| !start.is_empty());

        let (marker, escape_sql) = match escape {
            Some(escape) => {
                let marker = self.ast.name(escape).to_owned();
                let sql = match self.flags.supports_uescape {
                    true => format!(" UESCAPE {}", self.sql(escape)?),
                    false => String::new(),
                };
                (marker, sql)
            }
            None => ("\\".to_owned(), String::new()),
        };

        if self.class == crate::dialects::GeneratorClass::SingleStore {
            this = crate::generators::singlestore::unicode_substitute(&this, &marker);
        } else if !has_start || (escape.is_some() && !self.flags.supports_uescape) {
            let default = if has_start { r"\\\1" } else { r"\\u\1" };
            this = replace_code_points(&this, &marker, default);
        }
        this = match has_start {
            true => self
                .replace_line_breaks(&this)
                .replace(right, &right.repeat(2)),
            false => self.escape_str(&this, false),
        };
        Ok(format!("{left}{this}{right}{escape_sql}"))
    }

    // py: generator.py::Generator.hex_sql
    pub fn hex_sql(&mut self, id: NodeId) -> Sql {
        self.hex_call(id, self.dialect.hex_lowercase)
    }

    // py: generator.py::Generator.lowerhex_sql
    pub fn lowerhex_sql(&mut self, id: NodeId) -> Sql {
        self.hex_call(id, !self.dialect.hex_lowercase)
    }

    fn hex_call(&mut self, id: NodeId, lower: bool) -> Sql {
        let this = self.sql_key(id, "this")?;
        let text = self.func(self.flags.hex_func, &[this.into()])?;
        match lower {
            true => self.func("LOWER", &[text.into()]),
            false => Ok(text),
        }
    }

    // py: generator.py::Generator.booland_sql
    // py: generator.py::Generator.boolor_sql
    pub fn boolean_function_sql(&mut self, id: NodeId) -> Sql {
        let op = match self.ast.is(id, Kind::Booland) {
            true => "AND",
            false => "OR",
        };
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("(({this}) {op} ({expression}))"))
    }

    // py: generator.py::Generator.all_sql
    pub fn all_sql(&mut self, id: NodeId) -> Sql {
        let mut this = self.sql_key(id, "this")?;
        if !self
            .ast
            .child(id, "this")
            .is_some_and(|child| self.ast.is_any(child, &[Kind::Tuple, Kind::Paren]))
        {
            this = self.wrap_sql(&this);
        }
        Ok(format!("ALL {this}"))
    }

    // py: generator.py::Generator.pos_sql
    pub fn pos_sql(&mut self, id: NodeId) -> Sql {
        Ok(format!("+{}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.pivotalias_sql
    pub fn pivotalias_sql(&mut self, id: NodeId) -> Sql {
        let pivot = self.ast[id]
            .parent
            .and_then(|parent| self.ast[parent].parent);
        if let Some(alias) = self.ast.child(id, "alias")
            && let Some(pivot) = pivot
            && self.ast.is(pivot, Kind::Pivot)
            && self.ast.unpivot(pivot)
        {
            let identifiers = self.flags.unpivot_aliases_are_identifiers;
            let identifier = self.ast.is(alias, Kind::Identifier);
            let name = self.ast.output_name(alias).to_owned();
            if identifier && !identifiers {
                let literal = self.ast.literal_string(&name);
                self.ast.replace(alias, literal);
            } else if !identifier && self.ast.is(alias, Kind::Literal) && identifiers {
                let identifier = self.ast.identifier(&name, None);
                self.ast.replace(alias, identifier);
            }
        }
        self.alias_sql(id)
    }

    // py: generator.py::Generator.atindex_sql
    pub fn atindex_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        Ok(format!("{this} AT {}", self.sql_key(id, "expression")?))
    }

    // py: generator.py::Generator.fromtimezone_sql
    pub fn fromtimezone_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let zone = self.sql_key(id, "zone")?;
        Ok(format!("{this} AT TIME ZONE {zone} AT TIME ZONE 'UTC'"))
    }

    // py: generator.py::Generator.fromiso8601date_sql
    // py: generator.py::Generator.fromiso8601timestamp_sql
    // py: generator.py::Generator.fromiso8601timestampnanos_sql
    // py: generator.py::Generator.tochar_sql
    pub fn fixed_cast_sql(&mut self, id: NodeId) -> Sql {
        // Spark has TO_CHAR itself, and a cast would lose the format (docs/fixes.md)
        if self.ast[id].meta.get(FROM_SPARK).truthy()
            && self.ast.is(id, Kind::ToChar)
            && self
                .ast
                .child(id, "format")
                .is_some_and(|format| self.ast.is_string(format))
            && self.class.lineage().contains(&GeneratorClass::Spark)
        {
            return self.function_fallback_sql(id);
        }
        let to = match self.ast[id].kind {
            Kind::FromISO8601Date => DType::DATE,
            Kind::ToChar => DType::TEXT,
            _ => DType::TIMESTAMPTZ,
        };
        self.cast_to(self.ast.child(id, "this"), to, false)
    }

    // py: generator.py::Generator.havingmax_sql
    pub fn havingmax_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        let kind = if self.flag(id, "max") { "MAX" } else { "MIN" };
        Ok(format!("{this} HAVING {kind} {expression}"))
    }

    // py: generator.py::Generator.ignorenulls_sql
    // py: generator.py::Generator.respectnulls_sql
    // py: generator.py::Generator._embed_ignore_nulls
    pub fn nulls_sql(&mut self, id: NodeId) -> Sql {
        let text = match self.ast.is(id, Kind::IgnoreNulls) {
            true => "IGNORE NULLS",
            false => "RESPECT NULLS",
        };
        if let Some(this) = self.ast.child(id, "this")
            && self.ast.is_any(
                this,
                self.flags.respect_ignore_nulls_unsupported_expressions,
            )
        {
            let message = format!(
                "RESPECT/IGNORE NULLS is not supported for {} in {}",
                self.ast[this].kind.info().key,
                self.dialect.data.class_name
            );
            self.unsupported(&message)?;
            return self.sql(this);
        }

        let inline = self.ast[id].meta.get("inline").truthy();
        if self.flags.ignore_nulls_in_func && !inline {
            if self.flags.ignore_nulls_before_order {
                // The modifier closest to the aggregate's argument comes first
                let modifier = [Kind::HavingMax, Kind::Order, Kind::Limit]
                    .into_iter()
                    .find_map(|kind| crate::transforms::find_in_scope(&self.ast, id, kind));
                if let Some(modifier) = modifier {
                    let inner = self.required(self.ast.child(modifier, "this"))?;
                    let copy = self.ast.copy(inner);
                    let kind = self.ast[id].kind;
                    let wrapper = make!(self.ast, kind, this = copy);
                    self.ast[wrapper]
                        .meta
                        .insert("inline".into(), Value::Bool(true));
                    self.ast.replace(inner, wrapper);
                    return self.sql_key(id, "this");
                }
            }
            let agg = self.ast.find_all(id, &[Kind::AggFunc], true).next();
            if let Some(agg) = agg {
                let mut sql = self.sql_comment(agg, false)?;
                sql.pop();
                sql = format!("{sql} {text})");
                let comments = self.ast[agg].comments.clone();
                return Ok(self.comment_with(sql, None, &comments, false));
            }
        }
        Ok(format!("{} {text}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.safedivide_sql
    pub fn safedivide_sql(&mut self, id: NodeId) -> Sql {
        self.text_operands(id, &["this", "expression"])?;
        // `None / d` is `NULL / d`
        let n = self.child_or_null(id, "this");
        let n = self.wrapped_binary(n);
        let d = self.required(self.ast.child(id, "expression"))?;
        let d = self.wrapped_binary(d);
        let zero = self.ast.number("0");
        let condition = self.ast.binop(d, Kind::NEQ, &Convert::Node(zero), false);
        let quotient = self.ast.binop(n, Kind::Div, &Convert::Node(d), false);
        let null = make!(self.ast, Kind::Null);
        let if_ = make!(
            self.ast,
            Kind::If,
            this = condition,
            true = quotient,
            false = null
        );
        self.in_place_of(if_, id);
        self.sql(if_)
    }

    /// `new` is written instead of `id`: what is around it is what is around `id`.
    fn in_place_of(&mut self, new: NodeId, id: NodeId) {
        self.ast[new].parent = self.ast[id].parent;
    }

    fn wrapped_binary(&mut self, node: NodeId) -> NodeId {
        match self.ast.is(node, Kind::Binary) {
            true => make!(self.ast, Kind::Paren, this = node),
            false => node,
        }
    }

    // py: generator.py::Generator.nestedjsonselect_sql
    pub fn nestedjsonselect_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.supports_nested_json_select && !self.dialect.data.name.is_empty() {
            self.unsupported("Selecting nested JSON objects with .^ is not supported")?;
        }
        let this = self.sql_key(id, "this")?;
        Ok(format!("{this}.^{}", self.sql_key(id, "expression")?))
    }

    // py: generator.py::Generator.nextvaluefor_sql
    pub fn nextvaluefor_sql(&mut self, id: NodeId) -> Sql {
        let order = match self.ast.child(id, "order") {
            Some(order) => format!(" OVER ({})", self.order_sql(order, true)?),
            None => String::new(),
        };
        Ok(format!(
            "NEXT VALUE FOR {}{order}",
            self.sql_key(id, "this")?
        ))
    }

    // py: generator.py::Generator.concatws_sql
    pub fn concatws_sql(&mut self, id: NodeId) -> Sql {
        self.reach("concatws_sql");
        if self.dialect.concat_ws_coalesce && !self.flag(id, "coalesce") {
            let args = self.nodes(id, "expressions");
            self.ast.set(id, "coalesce", true);
            let mut checks = Vec::with_capacity(args.len());
            for arg in args {
                let null = make!(self.ast, Kind::Null);
                checks.push(self.ast.is_(arg, &Convert::Node(null)));
            }
            let condition = self.ast.or_(&checks, true, true)?;
            let null = make!(self.ast, Kind::Null);
            let case = self.ast.case(None, true);
            let case = self.ast.when(case, condition, null, true);
            let case = self.ast.else_(case, id, true);
            return self.sql(case);
        }
        let mut rest = self.nodes(id, "expressions");
        let mut args = Vec::with_capacity(rest.len());
        if !rest.is_empty() {
            args.push(Value::from(rest[0]));
        }
        rest = rest.split_off(args.len());
        let rest = self.convert_concat_args(id, rest)?;
        args.extend(rest.into_iter().map(Value::from));
        self.func("CONCAT_WS", &args)
    }

    // py: generator.py::Generator.matchagainst_sql
    pub fn matchagainst_sql(&mut self, id: NodeId) -> Sql {
        let mut expressions = self.ast.expressions(id).to_vec();
        if let Some(prefix) = self.flags.match_against_table_prefix
            && !prefix.is_empty()
        {
            for expression in &mut expressions {
                if let Some(node) = expression.as_node()
                    && self.ast.is(node, Kind::Table)
                {
                    *expression = format!("TABLE {}", self.sql(node)?).into();
                }
            }
        }
        let modifier = prefixed(" ", self.str_of(id, "modifier")?);
        let function = self.func("MATCH", &expressions)?;
        let this = self.sql_key(id, "this")?;
        Ok(format!("{function} AGAINST({this}{modifier})"))
    }

    // py: generator.py::Generator.jsonkeyvalue_sql
    pub fn jsonkeyvalue_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        let sep = self.flags.json_key_value_pair_sep;
        Ok(format!("{this}{sep} {expression}"))
    }

    // py: generator.py::Generator.format_sql
    pub fn format_sql(&mut self, id: NodeId) -> Sql {
        if self.flag(id, "is_fmt")
            && let Some(this) = self.ast.child(id, "this")
            && self.ast.is_string(this)
            && self.ast.expressions(id).is_empty()
            && !self.ast.name(id).contains(['{', '}'])
        {
            return self.sql(this);
        }
        self.warn_unsupported_arg(id, "is_fmt")?;
        self.function_fallback_sql(id)
    }

    // py: generator.py::Generator.formatjson_sql
    pub fn formatjson_sql(&mut self, id: NodeId) -> Sql {
        Ok(format!("{} FORMAT JSON", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.formatphrase_sql
    pub fn formatphrase_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        Ok(format!("{this} (FORMAT {})", self.sql_key(id, "format")?))
    }

    // py: generator.py::Generator.teradataconversion_sql
    pub fn teradataconversion_sql(&mut self, id: NodeId) -> Sql {
        self.unsupported("Teradata postfix conversion semantics are not supported")?;
        let this = self.required(self.ast.child(id, "this"))?;
        let to = self.arg(id, "to");
        let mapping = crate::dialects::GeneratorClass::Root.flags().type_mapping;
        let cast = self.ast.cast(this, &to, mapping, true)?;
        self.sql(cast)
    }

    // py: generator.py::Generator.functionspecification_sql
    // py: generator.py::Generator.modelattribute_sql
    pub fn unsupported_empty_sql(&mut self, id: NodeId) -> Sql {
        if self.ast.is(id, Kind::ModelAttribute) {
            self.unsupported("The model!attribute syntax is not supported")?;
            if self.ast[id].parent.is_none() {
                return Ok(String::new());
            }
            let this = self.sql_key(id, "this")?;
            return Ok(format!("{this}!{}", self.sql_key(id, "expression")?));
        }
        self.unsupported("Unsupported Inline UDFs syntax")?;
        Ok(String::new())
    }

    // py: generator.py::Generator.check_sql
    pub fn check_sql(&mut self, id: NodeId) -> Sql {
        Ok(format!("CHECK ({})", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.characterset_sql
    pub fn characterset_sql(&mut self, id: NodeId) -> Sql {
        let default = if self.flag(id, "default") {
            "DEFAULT "
        } else {
            ""
        };
        let this = self.sql_key(id, "this")?;
        Ok(format!("{default}CHARACTER SET={this}"))
    }

    // py: generator.py::Generator.partitionbyrangeproperty_sql
    pub fn partitionbyrangeproperty_sql(&mut self, id: NodeId) -> Sql {
        let partitions = self.expressions(id, Expressions::key("partition_expressions"))?;
        let create = self.expressions(id, Expressions::key("create_expressions"))?;
        let (partitions, create) = (self.wrap_sql(&partitions), self.wrap_sql(&create));
        Ok(format!("PARTITION BY RANGE {partitions} {create}"))
    }

    // py: generator.py::Generator.teradatatitle_sql
    // py: generator.py::Generator.teradatanamed_sql
    pub fn teradata_heading_sql(&mut self, id: NodeId) -> Sql {
        self.unsupported(match self.ast.is(id, Kind::TeradataTitle) {
            true => "Teradata TITLE display headings are not supported",
            false => "Teradata NAMED on subexpressions is not supported",
        })?;
        self.sql_key(id, "this")
    }

    fn func_with_suffix(&mut self, name: &str, args: &[Value], suffix: &str) -> Sql {
        let name = self.normalize_func(name);
        let args = self.format_args(args, ", ")?;
        Ok(format!("{name}({args}{suffix}"))
    }

    fn null_handling(&mut self, id: NodeId) -> Sql {
        Ok(prefixed(" ", self.str_of(id, "null_handling")?))
    }

    // py: generator.py::Generator._jsonobject_sql
    pub fn jsonobject_sql(&mut self, id: NodeId) -> Sql {
        let name = match self.ast.is(id, Kind::JSONObject) {
            true => "JSON_OBJECT",
            false => "JSON_OBJECTAGG",
        };
        self.jsonobject_sql_named(id, name)
    }

    pub(crate) fn jsonobject_sql_named(&mut self, id: NodeId, name: &str) -> Sql {
        let null_handling = self.null_handling(id)?;
        let unique_keys = match self.ast.get(id, "unique_keys") {
            Value::None => "",
            value if value.truthy() => " WITH UNIQUE KEYS",
            _ => " WITHOUT UNIQUE KEYS",
        };
        let return_type = prefixed(" RETURNING ", self.sql_key(id, "return_type")?);
        let encoding = prefixed(" ENCODING ", self.sql_key(id, "encoding")?);
        let args = self.ast.expressions(id).to_vec();
        let suffix = format!("{null_handling}{unique_keys}{return_type}{encoding})");
        self.func_with_suffix(name, &args, &suffix)
    }

    // py: generator.py::Generator.jsonarray_sql
    pub fn jsonarray_sql(&mut self, id: NodeId) -> Sql {
        let null_handling = self.null_handling(id)?;
        let return_type = prefixed(" RETURNING ", self.sql_key(id, "return_type")?);
        let strict = if self.flag(id, "strict") {
            " STRICT"
        } else {
            ""
        };
        let args = self.ast.expressions(id).to_vec();
        let suffix = format!("{null_handling}{return_type}{strict})");
        self.func_with_suffix("JSON_ARRAY", &args, &suffix)
    }

    // py: generator.py::Generator.jsonarrayagg_sql
    pub fn jsonarrayagg_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let order = self.sql_key(id, "order")?;
        let null_handling = self.null_handling(id)?;
        let return_type = prefixed(" RETURNING ", self.sql_key(id, "return_type")?);
        let strict = if self.flag(id, "strict") {
            " STRICT"
        } else {
            ""
        };
        let suffix = format!("{order}{null_handling}{return_type}{strict})");
        self.func_with_suffix("JSON_ARRAYAGG", &[this.into()], &suffix)
    }

    // py: generator.py::Generator.jsoncolumndef_sql
    pub fn jsoncolumndef_sql(&mut self, id: NodeId) -> Sql {
        let path = prefixed(" PATH ", self.sql_key(id, "path")?);
        let nested = self.sql_key(id, "nested_schema")?;
        if !nested.is_empty() {
            return Ok(format!("NESTED{path} {nested}"));
        }
        let this = self.sql_key(id, "this")?;
        let kind = prefixed(" ", self.sql_key(id, "kind")?);
        let format_json = if self.flag(id, "format_json") {
            " FORMAT JSON"
        } else {
            ""
        };
        let ordinality = if self.flag(id, "ordinality") {
            " FOR ORDINALITY"
        } else {
            ""
        };
        Ok(format!("{this}{kind}{format_json}{path}{ordinality}"))
    }

    // py: generator.py::Generator.jsonschema_sql
    pub fn jsonschema_sql(&mut self, id: NodeId) -> Sql {
        let args = self.ast.expressions(id).to_vec();
        self.func("COLUMNS", &args)
    }

    // py: generator.py::Generator.jsontable_sql
    pub fn jsontable_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let path = prefixed(", ", self.sql_key(id, "path")?);
        let error = prefixed(" ", self.str_of(id, "error_handling")?);
        let empty = prefixed(" ", self.str_of(id, "empty_handling")?);
        let schema = self.sql_key(id, "schema")?;
        let suffix = format!("{path}{error}{empty} {schema})");
        self.func_with_suffix("JSON_TABLE", &[this.into()], &suffix)
    }

    // py: generator.py::Generator.openjsoncolumndef_sql
    pub fn openjsoncolumndef_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let kind = self.sql_key(id, "kind")?;
        let path = prefixed(" ", self.sql_key(id, "path")?);
        let as_json = if self.flag(id, "as_json") {
            " AS JSON"
        } else {
            ""
        };
        Ok(format!("{this} {kind}{path}{as_json}"))
    }

    // py: generator.py::Generator.openjson_sql
    pub fn openjson_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let path = prefixed(", ", self.sql_key(id, "path")?);
        let mut with = self.expressions(id, Expressions::default())?;
        if !with.is_empty() {
            let body = self.indent(&with, 0, None, false, false);
            with = format!(" WITH ({}{}", self.seg(&body, ""), self.seg(")", ""));
        }
        Ok(format!("OPENJSON({this}{path}){with}"))
    }

    // py: generator.py::Generator.try_sql
    pub fn try_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.try_supported {
            self.unsupported("Unsupported TRY function")?;
            return self.sql_key(id, "this");
        }
        let this = self.arg(id, "this");
        self.func("TRY", &[this])
    }

    // py: generator.py::Generator.log_sql
    pub fn log_sql(&mut self, id: NodeId) -> Sql {
        self.reach("log_sql");
        let mut this = self.arg(id, "this");
        let mut expression = self.arg(id, "expression");
        if self.dialect.log_base_first == Some(false) {
            std::mem::swap(&mut this, &mut expression);
        } else if self.dialect.log_base_first.is_none()
            && expression.truthy()
            && let Some(base) = this.as_node()
        {
            let name = self.ast.name(base);
            if name == "2" || name == "10" {
                let name = format!("LOG{name}");
                return self.func(&name, &[expression]);
            }
            let message = format!("Unsupported logarithm with base {}", self.sql(base)?);
            self.unsupported(&message)?;
        }
        self.func("LOG", &[this, expression])
    }

    // py: generator.py::Generator.greatest_sql
    // py: generator.py::Generator.least_sql
    // py: generator.py::Generator._extremum_sql
    pub fn extremum_sql(&mut self, id: NodeId) -> Sql {
        let source = self.ast.get(id, "ignore_nulls").clone();
        let target = self.dialect.least_greatest_ignores_nulls;
        // only a boolean can equal the dialect's setting
        if source.is_none()
            || target.is_none()
            || matches!(source, Value::Bool(value) if Some(value) == target)
            || self.ast.expressions(id).is_empty()
        {
            return self.function_fallback_sql(id);
        }
        let name = self.function_name(id);
        self.rewrite_extremum_sql(id, &name, source.truthy())
    }

    // py: generator.py::Generator._rewrite_extremum_sql
    pub(crate) fn rewrite_extremum_sql(
        &mut self,
        id: NodeId,
        name: &str,
        ignore_nulls: bool,
    ) -> Sql {
        let mut args: Vec<NodeId> = self.ast.child(id, "this").into_iter().collect();
        args.extend(self.ast.expressions(id).iter().filter_map(Value::as_node));
        let constant = |ast: &Ast, n: NodeId| ast.is_number(n) || ast.is_string(n);
        // COALESCE rotation repeats every argument, the CASE guard only the nullable ones.
        let volatile = [Kind::Rand, Kind::Randn, Kind::Uuid];
        let repeated: Vec<NodeId> = args
            .iter()
            .copied()
            .filter(|&arg| {
                ignore_nulls
                    || !(constant(&self.ast, arg)
                        || self.ast.is_any(arg, &volatile)
                            && self
                                .ast
                                .iter_expressions(arg)
                                .all(|e| constant(&self.ast, e)))
            })
            .collect();
        let values: Vec<Value> = args.iter().copied().map(Value::Node).collect();
        let unsafe_to_repeat = repeated.iter().any(|&arg| {
            self.ast.walk(arg, true).any(|node| {
                self.ast.is_any(node, &volatile)
                    || self.ast.is(node, Kind::Placeholder) && !self.flag(node, "this")
            })
        });
        if unsafe_to_repeat {
            self.unsupported(&format!(
                "Cannot preserve {name} NULL behavior with potentially volatile arguments or \
                 positional parameters"
            ))?;
            return self.func(name, &values);
        }
        if ignore_nulls {
            // Each non-NULL argument survives as the first value of one COALESCE.
            let mut sqls = Vec::new();
            for &arg in &args {
                sqls.push(Value::from(self.sql(arg)?));
            }
            let mut rotations = Vec::new();
            for start in 0..sqls.len() {
                let mut rotated = sqls.clone();
                rotated.rotate_left(start);
                rotations.push(Value::from(self.extremum_coalesce_sql(&rotated)?));
            }
            return self.func(name, &rotations);
        }
        if repeated.is_empty() {
            return self.func(name, &values);
        }
        let mut checks = Vec::new();
        for arg in repeated {
            let null = make!(self.ast, Kind::Null);
            checks.push(self.ast.is_(arg, &Convert::Node(null)));
        }
        let condition = self.ast.or_(&checks, false, true)?;
        let null = make!(self.ast, Kind::Null);
        let branch = make!(self.ast, Kind::If, this = condition, true = null);
        let case = make!(self.ast, Kind::Case, ifs = vec![branch]);
        let default = self.func(name, &values)?;
        self.ast.set(case, "default", default);
        self.sql(case)
    }

    // py: generator.py::Generator._extremum_coalesce_sql
    pub(crate) fn extremum_coalesce_sql_base(&mut self, args: &[Value]) -> Sql {
        self.reach("_extremum_coalesce_sql");
        self.func("COALESCE", args)
    }

    // py: generator.py::Generator.monthsbetween_sql
    pub fn monthsbetween_sql(&mut self, id: NodeId) -> Sql {
        let name = self.function_name(id);
        let args = ["this", "expression", "roundoff"].map(|key| self.arg(id, key));
        self.func(&name, &args)
    }

    // py: generator.py::Generator.tonumber_sql
    pub fn tonumber_sql(&mut self, id: NodeId) -> Sql {
        self.warn_unsupported_arg(id, "default")?;
        let format = self.arg(id, "format");
        if !self.flags.supports_to_number {
            self.unsupported("Unsupported TO_NUMBER function")?;
        } else if !format.truthy() {
            self.unsupported("Conversion format is required for TO_NUMBER")?;
        } else {
            let this = self.arg(id, "this");
            return self.func("TO_NUMBER", &[this, format]);
        }
        if self.flag(id, "safe") {
            let this = self.arg(id, "this");
            let to = self.ast.data_type(DType::DOUBLE);
            return self.generated(Kind::TryCast, [("this", this), ("to", to.into())]);
        }
        self.cast_to(self.ast.child(id, "this"), DType::DOUBLE, false)
    }

    // py: generator.py::Generator.anyvalue_sql
    pub fn anyvalue_sql(&mut self, id: NodeId) -> Sql {
        self.reach("anyvalue_sql");
        let mut this = self.sql_key(id, "this")?;
        let having = self.sql_key(id, "having")?;
        if !having.is_empty() {
            let kind = if self.flag(id, "max") { "MAX" } else { "MIN" };
            this = format!("{this} HAVING {kind} {having}");
        }
        self.func("ANY_VALUE", &[this.into()])
    }

    // py: generator.py::Generator.nvl2_sql
    pub fn nvl2_sql(&mut self, id: NodeId) -> Sql {
        if self.flags.nvl2_supported {
            return self.function_fallback_sql(id);
        }
        let this = self.required(self.ast.child(id, "this"))?;
        let null = make!(self.ast, Kind::Null);
        let is_null = self.ast.is_(this, &Convert::Node(null));
        let condition = self.ast.not_(is_null, false);
        let then = self.required(self.ast.child(id, "true"))?;
        let case = make!(self.ast, Kind::Case, ifs = Value::List(Vec::new()));
        let case = self.ast.when(case, condition, then, false);
        if let Some(otherwise) = self.ast.child(id, "false") {
            self.ast.else_(case, otherwise, false);
        }
        self.in_place_of(case, id);
        self.sql(case)
    }

    // py: generator.py::Generator.nthvalue_sql
    pub fn nthvalue_sql(&mut self, id: NodeId) -> Sql {
        if matches!(self.ast.get(id, "from_first"), Value::Bool(false)) {
            self.unsupported("NTH_VALUE FROM LAST is not supported")?;
        }
        self.function_fallback_sql(id)
    }

    // py: generator.py::Generator.comprehension_sql
    pub fn comprehension_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        let position = prefixed(", ", self.sql_key(id, "position")?);
        let iterator = self.sql_key(id, "iterator")?;
        let condition = prefixed(" IF ", self.sql_key(id, "condition")?);
        Ok(format!(
            "{this} FOR {expression}{position} IN {iterator}{condition}"
        ))
    }

    // py: generator.py::Generator.columnprefix_sql
    pub fn columnprefix_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        Ok(format!("{this}({})", self.sql_key(id, "expression")?))
    }

    // py: generator.py::Generator.tsordstotimestamp_sql
    // py: generator.py::Generator.tsordstodatetime_sql
    pub fn tsords_cast_sql(&mut self, id: NodeId) -> Sql {
        let to = match self.ast[id].kind {
            Kind::TsOrDsToDatetime => DType::DATETIME,
            _ => DType::TIMESTAMP,
        };
        let this = self.required(self.ast.child(id, "this"))?;
        if self.ast[this].kind == self.ast[id].kind || self.ast.is_type(this, &[to]) {
            return self.sql(this);
        }
        self.cast_to(Some(this), to, true)
    }

    // py: generator.py::Generator.tsordstotime_sql
    // py: generator.py::Generator.tsordstodate_sql
    pub fn tsords_format_sql(&mut self, id: NodeId) -> Sql {
        let is_time = self.ast[id].kind == Kind::TsOrDsToTime;
        let to = if is_time { DType::TIME } else { DType::DATE };
        let format = generator_format_time(self, id)?.filter(|format| !format.is_empty());
        let safe = self.arg(id, "safe");
        if format.is_some_and(|format| {
            is_time || (format != self.dialect.time_format && format != self.dialect.date_format)
        }) {
            let [this, format] = ["this", "format"].map(|key| self.arg(id, key));
            let safe = if is_time { Value::None } else { safe };
            let parsed = make!(self.ast, Kind::StrToTime, this, format, safe);
            return self.cast_to(Some(parsed), to, false);
        }
        let this = self.required(self.ast.child(id, "this"))?;
        if self.ast[this].kind == self.ast[id].kind || self.ast.is_type(this, &[to]) {
            return self.sql(this);
        }
        if !is_time && safe.truthy() {
            let to = self.ast.data_type(to);
            return self.generated(Kind::TryCast, [("this", this.into()), ("to", to.into())]);
        }
        self.cast_to(Some(this), to, false)
    }

    // py: generator.py::Generator.lastday_sql
    pub fn lastday_sql(&mut self, id: NodeId) -> Sql {
        if self.flags.last_day_supports_date_part {
            return self.function_fallback_sql(id);
        }
        if let Some(unit) = self.ast.child(id, "unit")
            && !self.ast.name(unit).eq_ignore_ascii_case("MONTH")
        {
            self.unsupported("Date parts are not supported in LAST_DAY.")?;
        }
        let this = self.arg(id, "this");
        self.func("LAST_DAY", &[this])
    }

    // py: generator.py::Generator.arrayany_sql
    pub fn arrayany_sql(&mut self, id: NodeId) -> Sql {
        if self.flags.can_implement_array_any {
            let this = self.arg(id, "this");
            let expression = self.arg(id, "expression");
            let filtered = make!(self.ast, Kind::ArrayFilter, this, expression);
            let size = make!(self.ast, Kind::ArraySize, this = filtered);
            let zero = self.ast.number("0");
            let not_empty = self.ast.binop(size, Kind::NEQ, &Convert::Node(zero), false);
            return self.sql(not_empty);
        }
        if !self.dialect.data.name.is_empty() {
            self.unsupported("ARRAY_ANY is unsupported")?;
        }
        self.function_fallback_sql(id)
    }

    // py: generator.py::Generator.struct_sql
    pub fn struct_sql(&mut self, id: NodeId) -> Sql {
        self.reach("struct_sql");
        let mut expressions = Vec::new();
        for node in self.nodes(id, "expressions") {
            if !self.ast.is(node, Kind::PropertyEQ) {
                expressions.push(node);
                continue;
            }
            let this = self.required(self.ast.child(node, "this"))?;
            let value = self.required(self.ast.child(node, "expression"))?;
            let name = self.ast.name(node).to_owned();
            let alias = match self.ast.is_string(this) {
                true => Name::Str(&name),
                false => Name::Node(this),
            };
            expressions.push(self.ast.alias_(value, Some(alias), None, None, true)?);
        }
        self.ast.set(id, "expressions", expressions);
        self.function_fallback_sql(id)
    }

    // py: generator.py::Generator.explodinggenerateseries_sql
    pub fn explodinggenerateseries_sql(&mut self, id: NodeId) -> Sql {
        self.reach("explodinggenerateseries_sql");
        let pairs: Vec<(&'static str, Value)> = self.ast[id]
            .kind
            .info()
            .arg_types
            .iter()
            .map(|&(key, _)| (key, self.ast.get(id, key).clone()))
            .filter(|(_, value)| !value.is_none())
            .collect();
        let mut parent = self.ast[id].parent;
        if let Some(node) = parent
            && self.ast.is_any(node, &[Kind::Alias, Kind::TableAlias])
        {
            parent = self.ast[node].parent;
        }
        let series = make!(self.ast, Kind::GenerateSeries);
        for (key, value) in pairs {
            self.ast.set(series, key, value);
        }
        let in_table =
            parent.is_some_and(|parent| self.ast.is_any(parent, &[Kind::Table, Kind::Unnest]));
        if self.flags.supports_exploding_projections && !in_table {
            let unnest = make!(self.ast, Kind::Unnest, expressions = vec![series]);
            return self.sql(unnest);
        }
        if parent.is_some_and(|parent| self.ast.is(parent, Kind::Select)) {
            self.unsupported("GenerateSeries projection unnesting is not supported.")?;
        }
        self.sql(series)
    }

    // py: generator.py::Generator.scoperesolution_sql
    pub fn scoperesolution_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = match self.ast.child(id, "expression") {
            Some(node) if self.ast.is(node, Kind::Func) => {
                let name = self.sql_key(node, "this")?;
                let args = self.ast.expressions(node).to_vec();
                format!("{name}({})", self.format_args(&args, ", ")?)
            }
            _ => self.sql_key(id, "expression")?,
        };
        let this = match this.is_empty() {
            true => Value::None,
            false => this.into(),
        };
        self.scope_resolution(this, expression)
    }

    // py: generator.py::Generator.scope_resolution
    pub fn scope_resolution_base(&mut self, this: Value, rhs: String) -> Sql {
        self.reach("scope_resolution");
        self.func("SCOPE_RESOLUTION", &[this, rhs.into()])
    }

    /// A PARSE_JSON which Spark wrote, for a target that reads it back.
    pub(crate) fn keeps_parse_json(&self, id: NodeId) -> bool {
        self.ast.is(id, Kind::ParseJSON)
            && self.class.lineage().contains(&GeneratorClass::Spark)
            && self.ast[id].meta.get(FROM_SPARK).truthy()
    }

    // py: generator.py::Generator.parsejson_sql
    pub fn parsejson_sql(&mut self, id: NodeId) -> Sql {
        // unlike the Spark 3 that sqlglot targets, Spark 4 has PARSE_JSON (docs/fixes.md)
        let spark = self.keeps_parse_json(id).then_some("PARSE_JSON");
        let Some(name) = self.flags.parse_json_name.or(spark) else {
            return self.sql_key(id, "this");
        };
        let args = ["this", "expression"].map(|key| self.arg(id, key));
        self.func(name, &args)
    }

    // py: generator.py::Generator.rand_sql
    pub fn rand_sql(&mut self, id: NodeId) -> Sql {
        let lower = self.sql_key(id, "lower")?;
        let upper = self.sql_key(id, "upper")?;
        let this = self.arg(id, "this");
        let rand = self.func("RAND", &[this])?;
        match lower.is_empty() || upper.is_empty() {
            true => Ok(rand),
            false => Ok(format!("({upper} - {lower}) * {rand} + {lower}")),
        }
    }

    // py: generator.py::Generator.pad_sql
    pub fn pad_sql(&mut self, id: NodeId) -> Sql {
        let prefix = if self.flag(id, "is_left") { "L" } else { "R" };
        let mut fill = self.sql_key(id, "fill_pattern")?;
        if fill.is_empty() && self.flags.pad_fill_pattern_is_required {
            fill = "' '".to_owned();
        }
        let fill = match fill.is_empty() {
            true => Value::None,
            false => fill.into(),
        };
        let args = [self.arg(id, "this"), self.arg(id, "expression"), fill];
        self.func(&format!("{prefix}PAD"), &args)
    }

    // py: generator.py::Generator.converttimezone_sql
    pub fn converttimezone_sql(&mut self, id: NodeId) -> Sql {
        if self.flags.supports_convert_timezone {
            return self.function_fallback_sql(id);
        }
        let source = self.ast.child(id, "source_tz");
        let target = self.arg(id, "target_tz");
        let mut timestamp = self.ast.child(id, "timestamp");
        if let (Some(source), Some(node)) = (source, timestamp) {
            let cast = self.cast_node(node, DType::TIMESTAMPNTZ, false)?;
            timestamp = Some(make!(
                self.ast,
                Kind::AtTimeZone,
                this = cast,
                zone = source
            ));
        }
        self.generated(
            Kind::AtTimeZone,
            [("this", timestamp.into()), ("zone", target)],
        )
    }

    // py: generator.py::Generator.json_sql
    pub fn json_sql(&mut self, id: NodeId) -> Sql {
        let this = prefixed(" ", self.sql_key(id, "this")?);
        let with = match self.ast.get(id, "with_") {
            Value::None => "",
            value if value.truthy() => " WITH",
            _ => " WITHOUT",
        };
        let unique = if self.flag(id, "unique") {
            " UNIQUE KEYS"
        } else {
            ""
        };
        Ok(format!("JSON{this}{with}{unique}"))
    }

    // py: generator.py::Generator.jsonvalue_sql
    pub fn jsonvalue_sql(&mut self, id: NodeId) -> Sql {
        let path = self.sql_key(id, "path")?;
        let returning = prefixed(" RETURNING ", self.sql_key(id, "returning")?);
        let condition = prefixed(" ", self.sql_key(id, "on_condition")?);
        let this = self.arg(id, "this");
        self.func(
            "JSON_VALUE",
            &[this, format!("{path}{returning}{condition}").into()],
        )
    }

    // py: generator.py::Generator.jsonexists_sql
    pub fn jsonexists_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let path = self.sql_key(id, "path")?;
        let passing = prefixed(
            " PASSING ",
            self.expressions(id, Expressions::key("passing"))?,
        );
        let condition = prefixed(" ", self.sql_key(id, "on_condition")?);
        self.func(
            "JSON_EXISTS",
            &[this.into(), format!("{path}{passing}{condition}").into()],
        )
    }

    // py: generator.py::Generator.min_sql
    // py: generator.py::Generator.max_sql
    pub fn min_max_sql(&mut self, id: NodeId) -> Sql {
        self.warn_unsupported_arg(id, "count")?;
        self.function_fallback_sql(id)
    }

    // py: generator.py::Generator.arrayagg_sql
    pub fn arrayagg_sql(&mut self, id: NodeId) -> Sql {
        self.reach("arrayagg_sql");
        let sql = self.function_fallback_sql(id)?;
        let mut column = self.ast.child(id, "this");
        if let Some(order) = column.filter(|&column| self.ast.is(column, Kind::Order)) {
            column = self.ast.child(order, "this");
        }
        self.add_arrayagg_null_filter(sql, id, column)
    }

    // py: generator.py::Generator._add_arrayagg_null_filter
    pub(crate) fn add_arrayagg_null_filter(
        &mut self,
        sql: String,
        array_agg: NodeId,
        column: Option<NodeId>,
    ) -> Sql {
        // Add a NULL FILTER on the column to mimic the results going from a dialect that excludes
        // nulls on ARRAY_AGG (e.g Spark) to one that doesn't (e.g. DuckDB)
        if self.dialect.array_agg_includes_nulls != Some(true)
            || !self.flag(array_agg, "nulls_excluded")
        {
            return Ok(sql);
        }
        let Some(column) = column else {
            return Ok(sql);
        };

        let parent = self.ast[array_agg].parent;
        if let Some(filter) = parent.filter(|&parent| self.ast.is(parent, Kind::Filter)) {
            let condition = self.ast.child(filter, "expression");
            if let Some(condition) = condition.and_then(|w| self.ast.child(w, "this")) {
                let null = make!(self.ast, Kind::Null);
                let is_null = self.ast.is_(column, &Convert::Node(null));
                let not_null = self.ast.not_(is_null, true);
                let both = self.ast.and_(&[condition, not_null], true, true)?;
                self.ast.replace(condition, both);
            }
        } else if self.ast.find(column, &[Kind::Column], true).is_some() {
            // Do not add the filter if the input is not a column (e.g. literal, struct etc)
            // DISTINCT is already present in the agg function, do not propagate it to FILTER as well
            let this = match self.ast.is(column, Kind::Distinct) {
                true => self.expressions(column, Expressions::default())?,
                false => self.sql(column)?,
            };
            return Ok(format!("{sql} FILTER(WHERE {this} IS NOT NULL)"));
        }
        Ok(sql)
    }

    // py: generator.py::Generator.columns_sql
    pub fn columns_sql(&mut self, id: NodeId) -> Sql {
        let sql = self.function_fallback_sql(id)?;
        Ok(match self.flag(id, "unpack") {
            true => format!("*{sql}"),
            false => sql,
        })
    }

    // py: generator.py::Generator.overlay_sql
    pub fn overlay_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        let from = self.sql_key(id, "from_")?;
        let for_ = prefixed(" FOR ", self.sql_key(id, "for_")?);
        Ok(format!(
            "OVERLAY({this} PLACING {expression} FROM {from}{for_})"
        ))
    }

    // py: generator.py::Generator.todouble_sql
    pub fn todouble_sql(&mut self, id: NodeId) -> Sql {
        self.warn_unsupported_arg(id, "format")?;
        let kind = match self.flag(id, "safe") {
            true => Kind::TryCast,
            false => Kind::Cast,
        };
        let this = self.arg(id, "this");
        let to = self.ast.data_type(DType::DOUBLE);
        self.generated(kind, [("this", this), ("to", to.into())])
    }

    // py: generator.py::Generator.median_sql
    pub fn median_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.supports_median {
            let this = self.arg(id, "this");
            let half = self.ast.number("0.5");
            return self.generated(
                Kind::PercentileCont,
                [("this", this), ("expression", half.into())],
            );
        }
        self.function_fallback_sql(id)
    }

    // py: generator.py::Generator.overflowtruncatebehavior_sql
    pub fn overflowtruncatebehavior_sql(&mut self, id: NodeId) -> Sql {
        let filler = prefixed(" ", self.sql_key(id, "this")?);
        let count = match self.flag(id, "with_count") {
            true => "WITH COUNT",
            false => "WITHOUT COUNT",
        };
        Ok(format!("TRUNCATE{filler} {count}"))
    }

    // py: generator.py::Generator.arraysort_sql
    pub fn arraysort_sql(&mut self, id: NodeId) -> Sql {
        let is = |key: &str, value: bool| {
            self.ast.child(id, key).is_none_or(|node| {
                self.ast.is(node, Kind::Boolean)
                    && matches!(self.ast.get(node, "this"), Value::Bool(v) if *v == value)
            })
        };
        if !is("asc", true) || !is("nulls_first", false) {
            self.unsupported("ARRAY_SORT only sorts ascending with NULLs last")?;
        }
        let args = ["this", "expression"].map(|key| self.arg(id, key));
        self.func("ARRAY_SORT", &args)
    }

    // py: generator.py::Generator.convert_sql
    pub fn convert_sql(&mut self, id: NodeId) -> Sql {
        self.reach("convert_sql");
        let [to, value, style] = ["this", "expression", "style"].map(|key| self.ast.child(id, key));
        let (Some(mut to), Some(value)) = (to, value) else {
            return Ok(String::new());
        };
        let safe = self.ast.get(id, "safe").clone();
        let strict = self.flag(id, "strict");

        let dtype = self.ast.this(to).as_dtype();
        let text = matches!(
            dtype,
            Some(DType::NVARCHAR | DType::VARCHAR | DType::CHAR | DType::NCHAR)
        );
        if text && self.ast.expressions(to).is_empty() {
            let length = self.ast.literal_number("30");
            to = make!(
                self.ast,
                Kind::DataType,
                this = self.ast.this(to).clone(),
                expressions = vec![length],
                nested = false
            );
        }

        let cast = if strict { Kind::Cast } else { Kind::TryCast };
        let mut transformed = None;
        if let Some(style) =
            style.filter(|&style| self.ast.is(style, Kind::Literal) && self.ast.is_int(style))
        {
            let name = self.ast.name(style).to_string();
            let mapping = Dialect::get_or_raise("tsql")?.convert_format_mapping;
            let format = mapping
                .and_then(|mapping| mapping.iter().find(|(key, _)| *key == name))
                .map(|&(_, format)| format);
            if format.is_none() {
                self.unsupported(&format!("Unsupported T-SQL 'style' value: {name}"))?;
            }
            let format = self.ast.literal_string(format.unwrap_or("None"));
            let formatted = |g: &mut Generator, kind| make!(g.ast, kind, this = value, format);
            transformed = match dtype {
                Some(DType::DATE) => Some(formatted(self, Kind::StrToDate)),
                Some(DType::DATETIME | DType::DATETIME2) => Some(formatted(self, Kind::StrToTime)),
                _ if text => {
                    let this = formatted(self, Kind::TimeToStr);
                    Some(make!(self.ast, cast, this, to, safe = safe.clone()))
                }
                Some(DType::TEXT) => Some(formatted(self, Kind::TimeToStr)),
                _ => None,
            };
        }
        let transformed = match transformed {
            Some(node) => node,
            None => make!(self.ast, cast, this = value, to, safe),
        };
        self.sql(transformed)
    }

    // py: generator.py::Generator.variance_sql
    pub fn variance_sql(&mut self, id: NodeId) -> Sql {
        self.reach("variance_sql");
        self.variance_over(id, None)
    }

    // py: generator.py::Generator.arraysize_sql
    pub fn arraysize_sql(&mut self, id: NodeId) -> Sql {
        self.reach("arraysize_sql");
        let mut dimension = self.ast.child(id, "expression");
        if let Some(node) = dimension
            && self.flags.array_size_dim_required.is_none()
        {
            if !(self.ast.is_int(node) && self.ast.name(node) == "1") {
                self.unsupported("Cannot transpile dimension argument for ARRAY_LENGTH")?;
            }
            dimension = None;
        }
        if self.flags.array_size_dim_required == Some(true) && dimension.is_none() {
            dimension = Some(self.ast.number("1"));
        }
        let args = [self.arg(id, "this"), dimension.into()];
        self.func(self.flags.array_size_name, &args)
    }

    // py: generator.py::Generator.translatecharacters_sql
    pub fn translatecharacters_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        let with_error = if self.flag(id, "with_error") {
            " WITH ERROR"
        } else {
            ""
        };
        Ok(format!("TRANSLATE({this} USING {expression}{with_error})"))
    }

    // py: generator.py::Generator.decodecase_sql
    pub fn decodecase_sql(&mut self, id: NodeId) -> Sql {
        if self.flags.supports_decode_case {
            let args = self.ast.expressions(id).to_vec();
            return self.func("DECODE", &args);
        }
        let nodes = self.nodes(id, "expressions");
        let Some((&subject, rest)) = nodes.split_first() else {
            return Err(SqlglotError::Value("missing required argument".to_owned()));
        };
        let mut ifs = Vec::new();
        for pair in rest.as_chunks::<2>().0 {
            let (mut search, result) = (pair[0], pair[1]);
            let condition = if self.ast.is(search, Kind::Literal) {
                self.ast
                    .binop(subject, Kind::EQ, &Convert::Node(search), false)
            } else if self.ast.is(search, Kind::Null) {
                let null = make!(self.ast, Kind::Null);
                self.ast.is_(subject, &Convert::Node(null))
            } else {
                if self.ast.is(search, Kind::Binary) {
                    search = self.ast.paren(search, true);
                }
                let equal = self
                    .ast
                    .binop(subject, Kind::EQ, &Convert::Node(search), false);
                let null = make!(self.ast, Kind::Null);
                let left = self.ast.is_(subject, &Convert::Node(null));
                let null = make!(self.ast, Kind::Null);
                let right = self.ast.is_(search, &Convert::Node(null));
                let both = self.ast.and_(&[left, right], false, true)?;
                self.ast.or_(&[equal, both], false, true)?
            };
            ifs.push(make!(self.ast, Kind::If, this = condition, true = result));
        }
        let default = (rest.len() % 2 == 1).then(|| rest[rest.len() - 1]);
        let case = make!(self.ast, Kind::Case, ifs = ifs, default = default);
        self.in_place_of(case, id);
        self.sql(case)
    }

    // py: generator.py::Generator.semanticview_sql
    pub fn semanticview_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let this = self.seg(&this, "");
        let mut clauses = [
            ("dimensions", "DIMENSIONS"),
            ("metrics", "METRICS"),
            ("facts", "FACTS"),
        ]
        .map(|(key, _)| key.to_owned());
        for (slot, (key, word)) in clauses.iter_mut().zip([
            ("dimensions", "DIMENSIONS"),
            ("metrics", "METRICS"),
            ("facts", "FACTS"),
        ]) {
            let args = Expressions {
                dynamic: true,
                skip_first: true,
                skip_last: true,
                ..Expressions::key(key)
            };
            let list = self.expressions(id, args)?;
            *slot = match list.is_empty() {
                true => list,
                false => self.seg(&format!("{word} {list}"), " "),
            };
        }
        let [dimensions, metrics, facts] = clauses;
        let mut filter = self.sql_key(id, "where")?;
        if !filter.is_empty() {
            filter = self.seg(&format!("WHERE {filter}"), " ");
        }
        let clauses = match self.flag(id, "dimensions_first") {
            true => format!("{dimensions}{metrics}{facts}"),
            false => format!("{metrics}{facts}{dimensions}"),
        };
        let body = self.indent(&format!("{this}{clauses}{filter}"), 0, None, true, false);
        Ok(format!("SEMANTIC_VIEW({body}{}", self.seg(")", "")))
    }

    // py: generator.py::Generator.datefromunixdate_sql
    pub fn datefromunixdate_sql(&mut self, id: NodeId) -> Sql {
        let epoch = self.ast.literal_string("1970-01-01");
        let date = self.cast_node(epoch, DType::DATE, false)?;
        let unit = self.ast.var(Name::Str("DAY"))?;
        let expression = self.arg(id, "this");
        self.generated(
            Kind::DateAdd,
            [
                ("this", date.into()),
                ("expression", expression),
                ("unit", unit.into()),
            ],
        )
    }

    // py: generator.py::space_sql
    pub fn space_sql(&mut self, id: NodeId) -> Sql {
        let space = self.ast.literal_string(" ");
        let times = self.arg(id, "this");
        self.generated(Kind::Repeat, [("this", space.into()), ("times", times)])
    }

    // py: generator.py::Generator.uuid_sql
    pub fn uuid_sql(&mut self, id: NodeId) -> Sql {
        let sql = self.func("UUID", &[])?;
        if self.flag(id, "is_string") && !self.dialect.uuid_is_string_type {
            let node = self.ast.var(Name::Str(&sql))?;
            return self.cast_to(Some(node), DType::VARCHAR, true);
        }
        Ok(sql)
    }

    // py: generator.py::Generator.initcap_sql
    pub fn initcap_sql(&mut self, id: NodeId) -> Sql {
        self.reach("initcap_sql");
        let mut delimiters = self.ast.child(id, "expression");
        if let Some(node) = delimiters {
            if self.ast.is_string(node)
                && self.ast.this(node).as_str()
                    == Some(self.dialect.initcap_default_delimiter_chars)
            {
                delimiters = None;
            } else if !self.dialect.initcap_supports_custom_delimiters {
                self.unsupported("INITCAP does not support custom delimiters")?;
                delimiters = None;
            }
        }
        let args = [self.arg(id, "this"), delimiters.into()];
        self.func("INITCAP", &args)
    }

    // py: generator.py::Generator.localtime_sql
    // py: generator.py::Generator.localtimestamp_sql
    pub fn localtime_sql(&mut self, id: NodeId) -> Sql {
        let name = match self.ast.is(id, Kind::Localtime) {
            true => "LOCALTIME",
            false => "LOCALTIMESTAMP",
        };
        let this = self.arg(id, "this");
        match this.truthy() {
            true => self.func(name, &[this]),
            false => Ok(name.to_owned()),
        }
    }

    // py: generator.py::Generator.datetrunc_sql
    pub fn datetrunc_sql(&mut self, id: NodeId) -> Sql {
        self.reach("datetrunc_sql");
        self.warn_unsupported_arg(id, "century_from_zero")?;
        if let Some(unit) = crate::dialects::helpers::unit_node(&mut self.ast, id)
            && self.ast.is_string(unit)
        {
            let name = self.ast.name(unit).to_owned();
            if ["WEEK_OF_MONTH", "WEEK_OF_YEAR"].contains(&name.to_uppercase().as_str()) {
                self.unsupported(&format!("Unexpected interval unit: {name}"))?;
            }
        }
        self.function_fallback_sql(id)
    }

    // py: generator.py::Generator.chr_sql
    pub fn chr_sql(&mut self, id: NodeId) -> Sql {
        self.chr_sql_named(id, "CHR")
    }

    pub(crate) fn chr_sql_named(&mut self, id: NodeId, name: &str) -> Sql {
        self.reach("chr_sql");
        let args = self.nodes(id, "expressions");
        if args.len() > 1 && !self.flags.supports_multi_arg_chr {
            let mut chain: Option<NodeId> = None;
            for arg in args {
                let arg = self.ast.copy(arg);
                let chr = make!(self.ast, Kind::Chr, expressions = vec![arg]);
                chain = Some(match chain {
                    Some(left) => make!(self.ast, Kind::DPipe, this = left, expression = chr),
                    None => chr,
                });
            }
            let chain = self.required(chain)?;
            return self.sql(chain);
        }
        let this = self.expressions(id, Expressions::default())?;
        let using = prefixed(" USING ", self.sql_key(id, "charset")?);
        self.func(name, &[format!("{this}{using}").into()])
    }

    // py: generator.py::Generator.weightstring_sql
    pub fn weightstring_sql(&mut self, id: NodeId) -> Sql {
        let to = prefixed(" AS ", self.sql_key(id, "to")?);
        let this = self.sql_key(id, "this")?;
        self.func("WEIGHT_STRING", &[format!("{this}{to}").into()])
    }

    // py: generator.py::Generator.per_sql
    pub fn per_sql(&mut self, id: NodeId) -> Sql {
        let mut keys = Vec::new();
        for key in self.nodes(id, "expressions") {
            keys.push(
                match self.ast.is(key, Kind::Ordered) && self.flag(key, "with_fill") {
                    true => {
                        let this = self.sql_key(key, "this")?;
                        format!("{this} {}", self.sql_key(key, "with_fill")?)
                    }
                    false => self.sql(key)?,
                },
            );
        }
        let this = self.sql_key(id, "this")?;
        Ok(format!("{this} PER ({})", keys.join(", ")))
    }
}

fn replace_code_points(text: &str, marker: &str, template: &str) -> String {
    let (before, after) = template.split_once(r"\1").unwrap_or((template, ""));
    let (before, after) = (before.replace(r"\\", "\\"), after.replace(r"\\", "\\"));
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some(tail) = rest.strip_prefix(marker) {
            let digits = tail.len() - tail.trim_start_matches(|c: char| c.is_numeric()).len();
            if digits > 0 {
                out.push_str(&before);
                out.push_str(&tail[..digits]);
                out.push_str(&after);
                rest = &tail[digits..];
                continue;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::radix;

    #[test]
    fn radix_reads_what_python_int_reads() {
        assert_eq!(radix("1234_5678", 16).unwrap(), "305419896");
        assert_eq!(radix("-0x0F", 16).unwrap(), "-15");
        let max = "f".repeat(33);
        assert_eq!(
            radix(&max, 16).unwrap(),
            "5444517870735015415413993718908291383295"
        );
        assert!(radix("_1", 16).is_err());
        assert!(radix(&"f".repeat(4000), 16).is_err());
    }
}
