//! DuckDB functions whose Databricks namesake gives other rows (`docs/fixes.md`).

use crate::ast::{FROM_DUCKDB, Kind, NodeId, Value};

use super::{Generator, SqlglotError};

impl Generator {
    /// `id` is what the parser marked as DuckDB's, or the `OVER` or `FILTER` around it.
    pub(super) fn duckdb_source_sql(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        const WRAPPERS: [Kind; 2] = [Kind::Window, Kind::Filter];
        // An aggregate is rewritten as a whole, outside its OVER and FILTER.
        let wrapped = self.ast[id].parent.is_some_and(|parent| {
            self.ast.is_any(parent, &WRAPPERS) && self.ast.child(parent, "this") == Some(id)
        });
        let mut call = id;
        while let Some(inner) = self
            .ast
            .child(call, "this")
            .filter(|_| self.ast.is_any(call, &WRAPPERS))
        {
            call = inner;
        }
        if !self.ast[call].meta.get(FROM_DUCKDB).truthy() {
            return Ok(None);
        }
        match self.ast[call].kind {
            Kind::ArrayAgg if !wrapped => self.list_with_nulls(id, call),
            Kind::Corr | Kind::RegrSlope if !wrapped => self.nan_without_variance(id, call),
            _ if call != id => Ok(None),
            // DuckDB averages in DOUBLE, Databricks keeps a DECIMAL to four more places.
            Kind::Avg => {
                let value = self.ast.child(id, "this");
                self.in_double(value)?;
                self.written_as_usual(id)
            }
            Kind::Quantile => self.within_group(id, "PERCENTILE_DISC", "quantile"),
            Kind::ArrayConcat => self.concat_lists(id).map(Some),
            // DuckDB drops the NULLs too.
            Kind::ArrayDistinct => {
                let list = self.ast.get(id, "this").clone();
                let distinct = self.func("ARRAY_DISTINCT", &[list])?;
                self.func("ARRAY_COMPACT", &[distinct.into()]).map(Some)
            }
            // NULL, not 0, for a missing element.
            Kind::ArrayPosition if !self.ast.get(id, "zero_based").truthy() => {
                let position = self.written_as_usual(id)?;
                Ok(position.map(|position| format!("NULLIF({position}, 0)")))
            }
            Kind::GenerateSeries => self.empty_when_descending(id),
            // NULL, not false.
            Kind::IsNan => {
                let Some(value) = self.ast.child(id, "this") else {
                    return Ok(None);
                };
                let value = self.operand(value)?;
                let call = self.written_as_usual(id)?;
                Ok(call.map(|call| format!("CASE WHEN NOT {value} IS NULL THEN {call} END")))
            }
            // A TINYINT, not a DOUBLE.
            Kind::Sign => {
                let call = self.written_as_usual(id)?;
                Ok(call.map(|call| format!("CAST({call} AS TINYINT)")))
            }
            // A scalar, 0 or empty, for JSON of another shape, where Databricks gives NULL.
            Kind::JSONKeys if self.ast.child(id, "expression").is_none() => {
                let Some(json) = self.ast.child(id, "this") else {
                    return Ok(None);
                };
                let json = self.operand(json)?;
                let keys = self.written_as_usual(id)?;
                Ok(keys.map(|keys| {
                    format!("CASE WHEN NOT {json} IS NULL THEN COALESCE({keys}, ARRAY()) END")
                }))
            }
            Kind::Trunc if self.ast.child(id, "decimals").is_some() => self.toward_zero(id),
            // `UNIX_TIMESTAMP` drops the fraction, and DuckDB's `epoch` is a DOUBLE.
            Kind::TimeToUnix => {
                let Some(value) = self.ast.child(id, "this") else {
                    return Ok(None);
                };
                let value = self.sql(value)?;
                let micros = format!("UNIX_MICROS(CAST({value} AS TIMESTAMP)) / 1000000");
                let operand = self.ast[id]
                    .parent
                    .is_some_and(|parent| self.ast.is(parent, Kind::Binary));
                Ok(Some(if operand {
                    format!("({micros})")
                } else {
                    micros
                }))
            }
            // `FROM_UNIXTIME` drops the fraction.
            Kind::UnixToTime
                if ["scale", "format", "zone", "hours", "minutes"]
                    .iter()
                    .all(|key| !self.ast.get(id, key).truthy()) =>
            {
                let seconds = self.ast.get(id, "this").clone();
                self.func("TIMESTAMP_SECONDS", &[seconds]).map(Some)
            }
            // The bits of a number, not its bytes.
            Kind::ToBinary if self.ast.get(id, "format") == &Value::None => {
                let Some(value) = self.ast.child(id, "this") else {
                    return Ok(None);
                };
                if self.ast.is_string(value) {
                    self.unsupported("Databricks has no TO_BINARY of the bits of a string")?;
                    return Ok(None);
                }
                self.func("BIN", &[value.into()]).map(Some)
            }
            Kind::Hash => {
                self.unsupported("Databricks has no DuckDB HASH")?;
                self.written_as_usual(id)
            }
            _ => Ok(None),
        }
    }

