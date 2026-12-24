//! `generator.py` methods for nodes that mostly BigQuery reads: byte strings, the ML functions and
//! a few statements.

use super::{Generator, Sql, SqlFn};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name};
use crate::generators::postgres::latin1_hex;

pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::AIForecast => Generator::aiforecast_sql,
        Kind::ByteString => Generator::bytestring_sql,
        Kind::DayOfWeek => Generator::dayofweek_sql,
        Kind::Export => Generator::export_sql,
        Kind::FeaturesAtTime => Generator::featuresattime_sql,
        Kind::ForIn => Generator::forin_sql,
        Kind::GapFill => Generator::gapfill_sql,
        Kind::GenerateBool => |g, id| g.ml_sql(id, "GENERATE_BOOL"),
        Kind::GenerateDouble => |g, id| g.ml_sql(id, "GENERATE_DOUBLE"),
        Kind::GenerateEmbedding => Generator::generateembedding_sql,
        Kind::GenerateInt => |g, id| g.ml_sql(id, "GENERATE_INT"),
        Kind::GenerateTable => |g, id| g.ml_sql(id, "GENERATE_TABLE"),
        Kind::GenerateText => |g, id| g.ml_sql(id, "GENERATE_TEXT"),
        Kind::MLForecast => |g, id| g.ml_sql(id, "FORECAST"),
        Kind::MLTranslate => |g, id| g.ml_sql(id, "TRANSLATE"),
        Kind::Predict => |g, id| g.ml_sql(id, "PREDICT"),
        Kind::TimeSlice => Generator::timeslice_sql,
        Kind::UnixSeconds => Generator::unixseconds_sql,
        Kind::VectorSearch => Generator::vectorsearch_sql,
        Kind::WeekStart => Generator::weekstart_sql,
        _ => return None,
    })
}

