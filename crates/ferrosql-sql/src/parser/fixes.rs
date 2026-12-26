//! What the parser notes for the generator's fixes; see `docs/fixes.md`.

use crate::ast::{FROM_DUCKDB, FROM_SPARK, GROUP_SYNTAX, GROUPED, GroupSyntax, Kind, NodeId};

use super::Parser;

impl Parser {
    /// Marks what Spark or Databricks wrote, a call or a type.
    pub(super) fn note_spark(&mut self, node: NodeId) {
        if matches!(self.dialect.data.name, "spark" | "databricks") {
            self.ast[node].meta.insert(FROM_SPARK.into(), true);
        }
    }

    /// Records in `meta`, which trees do not compare, what a function call says about its source.
    pub(super) fn note_call(&mut self, mut call: NodeId) {
        // `f(x) OVER (...)` and `f(x) FILTER (...)` arrive as the outer node.
        let outer = [
            Kind::Window,
            Kind::Filter,
            Kind::IgnoreNulls,
            Kind::RespectNulls,
        ];
        while let Some(inner) = self
            .ast
            .child(call, "this")
            .filter(|_| self.ast.is_any(call, &outer))
        {
            call = inner;
        }
        // A bitwise operation written as a function stays grouped, whatever infix precedence says.
        if self.ast[call].kind.is_bitwise_binary() {
            self.ast[call].meta.insert(GROUPED.into(), true);
        }
        let meaning = [
            Kind::Log,
            Kind::Anonymous,
            Kind::ArgMax,
            Kind::ArgMin,
            Kind::Dayname,
            Kind::Monthname,
        ];
        if self.dialect.data.name == "duckdb" && self.ast.is_any(call, &meaning) {
            self.ast[call].meta.insert(FROM_DUCKDB.into(), true);
        }
        if self
            .ast
            .is_any(call, &[Kind::StrPosition, Kind::Quantile, Kind::Reduce])
        {
            self.note_spark(call);
        }
        if !self.ast.is(call, Kind::RegexpReplace) {
            return;
        }
        let refers = self
            .ast
            .child(call, "replacement")
            .filter(|&node| self.ast.is(node, Kind::Literal))
            .is_some_and(|node| self.ast.name(node).contains(['$', '\\']));
        if let Some(syntax) = GroupSyntax::of(self.dialect.data.name).filter(|_| refers) {
            self.ast[call]
                .meta
                .insert(GROUP_SYNTAX.into(), syntax.mark());
        }
    }
}
