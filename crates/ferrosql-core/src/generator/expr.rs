//! The expression methods of `sqlglot/generator.py`: names, literals, operators, predicates,
//! casts, windows and functions.

use super::{Expressions, Generator, Sql, csv, is_space};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::not_ported;

hooks! { expr;
    column_parts => column_parts_base(id: NodeId) -> Sql;
    case_sql => case_sql_base(id: NodeId) -> Sql;
    cast_sql => cast_sql_base(id: NodeId, safe_prefix: Option<&str>) -> Sql;
    function_name => function_name_base(id: NodeId) -> String;
}

/// `name x`, or nothing for an empty `x`.
fn prefixed(prefix: &str, sql: String) -> String {
    match sql.is_empty() {
        true => sql,
        false => format!("{prefix}{sql}"),
    }
}

impl Generator {
    // py: generator.py::Generator.column_parts
    fn column_parts_base(&mut self, id: NodeId) -> Sql {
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
        Ok(format!("{}{join_mark}", self.column_parts(id)?))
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
        for (char, escaped) in self.dialect.identifier_escaped_sequences {
            text = text.replace(char, escaped);
        }
        text = text.replace(end, &self.escaped_identifier_end);
        if quoted
            || self.dialect.can_quote(&self.ast, id, self.options.identify)
            || self.flags.reserved_keywords.contains(&lower.as_str())
            || (!self.dialect.identifiers_can_start_with_digit
                && text.chars().next().is_some_and(char::is_numeric))
        {
            text = format!("{start}{}{end}", self.replace_line_breaks(&text));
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
        Ok(format!("{start}{}{end}", self.escape_str(text, true)))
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

    fn escape_sequences(&self, text: &str, escape_backslash: bool) -> String {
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
        // py: helper.py::apply_index_offset
        let items = self.ast.get(id, "expressions").items().to_vec();
        let offset = self.ast.get(id, "offset").as_int().unwrap_or(0);
        let delta = self.dialect.index_offset - offset;
        if !self.flag(id, "json_access") && delta != 0 && items.len() == 1 {
            return Err(not_ported("helper.py::apply_index_offset"));
        }
        let mut sqls = Vec::with_capacity(items.len());
        for item in &items {
            sqls.push(self.sql_value(item)?);
        }
        Ok(format!(
            "{}[{}]",
            self.sql_key(id, "this")?,
            sqls.join(", ")
        ))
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
            self.reach("in_unnest_op");
            format!("(SELECT {})", self.sql_key(id, "unnest")?)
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
        let like = if self.ast.is(id, Kind::Like) {
            "LIKE"
        } else {
            "ILIKE"
        };
        if !self.flags.supports_like_quantifiers && self.is_quantified(id) {
            return Err(not_ported("generator.py::Generator._like_sql quantifiers"));
        }
        match self.flag(id, "negate") {
            true => self.binary(id, &format!("NOT {like}")),
            false => self.binary(id, like),
        }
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
            return Err(not_ported("generator.py::Generator._like_sql quantifiers"));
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
            return match self.flag(boolean, "this") != negate {
                true => self.sql_key(id, "this"),
                false => Err(not_ported("expressions/core.py::not_")),
            };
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
            stack.push(Step::Sql(format!(" {commented} ")));
            stack.push(Step::Node(self.ast.child(node, "this")));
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
        Ok(format!("{}{alias}", self.sql_key(id, "this")?))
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
        if !self.flags.multi_arg_distinct && self.ast.expressions(id).len() > 1 {
            return Err(not_ported(
                "generator.py::Generator.distinct_sql with several arguments",
            ));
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
            None => self.ast[id]
                .kind
                .info()
                .sql_names
                .first()
                .map_or_else(String::new, |name| (*name).to_owned()),
        }
    }

    // py: generator.py::Generator.function_fallback_sql
    pub fn function_fallback_sql(&mut self, id: NodeId) -> Sql {
        let mut args = Vec::new();
        for &(key, _) in self.ast[id].kind.info().arg_types {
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

    // py: generator.py::Generator.concat_sql
    pub fn concat_sql(&mut self, id: NodeId) -> Sql {
        self.reach("concat_sql");
        if self.dialect.concat_coalesce && !self.flag(id, "coalesce") {
            return Err(not_ported("dialects/dialect.py::concat_to_dpipe_sql"));
        }
        // py: generator.py::Generator.convert_concat_args
        let safe = self.dialect.strict_string_concat && self.flag(id, "safe");
        let wrap = !self.dialect.concat_coalesce && self.flag(id, "coalesce");
        if safe || wrap {
            return Err(not_ported("generator.py::Generator.convert_concat_args"));
        }
        let args = self.ast.expressions(id).to_vec();
        if !self.flags.supports_single_arg_concat && args.len() == 1 {
            return self.sql_value(&args[0]);
        }
        self.func("CONCAT", &args)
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
        let part = self.extract_date_part(id)?;
        let this = match self.flags.extract_allows_quotes {
            true => self.sql(part)?,
            false if self.ast.is(part, Kind::WeekStart) => {
                return Err(not_ported("generator.py::Generator.weekstart_name"));
            }
            false => {
                let name = self.ast.name(part);
                match !name.ends_with('\n') && crate::dialects::is_safe_identifier(name) {
                    true => name.to_owned(),
                    false => self.sql(part)?,
                }
            }
        };
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("EXTRACT({this} FROM {expression})"))
    }

    // py: generator.py::Generator.extract_date_part
    pub(crate) fn extract_date_part(&mut self, extract: NodeId) -> Result<NodeId, SqlglotError> {
        let Some(part) = self.ast.child(extract, "this") else {
            return Err(SqlglotError::Value("EXTRACT without a part".to_owned()));
        };
        let name = self.ast.name(part).to_uppercase();
        let lookup = |mapping: &[(&str, &'static str)]| {
            mapping.iter().find(|(from, _)| *from == name).map(|e| e.1)
        };
        let mut mapping = self.dialect.extract_date_part_mapping;
        if self.flags.normalize_extract_date_parts && lookup(mapping).is_none() {
            mapping = self.dialect.date_part_mapping;
        }
        // py: dialects/dialect.py::map_date_part
        if self.ast.is(part, Kind::Column) && self.ast.parts(part)?.len() != 1 {
            return Ok(part);
        }
        Ok(match lookup(mapping).filter(|mapped| !mapped.is_empty()) {
            Some(mapped) if self.ast.is_string(part) => self.ast.string(mapped),
            Some(mapped) => self.ast.var(Name::Str(mapped))?,
            None => part,
        })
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
            return Err(not_ported("generator.py::Generator.variance_sql"));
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
        let named = self.ast[id].arg_key == Some("windows");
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
        Err(not_ported(
            "generator.py::Generator.exists_sql with a lambda",
        ))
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
        let (left, right) = (self.ast.child(id, "this"), self.ast.child(id, "expression"));
        self.nullif_zero_divisor(id);
        let typed = self.flag(id, "typed");
        if let (Some(left), Some(right)) = (left, right) {
            if self.dialect.typed_division && !typed {
                const REAL: [DType; 7] = [
                    DType::BIGDECIMAL,
                    DType::BIGNUM,
                    DType::DECFLOAT,
                    DType::DECIMAL,
                    DType::DOUBLE,
                    DType::FLOAT,
                    DType::MONEY,
                ];
                if !self.ast.is_type(left, &REAL) && !self.ast.is_type(right, &REAL) {
                    return Err(not_ported("generator.py::Generator.div_sql typed division"));
                }
            } else if !self.dialect.typed_division && typed {
                return Err(not_ported("generator.py::Generator.div_sql typed operands"));
            }
        }
        self.binary(id, "/")
    }

    // py: generator.py::Generator.dpipe_sql
    pub fn dpipe_sql(&mut self, id: NodeId) -> Sql {
        self.reach("dpipe_sql");
        if self.dialect.strict_string_concat && self.flag(id, "safe") {
            return Err(not_ported("generator.py::Generator.dpipe_sql as CONCAT"));
        }
        self.binary(id, "||")
    }

    // py: generator.py::Generator.intdiv_sql
    pub fn intdiv_sql(&mut self, _: NodeId) -> Sql {
        match self.flags.int_div_operator {
            Some(_) => Err(not_ported("generator.py::Generator.intdiv_sql operator")),
            None => Err(not_ported("generator.py::Generator._truncated_div_sql")),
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

/// `str(int(text, radix))`, for values that fit in 128 bits.
fn radix(text: &str, radix: u32) -> Sql {
    match u128::from_str_radix(text, radix) {
        Ok(value) => Ok(value.to_string()),
        Err(_) => Err(not_ported("generator.py int() beyond 128 bits")),
    }
}
