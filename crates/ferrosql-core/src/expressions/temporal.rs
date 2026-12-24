//! Port of `sqlglot/expressions/temporal.py`, and `IntervalOp` of `core.py`, which only temporal
//! classes use. `TimeUnit.__init__` and `DateTrunc.__init__` are part of [`Ast::create`].

use super::ExprError;
use crate::ast::{Ast, DType, Kind, NodeId, Value};

impl Ast {
    // py: expressions/core.py::TimeUnit.unit
    // py: expressions/temporal.py::DateTrunc.unit
    pub fn unit(&self, id: NodeId) -> Option<NodeId> {
        self.child(id, "unit")
    }

    // py: expressions/core.py::IntervalOp.interval
    pub fn interval(&mut self, id: NodeId) -> NodeId {
        let this = self.child(id, "expression").map(|e| self.copy(e));
        let unit = self.unit(id).map(|unit| self.copy(unit));
        let args = [("this", this.into()), ("unit", unit.into())];
        self.create(Kind::Interval, args)
    }

    // py: expressions/temporal.py::TsOrDsAdd.return_type
    pub fn return_type(&mut self, id: NodeId) -> Result<NodeId, ExprError> {
        let mut dtype = self.get(id, "return_type").clone();
        if !dtype.truthy() {
            dtype = Value::DType(DType::DATE);
        }
        self.build_data_type(&dtype, false, true)
    }
}
