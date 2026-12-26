//! DuckDB functions whose Databricks namesake gives other rows (`docs/fixes.md`).

use crate::ast::{FROM_DUCKDB, Kind, NodeId, Value};

use super::{Generator, SqlglotError};

impl Generator {
    /// `id` is what the parser marked as DuckDB's, or the `OVER` or `FILTER` around it.
    pub(super) fn from_duckdb_sql(&mut self, id: NodeId) -> Result<Option<String>, SqlglotError> {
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
            _ => Ok(None),
        }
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
