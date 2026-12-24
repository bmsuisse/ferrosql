//! Port of `sqlglot/expressions/array.py`.

use super::ExprError;
use crate::ast::{Ast, Kind, NodeId, Value};

impl Ast {
    // py: expressions/array.py::Unnest.selects
    pub(super) fn unnest_selects(&mut self, id: NodeId) -> Result<Vec<NodeId>, ExprError> {
        let mut columns = self.udtf_selects(id)?;
        match self.get(id, "offset") {
            Value::Bool(true) => columns.push(self.identifier("offset", None)),
            offset => columns.extend(offset.as_node()),
        }
        Ok(columns)
    }

    // py: expressions/array.py::Map.keys
    // py: expressions/array.py::Map.values
    // py: expressions/array.py::VarMap.keys
    // py: expressions/array.py::VarMap.values
    /// `.keys` or `.values` of `Map` and `VarMap`, by `key`.
    pub fn map_items(&self, id: NodeId, key: &'static str) -> Result<&[Value], ExprError> {
        match self.child(id, key) {
            Some(array) => Ok(self.expressions(array)),
            None if self.is(id, Kind::VarMap) => Err(ExprError::NoAttribute(key)),
            None => Ok(&[]),
        }
    }
}
