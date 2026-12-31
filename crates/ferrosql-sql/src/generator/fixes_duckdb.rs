//! Databricks/Spark to DuckDB rewrites and unsupported warnings (docs/fixes.md).

use std::collections::HashMap;

use crate::ast::{DType, FROM_SPARK, Kind, NodeId, Value, nodes};
use crate::dialects::Dialect;
use crate::dialects::helpers::{TEMPORAL_TYPES, int_value};
use crate::errors::SqlglotError;
use crate::time::format_time;

use super::{Generator, Sql};

/// Databricks/Spark anonymous functions that have DuckDB rewrites (issue #43, #44).
pub(crate) const SPARK_DUCKDB_REWRITE_FUNCS: &[&str] = &[
    "GET",
    "TRY_TO_DATE",
    "TRY_TO_TIMESTAMP",
    "ARRAYS_OVERLAP",
    "ARRAY_REPEAT",
    "FORALL",
    "ISNULL",
    "ZEROIFNULL",
    "REGEXP",
    "TIMESTAMP_MILLIS",
    "TIMESTAMP_SECONDS",
    "TRY_PARSE_JSON",
    "MAP_FILTER",
    "TRANSFORM_KEYS",
    "TRANSFORM_VALUES",
    "PMOD",
    "POSITIVE",
    "FIELD",
];

/// Databricks-only anonymous functions with no DuckDB equivalent (issue #44).
pub(crate) const SPARK_DUCKDB_UNSUPPORTED_FUNCS: &[&str] = &[
    "XXHASH64",
    "VARIANT_GET",
    "TRY_VARIANT_GET",
    "IS_VARIANT_NULL",
    "SCHEMA_OF_VARIANT",
    "VARIANT_EXPLODE",
    "VARIANT_EXPLODE_OUTER",
    "TO_VARIANT_OBJECT",
    "FORMAT_NUMBER",
    "BROUND",
    "MONOTONICALLY_INCREASING_ID",
    "TRY_TO_NUMBER",
    "SCHEMA_OF_JSON",
];

pub(crate) fn is_known_spark_fn(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    SPARK_DUCKDB_REWRITE_FUNCS.contains(&upper.as_str())
        || SPARK_DUCKDB_UNSUPPORTED_FUNCS.contains(&upper.as_str())
}

impl Generator {
    /// Additional DuckDB fixes for Databricks/Spark input (issues #43–#46).
    #[inline(never)]
    pub(super) fn duckdb_extra_sql(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let from_spark = self.ast[id].meta.get(FROM_SPARK).truthy();
        match self.ast[id].kind {
            Kind::MapContainsKey if from_spark => self.spark_map_contains_key(id),
            Kind::StrToUnix => self.duckdb_str_to_unix(id),
            Kind::SafeAdd => self.duckdb_unsupported_fn("TRY_ADD"),
            Kind::SafeMultiply => self.duckdb_unsupported_fn("TRY_MULTIPLY"),
            Kind::SafeSubtract => self.duckdb_unsupported_fn("TRY_SUBTRACT"),
            Kind::RegexpSplit => self.duckdb_regexp_split(id),
            Kind::ArraySize => self.duckdb_array_size_map(id),
            Kind::FromJson => self.duckdb_from_json(id, from_spark),
            Kind::AtTimeZone if from_spark => self.spark_from_utc_timestamp(id),
            Kind::FromTimeZone if from_spark => self.spark_to_utc_timestamp(id),
            Kind::TimeToStr if from_spark => {
                self.spark_date_format_u(id);
                Ok(None)
            }
            Kind::ArrayPosition if from_spark && !self.flag(id, "zero_based") => {
                self.spark_array_position(id)
            }
            Kind::ArrayUnion if from_spark => self.spark_array_union(id),
            Kind::ZipWith if from_spark => self.spark_zip_with(id),
            Kind::Nanvl if from_spark => self.spark_nanvl(id),
            Kind::RegexpSubstr if from_spark => self.spark_regexp_substr(id),
            Kind::Negative if from_spark => {
                let Some(this) = self.ast.child(id, "this") else {
                    return Ok(None);
                };
                Ok(Some(format!("(-({}))", self.sql(this)?)))
            }
            Kind::Elt if from_spark => self.spark_elt(id),
            Kind::SubstringIndex if from_spark => self.spark_substring_index(id),
            Kind::StrToMap if from_spark => self.duckdb_unsupported_fn("STR_TO_MAP"),
            Kind::Anonymous if from_spark => self.spark_anonymous_to_duckdb(id),
            _ => Ok(None),
        }
    }

