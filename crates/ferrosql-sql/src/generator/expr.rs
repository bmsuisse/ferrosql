//! The expression methods of `sqlglot/generator.py`: names, literals, operators, predicates,
//! casts, windows and functions.

use super::{Expressions, Generator, Sql, csv, is_space};
use crate::ast::{Ast, DType, Kind, NodeId, Value, str_repr};
use crate::dialects::Dialect;
use crate::dialects::helpers::{generator_format_time, unit_to_str};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name, PyScalar};
use crate::log::{Source, log};
use crate::optimizer::annotate_types::{annotate_types, inferred_type};
use crate::optimizer::schema::MappingSchema;
use crate::tokenizer_core::{py_int_valid, py_isspace};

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

/// `name x`, or nothing for an empty `x`.
fn prefixed(prefix: &str, sql: String) -> String {
    match sql.is_empty() {
        true => sql,
        false => format!("{prefix}{sql}"),
    }
}

/// `exp.DataType.REAL_TYPES` and `INTEGER_TYPES`.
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

/// `int(text) + offset` for a decimal integer of any length, much larger than `offset`
/// whenever it does not fit a machine word.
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

impl Generator {
    // py: generator.py::Generator.column_parts
    pub(crate) fn column_parts_base(&mut self, id: NodeId) -> Sql {
        self.reach("column_parts");
        if self.flag(id, "shadow") && self.dialect.projection_aliases_shadow_source_names {
            return self.sql_key(id, "this");
        }
        let mut parts = Vec::new();
        for key in ["catalog", "db", "table", "this"] {
            if self.flag(id, key) {
                parts.push(self.sql_key(id, key)?);
            }
        }
        Ok(parts.join("."))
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
        self.reach("identifier_sql");
        let name = self.ast.name(id);
        let lower = name.to_lowercase();
        let quoted = self.flag(id, "quoted");
        let mut text = match self.options.normalize && !quoted {
            true => lower.clone(),
            false => name.to_owned(),
        };
        let (start, end) = (self.dialect.identifier_start, self.dialect.identifier_end);
        for (char, escaped) in self.identifier_escapes() {
            text = text.replace(char, escaped);
        }
        if text.contains(end) {
            text = text.replace(end, &self.escaped_identifier_end);
        }
        if quoted
            || self.dialect.can_quote(&self.ast, id, self.options.identify)
            || self.flags.reserved_keywords.contains(&lower.as_str())
            || (!self.dialect.identifiers_can_start_with_digit
                && text.chars().next().is_some_and(char::is_numeric))
        {
            text = [start, &self.replace_line_breaks(&text), end].concat();
        }
        Ok(text)
    }

