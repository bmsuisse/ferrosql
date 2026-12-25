//! `selects`, `named_selects`, `ctes` and `kind_name` live in [`super::query`].

use crate::ast::{Ast, NodeId, Value};

impl Ast {
    pub fn actions(&self, id: NodeId) -> &[Value] {
        self.get(id, "actions").items()
    }
}
