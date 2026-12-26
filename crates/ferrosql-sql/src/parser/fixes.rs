//! What the parser notes for the generator's fixes; see `docs/fixes.md`.

use crate::ast::{FROM_DUCKDB, GROUP_SYNTAX, GROUPED, GroupSyntax, Kind, NodeId};

use super::Parser;

impl Parser {
    /// Records in `meta`, which trees do not compare, what a function call says about its source.
    pub(super) fn note_call(&mut self, call: NodeId) {
        // A bitwise operation written as a function stays grouped, whatever infix precedence says.
        if self.ast[call].kind.is_bitwise_binary() {
            self.ast[call].meta.insert(GROUPED.into(), true);
        }
        if self.dialect.data.name == "duckdb"
            && self.ast.is_any(call, &[Kind::Log, Kind::Anonymous])
        {
            self.ast[call].meta.insert(FROM_DUCKDB.into(), true);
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
