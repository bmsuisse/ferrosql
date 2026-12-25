//! Port of `sqlglot/expressions/constraints.py`.

use crate::ast::{Ast, NodeId};

impl Ast {
    // py: expressions/constraints.py::ColumnConstraint.kind
    // py: expressions/query.py::ColumnDef.kind
    pub fn constraint_kind(&self, id: NodeId) -> Option<NodeId> {
        self.child(id, "kind")
    }
}
