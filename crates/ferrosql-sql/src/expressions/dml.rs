//! `where`, `from_` and `with_` live in [`super::query`], and `delete` in [`super::builders`].

use crate::ast::{Ast, Kind, NodeId};

impl Ast {
    pub fn returning(&mut self, id: NodeId, expression: NodeId, copy: bool) -> NodeId {
        let into = Some((Kind::Returning, "this"));
        self.apply_builder(expression, id, "returning", copy, into)
    }

    pub fn update_table(&mut self, id: NodeId, expression: NodeId, copy: bool) -> NodeId {
        let into = Some((Kind::Table, "this"));
        self.apply_builder(expression, id, "this", copy, into)
    }

    pub fn set_(&mut self, id: NodeId, exprs: &[NodeId], append: bool, copy: bool) -> NodeId {
        self.apply_list_builder(exprs, id, "expressions", append, copy)
    }
}