    fn duckdb_unsupported_fn(&mut self, name: &str) -> Result<Option<String>, SqlglotError> {
        self.unsupported(&format!("{name} is not supported in DuckDB"))?;
        Ok(None)
    }

    fn spark_map_contains_key(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(map), Some(key)) = (self.ast.child(id, "this"), self.ast.child(id, "key")) else {
            return Ok(None);
        };
        let (map, key) = (self.sql(map)?, self.sql(key)?);
        Ok(Some(format!("ARRAY_CONTAINS(MAP_KEYS({map}), {key})")))
    }

    fn duckdb_str_to_unix(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let Some(this) = self.ast.child(id, "this") else {
            return Ok(None);
        };
        let is_default_format = match self.ast.child(id, "format") {
            None => true,
            Some(fmt) => {
                self.ast.is_string(fmt)
                    && matches!(
                        self.ast.name(fmt),
                        "%Y-%mstrict-%dstrict %Hstrict:%Mstrict:%Sstrict" | "%Y-%m-%d %H:%M:%S"
                    )
            }
        };
        if !is_default_format {
            return Ok(None);
        }
        let inner = self.unparen_node(this);
        let is_temporal = self.ast.is_type(inner, TEMPORAL_TYPES)
            || matches!(
                self.ast[inner].kind,
                Kind::CurrentDate | Kind::CurrentTimestamp | Kind::CurrentTime
            )
            || (self.ast.is_any(inner, &[Kind::Cast, Kind::TryCast])
                && self
                    .ast
                    .child(inner, "to")
                    .is_some_and(|to| self.ast.is_type(to, TEMPORAL_TYPES)));
        if !is_temporal {
            return Ok(None);
        }
        Ok(Some(format!("EPOCH({})", self.sql(this)?)))
    }

    fn unparen_node(&self, mut id: NodeId) -> NodeId {
        while self.ast.is(id, Kind::Paren)
            && let Some(inner) = self.ast.child(id, "this")
        {
            id = inner;
        }
        id
    }

    fn duckdb_regexp_split(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let Some(limit) = self.ast.child(id, "limit") else {
            return Ok(None);
        };
        if int_value(&self.ast, limit).is_some_and(|n| n <= 0) {
            let (Some(this), Some(pat)) =
                (self.ast.child(id, "this"), self.ast.child(id, "expression"))
            else {
                return Ok(None);
            };
            let (this, pat) = (self.sql(this)?, self.sql(pat)?);
            return Ok(Some(format!("STR_SPLIT_REGEX({this}, {pat})")));
        }
        self.duckdb_unsupported_fn("SPLIT with a limit")
    }

    fn duckdb_array_size_map(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let Some(this) = self.ast.child(id, "this") else {
            return Ok(None);
        };
        if !self.is_known_map(this)? {
            return Ok(None);
        }
        Ok(Some(format!("CARDINALITY({})", self.sql(this)?)))
    }

    fn duckdb_from_json(
        &mut self,
        id: NodeId,
        from_spark: bool,
    ) -> Result<Option<String>, SqlglotError> {
        let schema_arg = self.ast.child(id, "expression");
        let looks_like_ddl = schema_arg.is_some_and(|node| {
            self.ast.is_string(node)
                && !self
                    .ast
                    .name(node)
                    .trim_start()
                    .starts_with(['{', '[', '"'])
        });
        if !from_spark && !looks_like_ddl {
            return Ok(None);
        }
        self.duckdb_unsupported_fn("FROM_JSON with a Spark DDL schema")
    }

    fn naive_timestamp_sql(&mut self, this: NodeId) -> Sql {
        let inner = self.unparen_node(this);
        if self.ast.is_any(inner, &[Kind::Cast, Kind::TryCast])
            && let Some(to) = self.ast.child(inner, "to")
        {
            let ts_types = [
                DType::TIMESTAMPTZ,
                DType::TIMESTAMPLTZ,
                DType::TIMESTAMP,
                DType::TIMESTAMPNTZ,
            ];
            if self.ast.is_type(to, &ts_types)
                && let Some(val) = self.ast.child(inner, "this")
            {
                if self.ast.is_string(val) {
                    return Ok(format!("CAST({} AS TIMESTAMP)", self.sql(val)?));
                }
                if self
                    .ast
                    .is_type(to, &[DType::TIMESTAMP, DType::TIMESTAMPNTZ])
                {
                    return self.sql(this);
                }
            }
        }
        Ok(format!("CAST({} AS TIMESTAMP)", self.sql(this)?))
    }

    fn spark_from_utc_timestamp(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(this), Some(zone)) = (self.ast.child(id, "this"), self.ast.child(id, "zone"))
        else {
            return Ok(None);
        };
        let naive = self.naive_timestamp_sql(this)?;
        let zone = self.sql(zone)?;
        Ok(Some(format!(
            "({naive} AT TIME ZONE 'UTC') AT TIME ZONE {zone}"
        )))
    }

    fn spark_to_utc_timestamp(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(this), Some(zone)) = (self.ast.child(id, "this"), self.ast.child(id, "zone"))
        else {
            return Ok(None);
        };
        let naive = self.naive_timestamp_sql(this)?;
        let zone = self.sql(zone)?;
        Ok(Some(format!(
            "{naive} AT TIME ZONE {zone} AT TIME ZONE 'UTC'"
        )))
    }

    fn spark_date_format_u(&mut self, id: NodeId) {
        let Some(fmt_node) = self.ast.child(id, "format") else {
            return;
        };
        if !self.ast.is_string(fmt_node) {
            return;
        }
        let updated = translate_java_u(self.ast.name(fmt_node));
        if updated != self.ast.name(fmt_node) {
            self.ast.set(fmt_node, "this", updated);
        }
    }

    fn spark_array_position(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(arr), Some(val)) = (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(None);
        };
        let repeatable = self.repeatable(arr)? && self.repeatable(val)?;
        let (arr_sql, val_sql) = (self.sql(arr)?, self.sql(val)?);
        if repeatable {
            Ok(Some(format!(
                "CASE WHEN {arr_sql} IS NULL OR {val_sql} IS NULL THEN NULL ELSE COALESCE(ARRAY_POSITION({arr_sql}, {val_sql}), 0) END"
            )))
        } else {
            Ok(Some(format!(
                "LIST_TRANSFORM([{{'a': {arr_sql}, 'v': {val_sql}}}], LAMBDA _x : CASE WHEN _x.a IS NULL OR _x.v IS NULL THEN NULL ELSE COALESCE(ARRAY_POSITION(_x.a, _x.v), 0) END)[1]"
            )))
        }
    }

    fn spark_array_union(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(a), Some(b)) = (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(None);
        };
        let repeatable = self.repeatable(a)? && self.repeatable(b)?;
        let (a_sql, b_sql) = (self.sql(a)?, self.sql(b)?);
        let dedup = "LIST_TRANSFORM(LIST_FILTER(RANGE(1, LEN(_u) + 1), LAMBDA _i : CASE WHEN _u[_i] IS NULL THEN NOT COALESCE(LIST_BOOL_OR(LIST_TRANSFORM(_u[1:_i - 1], LAMBDA _x : _x IS NULL)), FALSE) ELSE LIST_POSITION(_u, _u[_i]) = _i END), LAMBDA _i : _u[_i])";
        if repeatable {
            Ok(Some(format!(
                "CASE WHEN {a_sql} IS NULL OR {b_sql} IS NULL THEN NULL ELSE LIST_TRANSFORM([LIST_CONCAT({a_sql}, {b_sql})], LAMBDA _u : {dedup})[1] END"
            )))
        } else {
            Ok(Some(format!(
                "LIST_TRANSFORM([{{'a': {a_sql}, 'b': {b_sql}}}], LAMBDA _p : CASE WHEN _p.a IS NULL OR _p.b IS NULL THEN NULL ELSE LIST_TRANSFORM([LIST_CONCAT(_p.a, _p.b)], LAMBDA _u : {dedup})[1] END)[1]"
            )))
        }
    }

    fn spark_arrays_overlap(
        &mut self,
        a: NodeId,
        b: NodeId,
    ) -> Result<Option<String>, SqlglotError> {
        let repeatable = self.repeatable(a)? && self.repeatable(b)?;
        let (a_sql, b_sql) = (self.sql(a)?, self.sql(b)?);
        if repeatable {
            Ok(Some(format!(
                "CASE WHEN {a_sql} IS NULL OR {b_sql} IS NULL THEN NULL WHEN LIST_HAS_ANY({a_sql}, {b_sql}) THEN TRUE WHEN LEN({a_sql}) > 0 AND LEN({b_sql}) > 0 AND (LIST_BOOL_OR(LIST_TRANSFORM({a_sql}, LAMBDA _x : _x IS NULL)) OR LIST_BOOL_OR(LIST_TRANSFORM({b_sql}, LAMBDA _x : _x IS NULL))) THEN NULL ELSE FALSE END"
            )))
        } else {
            Ok(Some(format!(
                "LIST_TRANSFORM([{{'a': {a_sql}, 'b': {b_sql}}}], LAMBDA _p : CASE WHEN _p.a IS NULL OR _p.b IS NULL THEN NULL WHEN LIST_HAS_ANY(_p.a, _p.b) THEN TRUE WHEN LEN(_p.a) > 0 AND LEN(_p.b) > 0 AND (LIST_BOOL_OR(LIST_TRANSFORM(_p.a, LAMBDA _x : _x IS NULL)) OR LIST_BOOL_OR(LIST_TRANSFORM(_p.b, LAMBDA _x : _x IS NULL))) THEN NULL ELSE FALSE END)[1]"
            )))
        }
    }

    fn spark_zip_with(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(a), Some(b), Some(lambda)) = (
            self.ast.child(id, "this"),
            self.ast.child(id, "expression"),
            self.ast.child(id, "function"),
        ) else {
            return Ok(None);
        };
        let Some((body, params)) = self.lambda_parts(lambda) else {
            return Ok(None);
        };
        let [p1, p2] = params.as_slice() else {
            return Ok(None);
        };
        let (p1_name, p2_name) = (self.ast.name(*p1).to_owned(), self.ast.name(*p2).to_owned());
        self.substitute_lambda_params(lambda, body, &[(p1_name, "_p[1]"), (p2_name, "_p[2]")]);
        let repeatable = self.repeatable(a)? && self.repeatable(b)?;
        let (a_sql, b_sql, body_sql) = (self.sql(a)?, self.sql(b)?, self.sql(body)?);
        if repeatable {
            Ok(Some(format!(
                "CASE WHEN {a_sql} IS NULL OR {b_sql} IS NULL THEN NULL ELSE LIST_TRANSFORM(LIST_ZIP({a_sql}, {b_sql}), LAMBDA _p : {body_sql}) END"
            )))
        } else {
            Ok(Some(format!(
                "LIST_TRANSFORM([{{'a': {a_sql}, 'b': {b_sql}}}], LAMBDA _z : CASE WHEN _z.a IS NULL OR _z.b IS NULL THEN NULL ELSE LIST_TRANSFORM(LIST_ZIP(_z.a, _z.b), LAMBDA _p : {body_sql}) END)[1]"
            )))
        }
    }

    fn spark_nanvl(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(x), Some(y)) = (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(None);
        };
        let repeatable = self.repeatable(x)?;
        let (x_sql, y_sql) = (self.sql(x)?, self.sql(y)?);
        if repeatable {
            Ok(Some(format!(
                "CASE WHEN ISNAN({x_sql}) THEN {y_sql} ELSE {x_sql} END"
            )))
        } else {
            Ok(Some(format!(
                "LIST_TRANSFORM([{{'x': {x_sql}, 'y': {y_sql}}}], LAMBDA _n : CASE WHEN ISNAN(_n.x) THEN _n.y ELSE _n.x END)[1]"
            )))
        }
    }

    fn spark_regexp_substr(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(s), Some(pat)) = (self.ast.child(id, "this"), self.ast.child(id, "expression"))
        else {
            return Ok(None);
        };
        if ["position", "occurrence", "parameters"]
            .iter()
            .any(|k| self.ast.child(id, k).is_some())
        {
            return Ok(None);
        }
        let (s_sql, pat_sql) = (self.sql(s)?, self.sql(pat)?);
        Ok(Some(format!(
            "NULLIF(REGEXP_EXTRACT({s_sql}, {pat_sql}), '')"
        )))
    }

    fn spark_elt(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let Some(idx) = self.ast.child(id, "this") else {
            return Ok(None);
        };
        let items = nodes(&self.ast, id, "expressions");
        if items.is_empty() {
            return Ok(None);
        }
        let mut out = format!("CASE {}", self.sql(idx)?);
        for (i, item) in items.into_iter().enumerate() {
            out.push_str(&format!(" WHEN {} THEN {}", i + 1, self.sql(item)?));
        }
        out.push_str(" END");
        Ok(Some(out))
    }

    fn spark_substring_index(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(s), Some(delim), Some(count)) = (
            self.ast.child(id, "this"),
            self.ast.child(id, "delimiter"),
            self.ast.child(id, "count"),
        ) else {
            return Ok(None);
        };
        let nonempty_delim = self.ast.is_string(delim) && !self.ast.name(delim).is_empty();
        let lit_count = int_value(&self.ast, count);
        let (s_sql, delim_sql) = (self.sql(s)?, self.sql(delim)?);
        match lit_count {
            Some(0) => Ok(Some(format!(
                "CASE WHEN {s_sql} IS NULL OR {delim_sql} IS NULL THEN NULL ELSE '' END"
            ))),
            Some(n) if n > 0 => {
                let expr = format!(
                    "ARRAY_TO_STRING(STRING_SPLIT({s_sql}, {delim_sql})[1:{n}], {delim_sql})"
                );
                if nonempty_delim {
                    Ok(Some(expr))
                } else {
                    Ok(Some(format!(
                        "CASE WHEN {delim_sql} = '' THEN '' ELSE {expr} END"
                    )))
                }
            }
            Some(n) => {
                let expr = format!(
                    "ARRAY_TO_STRING(STRING_SPLIT({s_sql}, {delim_sql})[{n}:], {delim_sql})"
                );
                if nonempty_delim {
                    Ok(Some(expr))
                } else {
                    Ok(Some(format!(
                        "CASE WHEN {delim_sql} = '' THEN '' ELSE {expr} END"
                    )))
                }
            }
            None => {
                let count_sql = self.sql(count)?;
                Ok(Some(format!(
                    "CASE WHEN {s_sql} IS NULL OR {delim_sql} IS NULL OR {count_sql} IS NULL THEN NULL WHEN {count_sql} = 0 OR {delim_sql} = '' THEN '' WHEN {count_sql} > 0 THEN ARRAY_TO_STRING(STRING_SPLIT({s_sql}, {delim_sql})[1:{count_sql}], {delim_sql}) ELSE ARRAY_TO_STRING(STRING_SPLIT({s_sql}, {delim_sql})[{count_sql}:], {delim_sql}) END"
                )))
            }
        }
    }

    fn spark_anonymous_to_duckdb(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let name = self.ast.name(id).to_ascii_uppercase();
        if SPARK_DUCKDB_UNSUPPORTED_FUNCS.contains(&name.as_str()) {
            return self.duckdb_unsupported_fn(&name);
        }
        let args = self.nodes(id, "expressions");
        match (name.as_str(), args.as_slice()) {
            ("GET", &[arr, idx]) => {
                let (arr_sql, idx_sql) = (self.sql(arr)?, self.sql(idx)?);
                if int_value(&self.ast, idx).is_some_and(|n| n >= 0) {
                    Ok(Some(format!("LIST_EXTRACT({arr_sql}, {idx_sql} + 1)")))
                } else {
                    Ok(Some(format!(
                        "CASE WHEN {idx_sql} < 0 THEN NULL ELSE LIST_EXTRACT({arr_sql}, {idx_sql} + 1) END"
                    )))
                }
            }
            ("TRY_TO_DATE", &[s]) => Ok(Some(format!("TRY_CAST({} AS DATE)", self.sql(s)?))),
            ("TRY_TO_DATE", &[s, fmt]) => self.spark_try_parse_time(s, fmt, true),
            ("TRY_TO_TIMESTAMP", &[s]) => {
                Ok(Some(format!("TRY_CAST({} AS TIMESTAMP)", self.sql(s)?)))
            }
            ("TRY_TO_TIMESTAMP", &[s, fmt]) => self.spark_try_parse_time(s, fmt, false),
            ("ARRAYS_OVERLAP", &[a, b]) => self.spark_arrays_overlap(a, b),
            ("ARRAY_REPEAT", &[val, n]) => {
                let (val_sql, n_sql) = (self.sql(val)?, self.sql(n)?);
                if int_value(&self.ast, n).is_some_and(|k| k >= 0) {
                    Ok(Some(format!(
                        "LIST_TRANSFORM(RANGE({n_sql}), LAMBDA _ : {val_sql})"
                    )))
                } else {
                    Ok(Some(format!(
                        "CASE WHEN {n_sql} IS NULL THEN NULL ELSE LIST_TRANSFORM(RANGE(GREATEST({n_sql}, 0)), LAMBDA _ : {val_sql}) END"
                    )))
                }
            }
            ("FORALL", &[arr, lambda]) => {
                let (arr_sql, lambda_sql) = (self.sql(arr)?, self.sql(lambda)?);
                Ok(Some(format!(
                    "LIST_REDUCE(LIST_TRANSFORM({arr_sql}, {lambda_sql}), LAMBDA _a, _b : _a AND _b, TRUE)"
                )))
            }
            ("ISNULL", &[x]) => {
                let null = make!(self.ast, Kind::Null);
                let is_node = make!(self.ast, Kind::Is, this = x, expression = null);
                Ok(Some(self.sql(is_node)?))
            }
            ("ZEROIFNULL", &[x]) => Ok(Some(format!("COALESCE({}, 0)", self.sql(x)?))),
            ("REGEXP", &[s, pat]) => Ok(Some(format!(
                "REGEXP_MATCHES({}, {})",
                self.sql(s)?,
                self.sql(pat)?
            ))),
            ("TIMESTAMP_MILLIS", &[n]) => Ok(Some(format!("EPOCH_MS({})", self.sql(n)?))),
            ("TIMESTAMP_SECONDS", &[n]) => Ok(Some(format!("TO_TIMESTAMP({})", self.sql(n)?))),
            ("TRY_PARSE_JSON", &[s]) => Ok(Some(format!("TRY_CAST({} AS JSON)", self.sql(s)?))),
            ("MAP_FILTER", &[m, lambda]) => self.spark_map_hof(m, lambda, MapHof::Filter),
            ("TRANSFORM_KEYS", &[m, lambda]) => self.spark_map_hof(m, lambda, MapHof::Keys),
            ("TRANSFORM_VALUES", &[m, lambda]) => self.spark_map_hof(m, lambda, MapHof::Values),
            ("PMOD", &[a, b]) => {
                let repeatable = self.repeatable(a)? && self.repeatable(b)?;
                let (a_sql, b_sql) = (self.sql(a)?, self.sql(b)?);
                if repeatable {
                    Ok(Some(format!("((({a_sql} % {b_sql}) + {b_sql}) % {b_sql})")))
                } else {
                    Ok(Some(format!(
                        "LIST_TRANSFORM([{{'a': {a_sql}, 'b': {b_sql}}}], LAMBDA _m : ((_m.a % _m.b) + _m.b) % _m.b)[1]"
                    )))
                }
            }
            ("POSITIVE", &[x]) => Ok(Some(format!("(+({}))", self.sql(x)?))),
            ("ELT", [idx, rest @ ..]) if !rest.is_empty() => {
                let mut out = format!("CASE {}", self.sql(*idx)?);
                for (i, &item) in rest.iter().enumerate() {
                    out.push_str(&format!(" WHEN {} THEN {}", i + 1, self.sql(item)?));
                }
                out.push_str(" END");
                Ok(Some(out))
            }
            ("FIELD", [val, rest @ ..]) if !rest.is_empty() => {
                let mut out = format!("CASE {}", self.sql(*val)?);
                for (i, &item) in rest.iter().enumerate() {
                    out.push_str(&format!(" WHEN {} THEN {}", self.sql(item)?, i + 1));
                }
                out.push_str(" ELSE 0 END");
                Ok(Some(out))
            }
            _ => Ok(None),
        }
    }

    fn spark_try_parse_time(
        &mut self,
        s: NodeId,
        fmt: NodeId,
        to_date: bool,
    ) -> Result<Option<String>, SqlglotError> {
        let s_sql = self.sql(s)?;
        let fmt_sql = if self.ast.is_string(fmt) {
            let converted = spark_format_to_duckdb(self.ast.name(fmt), &self.dialect)?;
            let node = self.ast.string(&converted);
            self.sql(node)?
        } else {
            self.sql(fmt)?
        };
        let parsed = format!("TRY_STRPTIME({s_sql}, {fmt_sql})");
        Ok(Some(if to_date {
            format!("CAST({parsed} AS DATE)")
        } else {
            parsed
        }))
    }

    fn spark_map_hof(
        &mut self,
        map: NodeId,
        lambda: NodeId,
        kind: MapHof,
    ) -> Result<Option<String>, SqlglotError> {
        let Some((body, params)) = self.lambda_parts(lambda) else {
            return Ok(None);
        };
        let [k, v] = params.as_slice() else {
            return Ok(None);
        };
        let (k_name, v_name) = (self.ast.name(*k).to_owned(), self.ast.name(*v).to_owned());
        self.substitute_lambda_params(lambda, body, &[(k_name, "_e.key"), (v_name, "_e.value")]);
        let (map_sql, body_sql) = (self.sql(map)?, self.sql(body)?);
        Ok(Some(match kind {
            MapHof::Filter => format!(
                "MAP_FROM_ENTRIES(LIST_FILTER(MAP_ENTRIES({map_sql}), LAMBDA _e : {body_sql}))"
            ),
            MapHof::Keys => format!(
                "MAP_FROM_ENTRIES(LIST_TRANSFORM(MAP_ENTRIES({map_sql}), LAMBDA _e : {{'key': {body_sql}, 'value': _e.value}}))"
            ),
            MapHof::Values => format!(
                "MAP_FROM_ENTRIES(LIST_TRANSFORM(MAP_ENTRIES({map_sql}), LAMBDA _e : {{'key': _e.key, 'value': {body_sql}}}))"
            ),
        }))
    }

    fn lambda_parts(&self, lambda: NodeId) -> Option<(NodeId, Vec<NodeId>)> {
        if !self.ast.is(lambda, Kind::Lambda) {
            return None;
        }
        let body = self.ast.child(lambda, "this")?;
        let params: Vec<NodeId> = self
            .ast
            .expressions(lambda)
            .iter()
            .filter_map(Value::as_node)
            .collect();
        Some((body, params))
    }

    fn substitute_lambda_params(
        &mut self,
        lambda: NodeId,
        body: NodeId,
        replacements: &[(String, &str)],
    ) {
        let ast = &self.ast;
        let matches: Vec<(NodeId, &str)> = ast
            .walk(body, false)
            .filter_map(|node| {
                let parent = ast[node].parent?;
                let is_value = match ast[node].kind {
                    Kind::Column => !ast.get(node, "table").truthy(),
                    Kind::Identifier => match ast[parent].kind {
                        Kind::Column | Kind::TableAlias | Kind::ColumnDef | Kind::DataType => false,
                        Kind::Lambda | Kind::Dot | Kind::Alias => {
                            ast.child(parent, "this") == Some(node)
                        }
                        Kind::PropertyEQ => ast.child(parent, "expression") == Some(node),
                        _ => true,
                    },
                    _ => false,
                };
                if !is_value {
                    return None;
                }
                let name = ast.name(node);
                let &(_, target) = replacements
                    .iter()
                    .find(|(param, _)| param.eq_ignore_ascii_case(name))?;
                let shadowed = ast
                    .ancestors(node)
                    .take_while(|&above| above != lambda)
                    .filter(|&above| ast.is(above, Kind::Lambda))
                    .any(|above| {
                        ast.expressions(above)
                            .iter()
                            .filter_map(Value::as_node)
                            .any(|p| ast.name(p).eq_ignore_ascii_case(name))
                    });
                (!shadowed).then_some((node, target))
            })
            .collect();
        for (node, target) in matches {
            let replacement = make!(self.ast, Kind::Var, this = target.to_owned());
            self.ast.replace(node, replacement);
        }
    }
}

