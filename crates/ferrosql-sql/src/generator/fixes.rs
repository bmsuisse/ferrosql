//! Generator output that differs from sqlglot on purpose; see `docs/fixes.md`.

use crate::ast::{Kind, NodeId};

use super::{Generator, Sql};

impl Generator {
    /// The fixed SQL of a node, or `None` to generate it as sqlglot does.
    pub(super) fn fixed_sql(&mut self, id: NodeId) -> Option<Sql> {
        let percentile = matches!(
            self.ast[id].kind,
            Kind::WithinGroup | Kind::PercentileCont | Kind::PercentileDisc
        );
        if percentile && self.dialect.data.name == "clickhouse" {
            return self.clickhouse_percentile_sql(id).transpose();
        }
        None
    }

    /// ClickHouse has no `PERCENTILE_CONT` or `PERCENTILE_DISC`.
    // ponytail: a Decimal column is not cast to Float64, as quantileExactInclusive would need.
    fn clickhouse_percentile_sql(
        &mut self,
        id: NodeId,
    ) -> Result<Option<String>, super::SqlglotError> {
        // Neither form of a NULLS modifier exists there: leave those as sqlglot writes them.
        if self.ast[id].parent.is_some_and(|parent| {
            self.ast
                .is_any(parent, &[Kind::IgnoreNulls, Kind::RespectNulls])
        }) {
            return Ok(None);
        }
        let ordered = self.ast.is(id, Kind::WithinGroup);
        let call = match ordered {
            true => self.ast.child(id, "this"),
            false => Some(id),
        };
        let Some(call) = call else { return Ok(None) };
        let discrete = self.ast.is(call, Kind::PercentileDisc);
        if !discrete && !self.ast.is(call, Kind::PercentileCont) {
            return Ok(None);
        }
        let (value, level, descending) = if ordered {
            let order = self.ast.child(id, "expression");
            let keys = order.map(|order| self.nodes(order, "expressions"));
            let Some(&[key]) = keys.as_deref() else {
                return Ok(None);
            };
            (
                self.ast.child(key, "this"),
                self.ast.child(call, "this"),
                self.flag(key, "desc"),
            )
        } else {
            (
                self.ast.child(call, "this"),
                self.ast.child(call, "expression"),
                false,
            )
        };
        let (Some(value), Some(level)) = (value, level) else {
            return Ok(None);
        };
        // DuckDB's list of levels and ordered arguments have no equivalent here.
        if self.ast.is(level, Kind::Array) || self.ast.is(level, Kind::Order) {
            return Ok(None);
        }
        // Complementing the level picks another row where level * count is whole.
        if discrete && descending {
            self.unsupported("Descending PERCENTILE_DISC is unsupported in ClickHouse")?;
            return Ok(None);
        }
        let mut level = self.sql(level)?;
        if descending {
            level = format!("1 - {level}");
        }
        let value = self.sql(value)?;
        Ok(Some(match discrete {
            true => format!("quantileExactWeighted({level})({value}, 1)"),
            false => format!("quantileExactInclusive({level})({value})"),
        }))
    }
}
