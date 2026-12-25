//! Base methods of `generator.py` that the Postgres, Redshift, T-SQL and Fabric cases reach.

use super::{Expressions, Generator, Sql};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::errors::SqlglotError;
use crate::generators::postgres::latin1_hex;
use crate::generators::tsql::base_sql;
use crate::optimizer::annotate_types::inferred_type;

impl Generator {
    fn optional(&mut self, id: NodeId, key: &str, prefix: &str) -> Sql {
        let sql = self.sql_key(id, key)?;
        Ok(match sql.is_empty() {
            true => sql,
            false => format!("{prefix}{sql}"),
        })
    }

    // py: generator.py::Generator.changes_sql
    pub fn changes_sql(&mut self, id: NodeId) -> Sql {
        let information = self.sql_key(id, "information")?;
        let mut sql = format!("CHANGES (INFORMATION => {information})");
        for key in ["at_before", "end"] {
            let clause = self.sql_key(id, key)?;
            if !clause.is_empty() {
                sql = format!("{sql}{}{clause}", self.seg("", " "));
            }
        }
        Ok(sql)
    }

    // py: generator.py::Generator.includeproperty_sql
    pub fn includeproperty_sql(&mut self, id: NodeId) -> Sql {
        let include = format!("INCLUDE {}", self.sql_key(id, "this")?);
        let column_def = self.optional(id, "column_def", " ")?;
        let alias = self.optional(id, "alias", " AS ")?;
        Ok(format!("{include}{column_def}{alias}"))
    }

    // py: generator.py::Generator.dynamicidentifier_sql
    pub fn dynamicidentifier_sql(&mut self, id: NodeId) -> Sql {
        if let Some(this) = self.ast.child(id, "this")
            && self.ast.is_string(this)
        {
            let text = self.ast.name(this).to_owned();
            let parsed = helpers::maybe_parse(&mut self.ast, &text)?;
            let resolved = self.sql(parsed)?;
            if self.ast[id].args.contains_key("expressions") {
                self.unsupported(
                    "Transpiling dynamically-invoked IDENTIFIER() functions is unsupported",
                )?;
            }
            return Ok(resolved);
        }
        self.unsupported("IDENTIFIER() with non-literal arguments is not supported")?;
        let this = helpers::arg(&self.ast, id, "this");
        self.func("IDENTIFIER", &[this])
    }

    // py: generator.py::Generator.getextract_sql
    pub fn getextract_sql(&mut self, id: NodeId) -> Sql {
        let this = helpers::required(&self.ast, id, "this")?;
        let expression = self.ast.child(id, "expression");
        let inferred = inferred_type(&mut self.ast, this, &self.dialect)?;
        let node = if matches!(inferred, DType::ARRAY | DType::MAP) {
            let expressions: Vec<_> = expression.into_iter().collect();
            let args = [("this", this.into()), ("expressions", expressions.into())];
            self.ast.create(Kind::Bracket, args)
        } else {
            let path = self.dialect.to_json_path(&mut self.ast, expression)?;
            let args = [("this", this.into()), ("expression", path.into())];
            self.ast.create(Kind::JSONExtract, args)
        };
        self.sql(node)
    }

    // py: generator.py::Generator.bytestring_sql
    pub fn bytestring_sql(&mut self, id: NodeId) -> Sql {
        self.reach("bytestring_sql");
        let mut this = self.sql_key(id, "this")?;
        let is_bytes = self.flag(id, "is_bytes");
        if is_bytes && !self.flags.byte_string_function.is_empty() {
            let hex = latin1_hex(&this)?;
            let name = self.flags.byte_string_function;
            return self.func(name, &[format!("'{hex}'").into()]);
        }
        let (start, end) = (self.dialect.byte_start, self.dialect.byte_end);
        let config = self.dialect.tokenizer_config()?;
        let backslash = !config.numeric_escapes.is_empty() || config.drop_unknown_escapes;
        let hex_escapes = config.numeric_escapes.contains_key("x");
        let escape = config.string_escapes.first().cloned().unwrap_or_default();
        let escapes_backslash = config.string_escapes.iter().any(|e| e == "\\");
        if let Some(start) = start.filter(|start| !start.is_empty()) {
            let end = end.unwrap_or("");
            if self.dialect.byte_strings_support_escaped_sequences {
                this = self.escape_sequences(&this, backslash);
                if is_bytes && hex_escapes {
                    this = this
                        .chars()
                        .map(|c| match c {
                            '\u{80}'..='\u{ff}' => format!("\\x{:02x}", u32::from(c)),
                            c => c.to_string(),
                        })
                        .collect();
                }
            }
            let this = self
                .replace_line_breaks(&this)
                .replace(end, &format!("{escape}{end}"));
            let delimited = format!("{start}{this}{end}");
            let to = match (is_bytes, self.dialect.byte_string_is_bytes_type) {
                (true, false) => crate::ast::DType::BINARY,
                (false, true) => crate::ast::DType::VARCHAR,
                _ => return Ok(delimited),
            };
            // `exp.cast` parses the text in the dialect, which reads it back as a byte string
            let (parsed, root) = self
                .dialect
                .parse_one(&delimited, crate::parser::ParserOptions::default())?;
            let node = self.ast.copy_from(&parsed, root);
            let cast = self.cast_node(node, to, true)?;
            return self.sql(cast);
        }
        if escapes_backslash {
            let literal = self.ast.string(&this);
            return self.sql(literal);
        }
        let message = format!(
            "Byte strings are not supported for {}",
            self.dialect.data.class_name
        );
        self.unsupported(&message)?;
        Ok(String::new())
    }

