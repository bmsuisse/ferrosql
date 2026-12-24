//! `generator.py` methods for nodes that mostly BigQuery reads: the ML and table functions and a
//! few statements.

use super::{Generator, Sql, SqlFn};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::expressions::Name;

pub(super) fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::AIForecast => Generator::aiforecast_sql,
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
        _ => return None,
    })
}

impl Generator {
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
}
