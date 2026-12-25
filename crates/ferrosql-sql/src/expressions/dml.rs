//! Port of `sqlglot/expressions/dml.py`. `where`, `from_` and `with_` are in [`super::query`],
//! and `delete` in [`super::builders`].

use crate::ast::{Ast, Kind, NodeId};

impl Ast {
    // py: expressions/dml.py::DML.returning
    pub fn returning(&mut self, id: NodeId, expression: NodeId, copy: bool) -> NodeId {
        let into = Some((Kind::Returning, "this"));
        self.apply_builder(expression, id, "returning", copy, into)
    }

    // py: expressions/dml.py::Update.table
    pub fn update_table(&mut self, id: NodeId, expression: NodeId, copy: bool) -> NodeId {
        let into = Some((Kind::Table, "this"));
        self.apply_builder(expression, id, "this", copy, into)
    }

    // py: expressions/dml.py::Update.set_
    pub fn set_(&mut self, id: NodeId, exprs: &[NodeId], append: bool, copy: bool) -> NodeId {
        self.apply_list_builder(exprs, id, "expressions", append, copy)
    }
}