enum MapHof {
    Filter,
    Keys,
    Values,
}

fn translate_java_u(fmt: &str) -> String {
    let mut out = String::with_capacity(fmt.len() + 2);
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;
    let mut in_quote = false;
    while i < chars.len() {
        let ch = chars[i];
        if in_quote {
            out.push(ch);
            if ch == '\'' {
                if chars.get(i + 1) == Some(&'\'') {
                    out.push('\'');
                    i += 1;
                } else {
                    in_quote = false;
                }
            }
            i += 1;
            continue;
        }
        if ch == '\'' {
            in_quote = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '%' {
            out.push(ch);
            i += 1;
            if i < chars.len() {
                out.push(chars[i]);
                if chars[i] == '-' && i + 1 < chars.len() {
                    i += 1;
                    out.push(chars[i]);
                }
                i += 1;
            }
            continue;
        }
        let prev_alpha = i > 0 && chars[i - 1].is_ascii_alphabetic();
        let next_alpha = chars.get(i + 1).is_some_and(char::is_ascii_alphabetic);
        if ch == 'u' && !prev_alpha && !next_alpha {
            out.push_str("%u");
        } else {
            out.push(ch);
        }
        i += 1;
    }
    out
}

fn spark_format_to_duckdb(fmt: &str, duckdb: &Dialect) -> Result<String, SqlglotError> {
    let spark = Dialect::get_or_raise("spark")?;
    let mut spark_map: HashMap<String, String> = spark
        .time_mapping
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    spark_map
        .entry("u".to_owned())
        .or_insert_with(|| "%u".to_owned());
    let intermediate = format_time(fmt, &spark_map, None).unwrap_or_else(|| fmt.to_owned());
    let duckdb_map: HashMap<String, String> = duckdb
        .inverse_time_mapping
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    Ok(format_time(&intermediate, &duckdb_map, None).unwrap_or(intermediate))
}
