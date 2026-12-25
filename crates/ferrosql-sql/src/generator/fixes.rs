//! Generator output that differs from sqlglot on purpose; see `docs/fixes.md`.

use crate::ast::{GROUP_SYNTAX, GROUPED, GroupSyntax, Kind, NodeId};

use super::{Generator, Sql};

impl Generator {
    /// The fixed SQL of a node, or `None` to generate it as sqlglot does.
    pub(super) fn fixed_sql(&mut self, id: NodeId) -> Option<Sql> {
        if self.ast.is(id, Kind::RegexpReplace)
            && let Err(error) = self.rewrite_group_references(id)
        {
            return Some(Err(error));
        }
        let percentile = matches!(
            self.ast[id].kind,
            Kind::WithinGroup | Kind::PercentileCont | Kind::PercentileDisc
        );
        if percentile && self.dialect.data.name == "clickhouse" {
            return self.clickhouse_percentile_sql(id).transpose();
        }
        None
    }

    /// Whether the infix form of a bitwise function must be parenthesized under its parent.
    pub(super) fn loses_grouping(&self, id: NodeId) -> bool {
        let node = &self.ast[id];
        let Some(parent) = node
            .parent
            .filter(|_| node.meta.get(GROUPED).truthy() && node.kind.is_bitwise_binary())
        else {
            return false;
        };
        let above = self.ast[parent].kind;
        // DuckDB's shifts already parenthesize themselves under an operator.
        let shift = |kind| matches!(kind, Kind::BitwiseLeftShift | Kind::BitwiseRightShift);
        if self.dialect.data.name == "duckdb" && shift(node.kind) {
            return false;
        }
        if above.is_bitwise_binary() {
            return above != node.kind
                || (shift(above) && node.arg_key.as_deref() == Some("expression"));
        }
        matches!(
            above,
            Kind::BitwiseNot
                | Kind::Neg
                | Kind::Add
                | Kind::Sub
                | Kind::Mul
                | Kind::Div
                | Kind::Mod
                | Kind::IntDiv
        )
    }

    /// Rewrites `$1` to `\1`, or back, when the SQL was read with the other syntax.
    fn rewrite_group_references(&mut self, id: NodeId) -> Result<(), super::SqlglotError> {
        let target = GroupSyntax::of(self.dialect.data.name);
        let source = match self.ast[id].meta.get(GROUP_SYNTAX).as_str() {
            Some("$") => GroupSyntax::Dollar,
            Some("\\") => GroupSyntax::Backslash,
            _ => return Ok(()),
        };
        let Some(target) = target.filter(|&target| target != source) else {
            return Ok(());
        };
        let Some(replacement) = self.ast.child(id, "replacement") else {
            return Ok(());
        };
        let whole = match self.dialect.data.name {
            "postgres" => "\\&",
            _ => "\\0",
        };
        match translate(self.ast.name(replacement), source, whole) {
            Some(text) => {
                let literal = self.ast.string(&text);
                self.ast.replace(replacement, literal);
                self.ast[id].meta.insert(GROUP_SYNTAX.into(), target.mark());
                Ok(())
            }
            None => self.unsupported("REGEXP_REPLACE group reference has no equivalent"),
        }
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

/// The replacement in the syntax other than `source`; `None` for named and two digit groups.
fn translate(replacement: &str, source: GroupSyntax, whole: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = replacement.chars().peekable();
    while let Some(c) = chars.next() {
        match source {
            GroupSyntax::Dollar => match c {
                '$' => match chars.next()? {
                    '0' => out.push_str(whole),
                    digit @ '1'..='9' => out.extend(['\\', digit]),
                    _ => return None,
                },
                // Java: a backslash makes the next character literal.
                '\\' => match chars.next()? {
                    '\\' => out.push_str("\\\\"),
                    literal => out.push(literal),
                },
                _ => out.push(c),
            },
            GroupSyntax::Backslash => match c {
                '\\' => match chars.next() {
                    Some('0' | '&') => out.push_str("$0"),
                    Some(digit @ '1'..='9') => out.extend(['$', digit]),
                    _ => {
                        out.push_str("\\\\");
                        chars.next_if_eq(&'\\');
                    }
                },
                '$' => out.push_str("\\$"),
                _ => out.push(c),
            },
        }
    }
    Some(out)
}