impl Generator {
    // py: generator.py::Generator.bytestring_sql
    pub fn bytestring_sql(&mut self, id: NodeId) -> Sql {
        self.reach("bytestring_sql");
        let this = self.sql_key(id, "this")?;
        let is_bytes = self.flag(id, "is_bytes");
        let function = self.flags.byte_string_function;
        if is_bytes && !function.is_empty() {
            // Hex digits can be quoted directly without escaping.
            let hex = format!("'{}'", latin1_hex(&this)?);
            return self.func(function, &[hex.into()]);
        }
        let config = self.dialect.tokenizer_config()?;
        if let Some(start) = self.dialect.byte_start.filter(|start| !start.is_empty()) {
            let end = self.dialect.byte_end.unwrap_or("");
            let escaped = self.escape_byte_str(&this, is_bytes)?;
            let delimited = format!("{start}{escaped}{end}");
            let is_bytes_type = self.dialect.byte_string_is_bytes_type;
            let to = match (is_bytes, is_bytes_type) {
                (true, false) => DType::BINARY,
                (false, true) => DType::VARCHAR,
                _ => return Ok(delimited),
            };
            // `exp.cast` parses a string in the dialect
            let (other, root) = self
                .dialect
                .parse_one(&delimited, crate::parser::ParserOptions::default())?;
            let parsed = self.ast.copy_from(&other, root);
            let cast = self.cast_node(parsed, to, true)?;
            return self.sql(cast);
        }
        if config.string_escapes.iter().any(|escape| escape == "\\") {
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

    /// `escape_str` as `bytestring_sql` calls it.
    // py: generator.py::Generator.escape_str
    fn escape_byte_str(&self, text: &str, is_bytes: bool) -> Sql {
        let config = self.dialect.tokenizer_config()?;
        let mut text = text.to_owned();
        if self.dialect.byte_strings_support_escaped_sequences {
            let backslash = !config.numeric_escapes.is_empty() || config.drop_unknown_escapes;
            text = self.escape_sequences(&text, backslash);
            if is_bytes && config.numeric_escapes.contains_key("x") {
                // Escape high bytes so they aren't re-encoded as UTF-8 characters.
                text = text
                    .chars()
                    .map(|c| match u32::from(c) {
                        code @ 0x80..=0xFF => format!("\\x{code:02x}"),
                        _ => c.to_string(),
                    })
                    .collect();
            }
        }
        let text = self.replace_line_breaks(&text);
        Ok(match self.dialect.byte_end.filter(|end| !end.is_empty()) {
            Some(end) => {
                let escape = config.string_escapes.first().map_or("", String::as_str);
                text.replace(end, &format!("{escape}{end}"))
            }
            None => text.replace(self.dialect.quote_end, self.escaped_quote_end()),
        })
    }

    // py: generator.py::Generator.dayofweek_sql
    pub fn dayofweek_sql(&mut self, id: NodeId) -> Sql {
        self.reach("dayofweek_sql");
        let target = self.flags.dayofweek_zero_based;
        if self.flag(id, "zero_based") == target {
            return self.native_dayofweek_sql(id);
        }
        let operator = if target { Kind::Add } else { Kind::Sub };
        let one = self.ast.number("1");
        let adjusted = self.ast.binop(id, operator, &Convert::Node(one), false);
        if let Some(day) = self.ast.child(adjusted, "this") {
            self.ast.set(day, "zero_based", target);
            // The outer DayOfWeek already emits the function's comments.
            self.ast.pop_comments(day);
        }
        let paren = self.ast.paren(adjusted, false);
        self.sql(paren)
    }

    // py: generator.py::Generator._native_dayofweek_sql
    pub(super) fn native_dayofweek_sql_base(&mut self, id: NodeId) -> Sql {
        self.reach("_native_dayofweek_sql");
        let name = match self.flags.dayofweek_name {
            "" => self.function_name(id),
            name => name.to_owned(),
        };
        let this = self.ast.get(id, "this").clone();
        self.func(&name, &[this])
    }

    // py: generator.py::Generator.weekstart_sql
    pub fn weekstart_sql(&mut self, id: NodeId) -> Sql {
        self.reach("weekstart_sql");
        let name = crate::dialects::helpers::weekstart_name(self, id)?;
        // DateTrunc stores string literal units, whereas TimeUnit expressions store keywords
        let parent = self.ast[id].parent;
        if parent.is_some_and(|parent| self.ast.is(parent, Kind::DateTrunc)) {
            let literal = self.ast.string(name);
            return self.sql(literal);
        }
        Ok(name.to_owned())
    }

    /// `sql(expression, key)`, with `TABLE ` before a table.
    fn table_argument(&mut self, id: NodeId, key: &str) -> Sql {
        let sql = self.sql_key(id, key)?;
        let child = self.ast.child(id, key);
        Ok(
            match child.is_some_and(|child| self.ast.is(child, Kind::Table)) {
                true => format!("TABLE {sql}"),
                false => sql,
            },
        )
    }

    /// `self.func(name, first, ...expression.args[key])`.
    fn func_of(&mut self, id: NodeId, name: &str, first: Vec<Value>, keys: &[&str]) -> Sql {
        let mut args = first;
        args.extend(keys.iter().map(|key| self.ast.get(id, key).clone()));
        self.func(name, &args)
    }

    // py: generator.py::Generator._ml_sql
    fn ml_sql(&mut self, id: NodeId, name: &str) -> Sql {
        let model = format!("MODEL {}", self.sql_key(id, "this")?);
        let expression = match self.ast.child(id, "expression") {
            Some(_) => Value::from(self.table_argument(id, "expression")?),
            None => Value::None,
        };
        let parameters = self.sql_key(id, "params_struct")?;
        let parameters = match parameters.is_empty() {
            true => Value::None,
            false => parameters.into(),
        };
        self.func(name, &[model.into(), expression, parameters])
    }

    // py: generator.py::Generator.generateembedding_sql
    pub fn generateembedding_sql(&mut self, id: NodeId) -> Sql {
        let name = match self.flag(id, "is_text") {
            true => "GENERATE_TEXT_EMBEDDING",
            false => "GENERATE_EMBEDDING",
        };
        self.ml_sql(id, name)
    }

    // py: generator.py::Generator.gapfill_sql
    pub fn gapfill_sql(&mut self, id: NodeId) -> Sql {
        let this = self.table_argument(id, "this")?;
        let rest = self.ast[id].args.iter();
        let mut args = vec![Value::from(this)];
        args.extend(
            rest.filter(|(key, _)| *key != "this")
                .map(|(_, value)| value.clone()),
        );
        self.func("GAP_FILL", &args)
    }

    // py: generator.py::Generator.vectorsearch_sql
    pub fn vectorsearch_sql(&mut self, id: NodeId) -> Sql {
        let this = self.table_argument(id, "this")?;
        let query_table = self.table_argument(id, "query_table")?;
        let column = self.ast.get(id, "column_to_search").clone();
        let sql = self.func_of(
            id,
            "VECTOR_SEARCH",
            vec![this.into(), column, query_table.into()],
            &[
                "query_column_to_search",
                "lexical_search_columns",
                "lexical_search_query_value",
                "top_k",
                "distance_type",
                "max_distance",
                "options",
            ],
        )?;
        let alias = self.sql_key(id, "alias")?;
        Ok(match alias.is_empty() {
            true => sql,
            false => format!("{sql} AS {alias}"),
        })
    }

    // py: generator.py::Generator.featuresattime_sql
    pub fn featuresattime_sql(&mut self, id: NodeId) -> Sql {
        let this = self.table_argument(id, "this")?;
        let keys = ["time", "num_rows", "ignore_feature_nulls"];
        self.func_of(id, "FEATURES_AT_TIME", vec![this.into()], &keys)
    }

    // py: generator.py::Generator.aiforecast_sql
    pub fn aiforecast_sql(&mut self, id: NodeId) -> Sql {
        let this = self.table_argument(id, "this")?;
        let keys = [
            "data_col",
            "timestamp_col",
            "model",
            "id_cols",
            "horizon",
            "forecast_end_timestamp",
            "confidence_level",
            "output_historical_time_series",
            "context_window",
        ];
        self.func_of(id, "FORECAST", vec![this.into()], &keys)
    }

    // py: generator.py::Generator.forin_sql
    pub fn forin_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let expression = self.sql_key(id, "expression")?;
        Ok(format!("FOR {this} DO {expression}"))
    }

    // py: generator.py::Generator.export_sql
    pub fn export_sql(&mut self, id: NodeId) -> Sql {
        let this = self.sql_key(id, "this")?;
        let mut connection = self.sql_key(id, "connection")?;
        if !connection.is_empty() {
            connection = format!("WITH CONNECTION {connection} ");
        }
        let options = self.sql_key(id, "options")?;
        Ok(format!("EXPORT DATA {connection}{options} AS {this}"))
    }

    // py: generator.py::Generator.timeslice_sql
    pub fn timeslice_sql(&mut self, id: NodeId) -> Sql {
        self.reach("timeslice_sql");
        // Only the SQLGlot dialect serializes the internal origin for round-tripping.
        let origin = match self.dialect.data.name.is_empty() {
            true => self.ast.get(id, "origin").clone(),
            false => Value::None,
        };
        let mut kind = self.ast.get(id, "kind").clone();
        if !matches!(origin, Value::None) && matches!(kind, Value::None) {
            kind = self.ast.string("START").into();
        }
        let [this, expression, unit] =
            ["this", "expression", "unit"].map(|key| self.ast.get(id, key).clone());
        self.func("TIME_SLICE", &[this, expression, unit, kind, origin])
    }

    // py: generator.py::Generator.unixseconds_sql
    pub fn unixseconds_sql(&mut self, id: NodeId) -> Sql {
        if self.flags.supports_unix_seconds {
            return self.function_fallback_sql(id);
        }
        let start = self.ast.string("1970-01-01 00:00:00+00");
        let start = self.cast_node(start, DType::TIMESTAMPTZ, false)?;
        let this = self.ast.get(id, "this").clone();
        let unit = self.ast.var(Name::Str("SECONDS"))?;
        let diff = self.ast.create(
            Kind::TimestampDiff,
            [
                ("this", this),
                ("expression", start.into()),
                ("unit", unit.into()),
            ],
        );
        self.sql(diff)
    }

    /// `function_fallback_sql`, unless Spark's `EXISTS(array, lambda)` can be written otherwise.
    // py: generator.py::Generator.exists_sql
    pub(super) fn exists_lambda_sql(&mut self, id: NodeId) -> Result<String, SqlglotError> {
        if self.flags.can_implement_array_any {
            let [this, expression] =
                ["this", "expression"].map(|key| self.ast.get(id, key).clone());
            let filtered = self.ast.create(
                Kind::ArrayFilter,
                [("this", this), ("expression", expression)],
            );
            let size = self
                .ast
                .create(Kind::ArraySize, [("this", filtered.into())]);
            let zero = self.ast.number("0");
            let not_empty = self.ast.binop(size, Kind::NEQ, &Convert::Node(zero), false);
            let paren = self.ast.paren(not_empty, true);
            return self.sql(paren);
        }
        self.unsupported("EXISTS with a lambda predicate is unsupported")?;
        self.function_fallback_sql(id)
    }
}