    // py: generator.py::Generator.into_sql
    pub fn into_sql(&mut self, id: NodeId) -> Sql {
        self.reach("into_sql");
        helpers::unsupported_args(self, id, &["expressions"])?;
        let kind = if self.flag(id, "temporary") {
            " TEMPORARY"
        } else if self.flag(id, "unlogged") {
            " UNLOGGED"
        } else {
            ""
        };
        let into = self.seg("INTO", " ");
        Ok(format!("{into}{kind} {}", self.sql_key(id, "this")?))
    }

    // py: generator.py::Generator.weekstart_sql
    pub fn weekstart_sql(&mut self, id: NodeId) -> Sql {
        self.reach("weekstart_sql");
        let unit = self
            .ast
            .child(id, "this")
            .ok_or_else(|| SqlglotError::Value("WeekStart without a day".to_owned()))?;
        let name = helpers::weekstart_name(self, unit)?;
        let parent = self.ast[id].parent;
        if parent.is_some_and(|parent| self.ast.is(parent, Kind::DateTrunc)) {
            let literal = self.ast.string(name);
            return self.sql(literal);
        }
        Ok(name.to_owned())
    }

    // py: generator.py::Generator.dayofweek_sql
    pub fn dayofweek_sql(&mut self, id: NodeId) -> Sql {
        self.reach("dayofweek_sql");
        let zero_based = self.flags.dayofweek_zero_based;
        if self.flag(id, "zero_based") == zero_based {
            return self.native_dayofweek_sql(id);
        }
        let kind = if zero_based { Kind::Add } else { Kind::Sub };
        let day = self.ast.copy(id);
        let one = self.ast.literal_number("1");
        let adjusted = self
            .ast
            .create(kind, [("this", day.into()), ("expression", one.into())]);
        self.ast.set(day, "zero_based", zero_based);
        // The outer DayOfWeek already emits the function's comments.
        self.ast.pop_comments(day);
        let paren = self.ast.paren(adjusted, false);
        self.sql(paren)
    }

    // py: generator.py::Generator._native_dayofweek_sql
    pub fn native_dayofweek_sql_base(&mut self, id: NodeId) -> Sql {
        self.reach("_native_dayofweek_sql");
        let name = match self.flags.dayofweek_name {
            "" => self.function_name(id),
            name => name.to_owned(),
        };
        let this = self.ast.get(id, "this").clone();
        self.func(&name, &[this])
    }

    /// The `exists_sql` of a predicate lambda, Spark's `EXISTS(array, lambda)`.
    // py: generator.py::Generator.exists_sql
    pub(crate) fn exists_lambda_sql(&mut self, id: NodeId) -> Sql {
        if !self.flags.can_implement_array_any {
            self.unsupported("EXISTS with a lambda predicate is unsupported")?;
            return self.function_fallback_sql(id);
        }
        let [this, expression] = ["this", "expression"].map(|key| self.ast.get(id, key).clone());
        let filtered = self.ast.create(
            Kind::ArrayFilter,
            [("this", this), ("expression", expression)],
        );
        let size = self
            .ast
            .create(Kind::ArraySize, [("this", filtered.into())]);
        let zero = self.ast.literal_number("0");
        let differs = self.ast.create(
            Kind::NEQ,
            [("this", size.into()), ("expression", zero.into())],
        );
        let paren = self.ast.paren(differs, false);
        self.sql(paren)
    }

    // py: generator.py::Generator.variance_sql
    pub(crate) fn variance_over(&mut self, id: NodeId, window: Option<NodeId>) -> Sql {
        let name = match self.flags.variance_name {
            "" => self.function_name(id),
            name => name.to_owned(),
        };
        let this = self.ast.get(id, "this").clone();
        if !self.flag(id, "single_value_returns_zero") {
            return self.func(&name, &[this]);
        }
        let mut node = id;
        while let Some(parent) = self.ast[node].parent
            && !self
                .ast
                .is_any(parent, &[Kind::Window, Kind::AggFunc, Kind::Select])
        {
            node = parent;
        }
        let windowed = self.ast[node]
            .parent
            .is_some_and(|parent| self.ast.is(parent, Kind::Window));
        if window.is_none() && windowed && self.ast[node].arg_key.as_deref() == Some("this") {
            self.unsupported(
                "VARIANCE returning 0 for a single value is not supported in a window",
            )?;
            return self.func(&name, &[this]);
        }
        self.ast.set(id, "single_value_returns_zero", Value::None);
        let (count, variance) = match window {
            Some(window) => {
                let count = self.ast.copy(window);
                let function = self.ast.child(count, "this");
                let argument = match function {
                    Some(function) => self.ast.get(function, "this").clone(),
                    None => Value::None,
                };
                let counted = self.ast.create(Kind::Count, [("this", argument)]);
                self.ast.set(count, "this", counted);
                (count, window)
            }
            None => {
                let argument = match this.as_node() {
                    Some(this) => self.ast.copy(this).into(),
                    None => this,
                };
                (self.ast.create(Kind::Count, [("this", argument)]), id)
            }
        };
        let case = self.ast.case(Some(count), false);
        for (when, then) in [("0", None), ("1", Some("0"))] {
            let when = self.ast.literal_number(when);
            let then = match then {
                Some(number) => self.ast.literal_number(number),
                None => self.ast.create(Kind::Null, []),
            };
            self.ast.when(case, when, then, false);
        }
        self.ast.else_(case, variance, false);
        self.sql(case)
    }