    // py: generator.py::Generator.literal_sql
    pub fn literal_sql(&mut self, id: NodeId) -> Sql {
        let text = self.ast.this(id).as_str().unwrap_or("");
        if !self.ast.is_string(id) {
            return Ok(text.to_owned());
        }
        let (start, end) = (self.dialect.quote_start, self.dialect.quote_end);
        Ok([start, &self.escape_str(text, true), end].concat())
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
                sql.push_str(&format!("{} ({list})", self.seg(keyword, " ")));
            }
        }
        Ok(sql)
    }

    // py: generator.py::Generator.var_sql
    pub fn this_sql(&mut self, id: NodeId) -> Sql {
        self.sql_key(id, "this")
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
        let this = self.sql_key(id, "this")?;
        Ok(format!("{this}.{}", self.sql_key(id, "expression")?))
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
        self.apply_index_offset(this, items, delta, positional, types)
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

    /// Whether a subscript written without `OFFSET` moves.
    fn shifts_index(&mut self, this: Option<NodeId>, index: NodeId) -> Result<bool, SqlglotError> {
        if !self.ast.is_int(index) {
            let kind = self.literal_type(index)?;
            if !self.ast.is_type(kind, &INTEGER_TYPES) {
                return Ok(false);
            }
        }
        let Some(this) = this else {
            return Ok(false);
        };
        if self.is_shiftable_container(this) {
            return Ok(true);
        }
        let annotated = self.literal_type(this)?;
        Ok(self.is_shiftable_container(annotated))
    }

    /// Annotates a copy of a column-free expression, e.g. a literal array or integer arithmetic.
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

    /// The expression whose type `apply_index_offset` reads for the bracket's `this`.
    fn container_of(&self, mut this: NodeId) -> NodeId {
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
            format!("({list})")
        };
        Ok(format!("{}{is_global} IN {set}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.between_sql
    pub fn between_sql(&mut self, id: NodeId) -> Sql {
        self.reach("between_sql");
        let this = self.sql_key(id, "this")?;
        let low = self.sql_key(id, "low")?;
        let high = self.sql_key(id, "high")?;
        let symmetric = self.ast.get(id, "symmetric").clone();
        let supported = self.flags.supports_between_flags;
        if symmetric.truthy() && !supported {
            return Ok(format!(
                "({this} BETWEEN {low} AND {high} OR {this} BETWEEN {high} AND {low})"
            ));
        }
        let flag = match symmetric {
            value if value.truthy() => " SYMMETRIC",
            Value::Bool(false) if supported => " ASYMMETRIC",
            _ => "",
        };
        Ok(format!("{this} BETWEEN{flag} {low} AND {high}"))
    }

    // py: generator.py::Generator._like_sql
    pub fn like_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.supports_like_quantifiers && self.is_quantified(id) {
            return self.expanded_like_sql(id, None);
        }
        let like = if self.ast.is(id, Kind::Like) {
            "LIKE"
        } else {
            "ILIKE"
        };
        match self.flag(id, "negate") {
            true => self.binary(id, &format!("NOT {like}")),
            false => self.binary(id, like),
        }
    }

    /// The `ALL` and `ANY` branch of `_like_sql`: one `LIKE` for each pattern.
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
            let args = [
                ("this", this),
                ("expression", pattern.into()),
                ("negate", negate),
            ];
            let mut like = self.ast.create(kind, args);
            if let Some(escape) = escape.and_then(|e| self.ast.child(e, "expression")) {
                let escape = self.ast.copy(escape);
                let args = [("this", like.into()), ("expression", escape.into())];
                like = self.ast.create(Kind::Escape, args);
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

    /// Whether the right side is `ALL (...)` or `ANY (...)`.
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
        enum Step {
            Node(Option<NodeId>),
            Sql(String),
        }
        let mut op = op.to_owned();
        let mut sqls = String::new();
        let mut stack = vec![Step::Node(Some(expression))];
        let kind = self.ast[expression].kind;
        let is_is = kind == Kind::Is && (op == "IS" || op == "IS NOT");
        let negate = self.ast.get(expression, "negate").clone();

        while let Some(step) = stack.pop() {
            let node = match step {
                Step::Sql(sql) => {
                    sqls.push_str(&sql);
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
                sqls.push_str(&self.sql(node)?);
                continue;
            }
            if self.flag(node, "operator") {
                op = self.sql_key(node, "operator")?;
                if !self.flags.bare_operators.contains(&op.as_str()) {
                    op = format!("OPERATOR({op})");
                }
            } else if is_is {
                op = if self.flag(node, "negate") {
                    "IS NOT"
                } else {
                    "IS"
                }
                .to_owned();
            }
            let comments = self.ast[node].comments.clone();
            let commented = self.comment_with(op.clone(), None, &comments, false);
            stack.push(Step::Node(self.ast.child(node, "expression")));
            stack.push(Step::Sql([" ", &commented, " "].concat()));
            stack.push(Step::Node(self.ast.child(node, "this")));
        }
        if self.loses_grouping(expression) {
            return Ok(format!("({sqls})"));
        }
        Ok(sqls)
    }

    // py: generator.py::Generator.connector_sql
    pub fn connector_sql(&mut self, id: NodeId) -> Sql {
        enum Step {
            Node(NodeId),
            Op(String),
        }
        let mut stack = vec![Step::Node(id)];
        let mut sqls: Vec<String> = Vec::new();
        let mut ops: Vec<String> = Vec::new();
        while let Some(step) = stack.pop() {
            let sql = match step {
                Step::Op(op) => op,
                Step::Node(node) if self.ast.is(node, Kind::Connector) => {
                    let mut op = self.ast[node].kind.info().key.to_uppercase();
                    if let Some(right) = self.ast.child(node, "expression") {
                        stack.push(Step::Node(right));
                    }
                    ops.push(op.clone());
                    if !self.ast[node].comments.is_empty() && self.options.comments {
                        let comments = self.ast[node].comments.clone();
                        op = self.comment_with(op, None, &comments, false);
                        ops.push(op.clone());
                    }
                    stack.push(Step::Op(op));
                    if let Some(left) = self.ast.child(node, "this") {
                        stack.push(Step::Node(left));
                    }
                    continue;
                }
                Step::Node(node) => self.sql(node)?,
            };
            match sqls.last_mut() {
                Some(last) if ops.contains(last) => {
                    last.push(' ');
                    last.push_str(&sql);
                }
                _ => sqls.push(sql),
            }
        }
        let sep = match self.options.pretty && self.too_wide(&sqls) {
            true => "\n",
            false => " ",
        };
        Ok(sqls.join(sep))
    }

    // py: generator.py::Generator.not_sql
    pub fn not_sql(&mut self, id: NodeId) -> Sql {
        self.reach("not_sql");
        Ok(format!("NOT {}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.paren_sql
    pub fn paren_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let indented = self.indent(&this, 0, None, false, false);
        let sql = self.seg(&indented, "");
        Ok(format!("({sql}{}", self.seg(")", "")))
    }

    // py: generator.py::Generator.neg_sql
    pub fn neg_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let sep = if this.starts_with('-') { " " } else { "" };
        Ok(format!("-{sep}{this}"))
    }

    // py: generator.py::Generator.alias_sql
    pub fn alias_sql(&mut self, id: NodeId) -> Sql {
        let alias = prefixed(" AS ", self.sql_key(id, "alias")?);
        let mut sql = self.sql_key(id, "this")?;
        sql.push_str(&alias);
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
                let null = self.ast.create(Kind::Null, []);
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
        if self.options.pretty && self.too_wide(&statements) {
            return Ok(self.indent(&statements.join("\n"), 0, None, true, true));
        }
        Ok(statements.join(" "))
    }

    pub(crate) fn case_entry(&mut self, id: NodeId) -> Sql {
        self.case_sql(id)
    }

    // py: generator.py::Generator.if_sql
    pub fn if_sql(&mut self, id: NodeId) -> Sql {
        self.reach("if_sql");
        let default = self.ast.get(id, "false").clone();
        let case = self
            .ast
            .create(Kind::Case, [("ifs", vec![id].into()), ("default", default)]);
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
        let format = prefixed(" FORMAT ", self.sql_key(id, "format")?);
        let to = prefixed(" ", self.sql_key(id, "to")?);
        let action = prefixed(" ", self.sql_key(id, "action")?);
        let mut default = self.sql_key(id, "default")?;
        if !default.is_empty() {
            default = format!(" DEFAULT {default} ON CONVERSION ERROR");
        }
        let this = self.sql_key(id, "this")?;
        let prefix = safe_prefix.unwrap_or("");
        Ok(format!(
            "{prefix}CAST({this} AS{to}{default}{format}{action})"
        ))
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

    // py: generator.py::Generator.anonymous_sql
    pub fn anonymous_sql(&mut self, id: NodeId) -> Sql {
        let qualified = self.ast[id].parent.is_some_and(|parent| {
            self.ast.is(parent, Kind::Dot) && self.ast.child(parent, "expression") == Some(id)
        });
        let name = self.sql_key(id, "this")?;
        let args = self.ast.expressions(id).to_vec();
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
            *arg = self.ast.create(
                Kind::Coalesce,
                [("this", (*arg).into()), ("expressions", vec![empty].into())],
            );
        }
        Ok(args)
    }

    /// `_with_inferred_type(e).is_type(ARRAY)`.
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
            result = self.ast.create(
                Kind::DPipe,
                [("this", result.into()), ("expression", arg.into())],
            );
        }
        let subscripted = self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is(parent, Kind::Bracket))
            && self.ast[id].arg_key.as_deref() == Some("this");
        if self.ast.is(result, Kind::DPipe) && subscripted {
            result = self.ast.create(Kind::Paren, [("this", result.into())]);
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
                    by.push(self.ast.create(Kind::Null, []));
                }
                order = Some(self.ast.create(Kind::Order, [("expressions", by.into())]));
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
        let mut args = self.expressions(id, Expressions::flat("expressions"))?;
        if args.contains(',') {
            args = format!("({args})");
        }
        Ok(format!("{args} -> {}", self.sql_key(id, "this")?))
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
            let nullif = self.ast.create(
                Kind::Nullif,
                [("this", copy.into()), ("expression", zero.into())],
            );
            self.ast.replace(divisor, nullif);
        }
    }

    // py: generator.py::Generator.div_sql
    pub fn div_sql(&mut self, id: NodeId) -> Sql {
        self.reach("div_sql");
        let (left, right) = (self.ast.child(id, "this"), self.ast.child(id, "expression"));
        self.nullif_zero_divisor(id);
        let typed = self.flag(id, "typed");
        if let (Some(left), Some(right)) = (left, right) {
            // sqlglot tests the operand as it was, and divides by what now stands there
            let divisor = self.ast.child(id, "expression").unwrap_or(right);
            if self.dialect.typed_division && !typed {
                if !self.ast.is_type(left, &REAL_TYPES) && !self.ast.is_type(right, &REAL_TYPES) {
                    let copy = self.ast.copy(left);
                    let cast = self.cast_node(copy, DType::DOUBLE, false)?;
                    self.ast.replace(left, cast);
                }
            } else if !self.dialect.typed_division
                && typed
                && self.ast.is_type(left, &INTEGER_TYPES)
                && self.ast.is_type(right, &INTEGER_TYPES)
            {
                let exact = |id| self.ast.is_int(id) || self.ast.is(id, Kind::Cast);
                if exact(left)
                    && exact(right)
                    && (self.flag(id, "safe") || !self.flags.safe_int_division)
                {
                    let int_div = self.ast.create(
                        Kind::IntDiv,
                        [("this", left.into()), ("expression", divisor.into())],
                    );
                    return self.sql(int_div);
                }
                return self.truncated_div_sql(left, divisor);
            }
        }
        self.binary(id, "/")
    }

    // py: generator.py::Generator._truncated_div_sql
    fn truncated_div_sql(&mut self, this: NodeId, divisor: NodeId) -> Sql {
        let mut div = self
            .ast
            .binop(this, Kind::Div, &Convert::Node(divisor), false);
        if self.flags.cast_to_int_rounds {
            div = self.ast.create(Kind::Trunc, [("this", div.into())]);
        }
        let to = self.ast.data_type(DType::BIGINT);
        let cast = self
            .ast
            .create(Kind::Cast, [("this", div.into()), ("to", to.into())]);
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
        let Some(operator) = self.flags.int_div_operator else {
            // `None / x` and `x / None` both put a NULL where the operand is missing
            let this = self.child_or_null(id, "this");
            let divisor = self.child_or_null(id, "expression");
            return self.truncated_div_sql(this, divisor);
        };
        let mut node = Some(id);
        while let Some(int_div) = node.filter(|&node| self.ast.is(node, Kind::IntDiv)) {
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

    /// `node.set(key, exp._wrap(child, exp.Binary))`.
    fn wrap_binary(&mut self, node: NodeId, key: &'static str, child: NodeId) {
        if self.ast.is(child, Kind::Binary) {
            let paren = self.ast.create(Kind::Paren, [("this", child.into())]);
            self.ast.set(node, key, paren);
        }
    }

    // py: generator.py::Generator.collate_sql
    pub fn collate_sql(&mut self, id: NodeId) -> Sql {
        self.reach("collate_sql");
        match self.flags.collate_is_func {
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

/// `str(int(text, radix))` for `radix` 2 or 16: any size, up to CPython's default digit limit.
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

/// `UNSUPPORTED_TEMPLATE`.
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

    /// `exp.cast(node, to)`, with the generator's dialect when `dialect` is set.
    pub(crate) fn cast_node(
        &mut self,
        node: NodeId,
        to: DType,
        dialect: bool,
    ) -> Result<NodeId, SqlglotError> {
        let to = self.ast.data_type(to);
        let flags = match dialect {
            true => self.flags,
            false => crate::dialects::GeneratorClass::Root.flags(),
        };
        Ok(self.ast.cast(node, &to.into(), flags.type_mapping, true)?)
    }

    /// `self.sql(exp.cast(node, to))`.
    fn cast_to(&mut self, node: Option<NodeId>, to: DType, dialect: bool) -> Sql {
        let node = self.required(node)?;
        let cast = self.cast_node(node, to, dialect)?;
        self.sql(cast)
    }

    fn child_or_null(&mut self, id: NodeId, key: &str) -> NodeId {
        match self.ast.child(id, key) {
            Some(child) => child,
            None => self.ast.create(Kind::Null, []),
        }
    }

    pub(super) fn required(&self, node: Option<NodeId>) -> Result<NodeId, SqlglotError> {
        node.ok_or_else(|| SqlglotError::parse("SQL cannot be None".to_owned()))
    }

    fn arg(&self, id: NodeId, key: &str) -> Value {
        self.ast.get(id, key).clone()
    }

    /// `self.sql(exp.kind(**args))`.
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
                    let wrapper = self.ast.create(kind, [("this", copy.into())]);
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
        // `None / d` is `NULL / d`
        let n = self.child_or_null(id, "this");
        let n = self.wrapped_binary(n);
        let d = self.required(self.ast.child(id, "expression"))?;
        let d = self.wrapped_binary(d);
        let zero = self.ast.number("0");
        let condition = self.ast.binop(d, Kind::NEQ, &Convert::Node(zero), false);
        let quotient = self.ast.binop(n, Kind::Div, &Convert::Node(d), false);
        let null = self.ast.create(Kind::Null, []);
        self.generated(
            Kind::If,
            [
                ("this", condition.into()),
                ("true", quotient.into()),
                ("false", null.into()),
            ],
        )
    }

    /// `exp._wrap(node, exp.Binary)`.
    fn wrapped_binary(&mut self, node: NodeId) -> NodeId {
        match self.ast.is(node, Kind::Binary) {
            true => self.ast.create(Kind::Paren, [("this", node.into())]),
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
                let null = self.ast.create(Kind::Null, []);
                checks.push(self.ast.is_(arg, &Convert::Node(null)));
            }
            let condition = self.ast.or_(&checks, true, true)?;
            let null = self.ast.create(Kind::Null, []);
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
        self.unsupported(match self.ast.is(id, Kind::ModelAttribute) {
            true => "The model!attribute syntax is not supported",
            false => "Unsupported Inline UDFs syntax",
        })?;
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

    /// `self.func(name, *args, suffix=suffix)`; the suffix closes the parenthesis.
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
                sqls.push(Value::Str(self.sql(arg)?));
            }
            let mut rotations = Vec::new();
            for start in 0..sqls.len() {
                let mut rotated = sqls.clone();
                rotated.rotate_left(start);
                rotations.push(Value::Str(self.extremum_coalesce_sql(&rotated)?));
            }
            return self.func(name, &rotations);
        }
        if repeated.is_empty() {
            return self.func(name, &values);
        }
        let mut checks = Vec::new();
        for arg in repeated {
            let null = self.ast.create(Kind::Null, []);
            checks.push(self.ast.is_(arg, &Convert::Node(null)));
        }
        let condition = self.ast.or_(&checks, false, true)?;
        let null = self.ast.create(Kind::Null, []);
        let branch = self.ast.create(
            Kind::If,
            [("this", condition.into()), ("true", null.into())],
        );
        let case = self.ast.create(Kind::Case, [("ifs", vec![branch].into())]);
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
        let null = self.ast.create(Kind::Null, []);
        let is_null = self.ast.is_(this, &Convert::Node(null));
        let condition = self.ast.not_(is_null, false);
        let then = self.required(self.ast.child(id, "true"))?;
        let case = self
            .ast
            .create(Kind::Case, [("ifs", Value::List(Vec::new()))]);
        let case = self.ast.when(case, condition, then, false);
        if let Some(otherwise) = self.ast.child(id, "false") {
            self.ast.else_(case, otherwise, false);
        }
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
            let parsed = self.ast.create(
                Kind::StrToTime,
                [("this", this), ("format", format), ("safe", safe)],
            );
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
            let original = self.ast.create(Kind::ArraySize, [("this", this.clone())]);
            let this = this.as_node().map(|node| self.ast.copy(node));
            let filtered = self.ast.create(
                Kind::ArrayFilter,
                [("this", this.into()), ("expression", expression)],
            );
            let size = self
                .ast
                .create(Kind::ArraySize, [("this", filtered.into())]);
            let zero = self.ast.number("0");
            let not_empty = self.ast.binop(size, Kind::NEQ, &Convert::Node(zero), false);
            let zero = self.ast.number("0");
            let empty = self
                .ast
                .binop(original, Kind::EQ, &Convert::Node(zero), false);
            let either = self.ast.or_(&[empty, not_empty], true, true)?;
            let paren = self.ast.paren(either, true);
            return self.sql(paren);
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
        let series = self.ast.create(Kind::GenerateSeries, []);
        for (key, value) in pairs {
            self.ast.set(series, key, value);
        }
        let in_table =
            parent.is_some_and(|parent| self.ast.is_any(parent, &[Kind::Table, Kind::Unnest]));
        if self.flags.supports_exploding_projections && !in_table {
            let unnest = self
                .ast
                .create(Kind::Unnest, [("expressions", vec![series].into())]);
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

    // py: generator.py::Generator.parsejson_sql
    pub fn parsejson_sql(&mut self, id: NodeId) -> Sql {
        let Some(name) = self.flags.parse_json_name else {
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
            timestamp = Some(self.ast.create(
                Kind::AtTimeZone,
                [("this", cast.into()), ("zone", source.into())],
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
                let null = self.ast.create(Kind::Null, []);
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
            to = self.ast.create(
                Kind::DataType,
                [
                    ("this", self.ast.this(to).clone()),
                    ("expressions", vec![length].into()),
                    ("nested", false.into()),
                ],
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
            let formatted = |g: &mut Generator, kind| {
                g.ast
                    .create(kind, [("this", value.into()), ("format", format.into())])
            };
            transformed = match dtype {
                Some(DType::DATE) => Some(formatted(self, Kind::StrToDate)),
                Some(DType::DATETIME | DType::DATETIME2) => Some(formatted(self, Kind::StrToTime)),
                _ if text => {
                    let this = formatted(self, Kind::TimeToStr);
                    Some(self.ast.create(
                        cast,
                        [
                            ("this", this.into()),
                            ("to", to.into()),
                            ("safe", safe.clone()),
                        ],
                    ))
                }
                Some(DType::TEXT) => Some(formatted(self, Kind::TimeToStr)),
                _ => None,
            };
        }
        let transformed = match transformed {
            Some(node) => node,
            None => self.ast.create(
                cast,
                [("this", value.into()), ("to", to.into()), ("safe", safe)],
            ),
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
                let null = self.ast.create(Kind::Null, []);
                self.ast.is_(subject, &Convert::Node(null))
            } else {
                if self.ast.is(search, Kind::Binary) {
                    search = self.ast.paren(search, true);
                }
                let equal = self
                    .ast
                    .binop(subject, Kind::EQ, &Convert::Node(search), false);
                let null = self.ast.create(Kind::Null, []);
                let left = self.ast.is_(subject, &Convert::Node(null));
                let null = self.ast.create(Kind::Null, []);
                let right = self.ast.is_(search, &Convert::Node(null));
                let both = self.ast.and_(&[left, right], false, true)?;
                self.ast.or_(&[equal, both], false, true)?
            };
            ifs.push(self.ast.create(
                Kind::If,
                [("this", condition.into()), ("true", result.into())],
            ));
        }
        let default = (rest.len() % 2 == 1).then(|| rest[rest.len() - 1]);
        self.generated(
            Kind::Case,
            [("ifs", ifs.into()), ("default", default.into())],
        )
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
        if let Some(unit) = self.ast.unit(id)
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

    /// `self.chr_sql(expression, name)`.
    pub(crate) fn chr_sql_named(&mut self, id: NodeId, name: &str) -> Sql {
        self.reach("chr_sql");
        let args = self.nodes(id, "expressions");
        if args.len() > 1 && !self.flags.supports_multi_arg_chr {
            let mut chain: Option<NodeId> = None;
            for arg in args {
                let arg = self.ast.copy(arg);
                let chr = self
                    .ast
                    .create(Kind::Chr, [("expressions", vec![arg].into())]);
                chain = Some(match chain {
                    Some(left) => self.ast.create(
                        Kind::DPipe,
                        [("this", left.into()), ("expression", chr.into())],
                    ),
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

/// `re.sub(rf"{re.escape(marker)}(\d+)", template, text)`, the template holding one `\1`.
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