    /// DuckDB reads a NULL list as empty here, `CONCAT` returns NULL.
    fn concat_lists(&mut self, id: NodeId) -> Result<String, SqlglotError> {
        let mut lists: Vec<Value> = vec![self.ast.get(id, "this").clone()];
        lists.extend_from_slice(self.ast.expressions(id));
        let lists = self.nulls_as_empty(&lists)?;
        self.func("CONCAT", &lists)
    }

    pub(super) fn nulls_as_empty(&mut self, lists: &[Value]) -> Result<Vec<Value>, SqlglotError> {
        let mut read = Vec::with_capacity(lists.len());
        for list in lists.iter().filter_map(Value::as_node) {
            let sql = self.sql(list)?;
            read.push(Value::from(match self.ast.is(list, Kind::Array) {
                true => sql,
                false => format!("COALESCE({sql}, ARRAY())"),
            }));
        }
        Ok(read)
    }

    /// DuckDB's `trunc(x, n)` keeps `n` decimals; the Spark generator drops them.
    fn toward_zero(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(value), Some(places)) =
            (self.ast.child(id, "this"), self.ast.child(id, "decimals"))
        else {
            return Ok(None);
        };
        let constant = match self.ast[places].kind {
            Kind::Neg => self.ast.child(places, "this"),
            _ => Some(places),
        };
        if !constant.is_some_and(|node| self.ast.is(node, Kind::Literal)) {
            self.unsupported("Databricks truncates to a constant number of decimals only")?;
        }
        let args = [value, places].map(Value::from);
        let (value, up) = (self.operand(value)?, self.func("CEIL", &args)?);
        let down = self.func("FLOOR", &args)?;
        Ok(Some(format!(
            "CASE WHEN {value} < 0 THEN {up} ELSE {down} END"
        )))
    }

    /// DuckDB's series from a higher to a lower number is empty, `SEQUENCE` counts down.
    fn empty_when_descending(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
        let (Some(start), Some(end)) = (self.ast.child(id, "start"), self.ast.child(id, "end"))
        else {
            return Ok(None);
        };
        // With a step, or without the end, the generator writes something else.
        if self.ast.child(id, "step").is_some() || self.flag(id, "is_end_exclusive") {
            return Ok(None);
        }
        let number = |node: NodeId| {
            let literal = self.ast.is(node, Kind::Literal) && !self.ast.is_string(node);
            literal.then(|| self.ast.name(node).parse::<i64>().ok())?
        };
        if number(start).zip(number(end)).is_some_and(|(a, b)| a <= b) {
            return Ok(None);
        }
        let (low, high) = (self.operand(start)?, self.operand(end)?);
        let Some(series) = self.written_as_usual(id)? else {
            return Ok(None);
        };
        Ok(Some(format!(
            "CASE WHEN {low} > {high} THEN ARRAY() ELSE {series} END"
        )))
    }

    /// The node as it is written without this rewrite.
    fn written_as_usual(&mut self, call: NodeId) -> Result<Option<String>, SqlglotError> {
        self.ast[call].meta.insert(FROM_DUCKDB.into(), false);
        self.sql(call).map(Some)
    }

    /// Makes `value`, or the one `DISTINCT` value, a DOUBLE; an interval stays one.
    pub(super) fn in_double(&mut self, value: Option<NodeId>) -> Result<(), SqlglotError> {
        let Some(value) = value else { return Ok(()) };
        let value = self.distinct_value(value);
        let sql = self.operand(value)?;
        self.put_text(value, format!("{sql} * 1.0D"));
        Ok(())
    }

    fn distinct_value(&self, value: NodeId) -> NodeId {
        match self.ast.expressions(value) {
            &[Value::Node(only)] if self.ast.is(value, Kind::Distinct) => only,
            _ => value,
        }
    }

    /// Puts SQL already written where `node` was.
    fn put_text(&mut self, node: NodeId, sql: String) {
        let text = self.ast.create(Kind::Var, [("this", sql.into())]);
        self.ast.replace(node, text);
    }

    /// `COLLECT_LIST` drops NULLs, DuckDB's `list` keeps them: a struct is never NULL.
    fn list_with_nulls(
        &mut self,
        id: NodeId,
        call: NodeId,
    ) -> Result<Option<String>, SqlglotError> {
        let skips_nulls = self.ast[id]
            .parent
            .is_some_and(|parent| self.ast.is(parent, Kind::IgnoreNulls));
        let Some(mut value) = self.ast.child(call, "this").filter(|_| !skips_nulls) else {
            return Ok(None);
        };
        if self.ast.is(value, Kind::Order) {
            self.unsupported("Databricks cannot order the elements of an array aggregate")?;
            let Some(inner) = self.ast.child(value, "this") else {
                return Ok(None);
            };
            value = inner;
        }
        let value = self.distinct_value(value);
        let sql = self.sql(value)?;
        self.put_text(value, format!("STRUCT({sql} AS v)"));
        self.ast[call].meta.insert(FROM_DUCKDB.into(), false);
        let list = self.sql(id)?;
        Ok(Some(format!("TRANSFORM({list}, s -> s.v)")))
    }

    /// Without variance DuckDB's `corr` and `regr_slope` are NaN, Databricks' are NULL.
    fn nan_without_variance(
        &mut self,
        id: NodeId,
        call: NodeId,
    ) -> Result<Option<String>, SqlglotError> {
        self.ast[call].meta.insert(FROM_DUCKDB.into(), false);
        // The same OVER and FILTER around the count of pairs.
        let count = self.ast.copy(id);
        let mut inner = count;
        while let Some(this) = self
            .ast
            .child(inner, "this")
            .filter(|_| self.ast.is_any(inner, &[Kind::Window, Kind::Filter]))
        {
            inner = this;
        }
        let pairs: Vec<Value> = ["this", "expression"]
            .map(|key| self.ast.get(inner, key).clone())
            .into();
        let pairs = self.func("REGR_COUNT", &pairs)?;
        let value = self.sql(id)?;
        let pairs = if inner == count {
            pairs
        } else {
            self.put_text(inner, pairs);
            self.sql(count)?
        };
        Ok(Some(format!(
            "COALESCE({value}, CASE WHEN {pairs} > 0 THEN CAST('NaN' AS DOUBLE) END)"
        )))
    }

    /// The SQL of `id` as an operand: a looser operator is parenthesized.
    pub(super) fn operand(&mut self, id: NodeId) -> Result<String, SqlglotError> {
        let loose = !self.ast.is(id, Kind::Paren)
            && self.ast.is_any(
                id,
                &[Kind::Binary, Kind::Connector, Kind::Unary, Kind::Predicate],
            );
        let sql = self.sql(id)?;
        Ok(if loose { format!("({sql})") } else { sql })
    }
}
