//! Port of `sqlglot/expressions/functions.py`.

use super::ExprError;
use crate::ast::{Ast, Kind, NodeId, Value};

impl Ast {
    // py: expressions/functions.py::Case.when
    pub fn when(&mut self, id: NodeId, condition: NodeId, then: NodeId, copy: bool) -> NodeId {
        let instance = self.maybe_copy(id, copy);
        let condition = self.maybe_copy(condition, copy);
        let then = self.maybe_copy(then, copy);
        let args = [("this", condition.into()), ("true", then.into())];
        let branch = self.create(Kind::If, args);
        self.append(instance, "ifs", branch);
        instance
    }

    // py: expressions/functions.py::Case.else_
    pub fn else_(&mut self, id: NodeId, condition: NodeId, copy: bool) -> NodeId {
        let instance = self.maybe_copy(id, copy);
        let condition = self.maybe_copy(condition, copy);
        self.set(instance, "default", condition);
        instance
    }

    // py: expressions/functions.py::Cast.to
    pub fn to(&self, id: NodeId) -> Option<NodeId> {
        self.child(id, "to")
    }

    // py: expressions/functions.py::Cast.is_type
    pub fn cast_is_type(&mut self, id: NodeId, dtypes: &[Value]) -> Result<bool, ExprError> {
        let to = self.require(id, "to")?;
        self.data_type_is_type(to, dtypes, false)
    }

    // py: expressions/functions.py::VectorSearch.selects
    pub(super) fn vector_search_selects(&mut self, id: NodeId) -> Result<Vec<NodeId>, ExprError> {
        let aliases = self.udtf_selects(id)?;
        if !aliases.is_empty() {
            return Ok(aliases);
        }
        let query_table = self.child(id, "query_table");
        let has_query = !query_table.is_some_and(|table| self.is(table, Kind::Kwarg));
        let names = has_query.then_some("query").into_iter();
        Ok(names
            .chain(["base", "distance"])
            .map(|name| self.identifier(name, None))
            .collect())
    }
}