    // py: generator.py::Generator.oncondition_sql
    pub fn oncondition_sql(&mut self, id: NodeId) -> Sql {
        self.reach("oncondition_sql");
        // Static options like "NULL ON ERROR" are strings, "DEFAULT <expr> ON ERROR" is a node
        let mut options = [String::new(), String::new()];
        for (slot, (key, name)) in options
            .iter_mut()
            .zip([("empty", "EMPTY"), ("error", "ERROR")])
        {
            *slot = match self.ast.child(id, key) {
                Some(node) => format!("DEFAULT {} ON {name}", base_sql(self, node)?),
                None => self.sql_key(id, key)?,
            };
        }
        let [mut empty, mut error] = options;
        if !error.is_empty() && !empty.is_empty() {
            error = match self.dialect.on_condition_empty_before_error {
                true => format!("{empty} {error}"),
                false => format!("{error} {empty}"),
            };
            empty.clear();
        }
        let null = self.sql_key(id, "null")?;
        Ok(format!("{empty}{error}{null}"))
    }

    // py: generator.py::Generator.xmlelement_sql
    pub fn xmlelement_sql(&mut self, id: NodeId) -> Sql {
        self.reach("xmlelement_sql");
        let prefix = if self.flag(id, "evalname") {
            "EVALNAME"
        } else {
            "NAME"
        };
        let name = format!("{prefix} {}", self.sql_key(id, "this")?);
        let mut args = vec![Value::from(name)];
        args.extend(self.ast.expressions(id).iter().cloned());
        self.func("XMLELEMENT", &args)
    }

    // py: generator.py::Generator.xmltable_sql
    pub fn xmltable_sql(&mut self, id: NodeId) -> Sql {
        self.reach("xmltable_sql");
        let this = self.sql_key(id, "this")?;
        let mut namespaces = self.expressions(id, Expressions::key("namespaces"))?;
        if !namespaces.is_empty() {
            namespaces = format!("XMLNAMESPACES({namespaces}), ");
        }
        let mut clauses = [String::new(), String::new()];
        for (slot, (key, keyword)) in clauses
            .iter_mut()
            .zip([("passing", "PASSING"), ("columns", "COLUMNS")])
        {
            let items = self.expressions(id, Expressions::key(key))?;
            if !items.is_empty() {
                *slot = format!("{}{keyword}{}", self.sep(" "), self.seg(&items, " "));
            }
        }
        let [passing, columns] = clauses;
        let by_ref = match self.flag(id, "by_ref") {
            true => format!("{}RETURNING SEQUENCE BY REF", self.sep(" ")),
            false => String::new(),
        };
        let body = format!("{namespaces}{this}{passing}{by_ref}{columns}");
        Ok(format!(
            "XMLTABLE({}{}{}",
            self.sep(""),
            self.indent(&body, 0, None, false, false),
            self.seg(")", "")
        ))
    }

    // py: generator.py::Generator.xmlnamespace_sql
    pub fn xmlnamespace_sql(&mut self, id: NodeId) -> Sql {
        self.reach("xmlnamespace_sql");
        let this = self.sql_key(id, "this")?;
        let aliased = self
            .ast
            .child(id, "this")
            .is_some_and(|node| self.ast.is(node, Kind::Alias));
        Ok(match aliased {
            true => this,
            false => format!("DEFAULT {this}"),
        })
    }

    // py: generator.py::Generator.recursivewithsearch_sql
    pub fn recursivewithsearch_sql(&mut self, id: NodeId) -> Sql {
        self.reach("recursivewithsearch_sql");
        let kind = self.sql_key(id, "kind")?;
        let this = self.sql_key(id, "this")?;
        let set = self.sql_key(id, "expression")?;
        let to = self.optional(id, "to", " TO ")?;
        let default = self.optional(id, "default", " DEFAULT ")?;
        let using = self.optional(id, "using", " USING ")?;
        let kind = match kind == "CYCLE" {
            true => kind,
            false => format!("SEARCH {kind} FIRST BY"),
        };
        Ok(format!("{kind} {this} SET {set}{to}{default}{using}"))
    }
}
