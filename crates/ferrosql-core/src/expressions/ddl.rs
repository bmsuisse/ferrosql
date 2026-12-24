//! Port of `sqlglot/expressions/ddl.py`. `selects`, `named_selects`, `ctes` and `kind_name` are in
//! [`super::query`], next to the other classes' versions of them.

use crate::ast::{Ast, NodeId, Value};

impl Ast {
    // py: expressions/ddl.py::Alter.actions
    pub fn actions(&self, id: NodeId) -> &[Value] {
        self.get(id, "actions").items()
    }
}
