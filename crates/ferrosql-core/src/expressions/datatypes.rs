//! Port of `sqlglot/expressions/datatypes.py`.

use super::{ExprError, invalid};
use crate::ast::{Ast, DType, Kind, NodeId, Value};

impl Ast {
    /// `DataType.build` for a `DType`, a node, or the one string that needs no parser.
    // py: expressions/datatypes.py::DataType.build
    // py: expressions/datatypes.py::DataType.from_str
    // py: expressions/datatypes.py::DType.into_expr
    pub fn build_data_type(
        &mut self,
        dtype: &Value,
        udt: bool,
        copy: bool,
    ) -> Result<NodeId, ExprError> {
        match dtype {
            Value::Str(text) if text.to_uppercase() == "UNKNOWN" => {
                Ok(self.create(Kind::DataType, [("this", DType::UNKNOWN.into())]))
            }
            Value::Str(_) => Err(ExprError::NeedsParser),
            Value::DType(dtype) => Ok(self.create(Kind::DataType, [("this", (*dtype).into())])),
            Value::Node(id) if udt && self.is_any(*id, &[Kind::Identifier, Kind::Dot]) => {
                let args = [("this", DType::USERDEFINED.into()), ("kind", (*id).into())];
                Ok(self.create(Kind::DataType, args))
            }
            Value::Node(id) if self.is(*id, Kind::DataType) => Ok(self.maybe_copy(*id, copy)),
            _ => Err(invalid("Invalid data type. Expected str or DType")),
        }
    }

    /// `DataType.is_type` for any `dtypes`; [`Ast::is_type`] covers plain `DType` members.
    // py: expressions/datatypes.py::DataType.is_type
    pub fn data_type_is_type(&mut self, id: NodeId, dtypes: &[Value]) -> Result<bool, ExprError> {
        for dtype in dtypes {
            let other = self.build_data_type(dtype, true, false)?;
            let userdefined = Value::DType(DType::USERDEFINED);
            let matches = if !self.expressions(other).is_empty()
                || *self.this(id) == userdefined
                || *self.this(other) == userdefined
            {
                self.eq(id, other)
            } else {
                match (self.this(id), self.this(other)) {
                    // `INTERVAL` types keep a node in `this`, which compares by structure
                    (&Value::Node(a), &Value::Node(b)) => self.eq(a, b),
                    (a, b) => a == b,
                }
            };
            if matches {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
