//! Port of `sqlglot/expressions/datatypes.py`.

use super::{ExprError, invalid};
use crate::ast::{Ast, DType, Kind, NodeId, Value};

impl Ast {
    /// `DataType.build` for a `DType`, a node, or the one string that needs no parser.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, DType};
    ///
    /// let mut ast = Ast::new();
    /// let int = ast.build_data_type(&DType::INT.into(), false, true)?;
    /// assert_eq!(ast.repr(int), "DataType(this=DType.INT)");
    /// # Ok::<(), ferrosql_core::expressions::ExprError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// When `dtype` names no data type, or is SQL.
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

    /// `self.is_type(*dtypes)` of any expression: a data type compares itself, a cast its target
    /// and anything else its annotated `_type`. [`Ast::is_type`] covers plain `DType` members.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, DType, Kind};
    ///
    /// let mut ast = Ast::new();
    /// let int = ast.build_data_type(&DType::INT.into(), false, true)?;
    /// let cast = ast.create(Kind::Cast, [("to", int.into())]);
    /// assert!(ast.expr_is_type(cast, &[DType::TEXT.into(), DType::INT.into()], false)?);
    /// # Ok::<(), ferrosql_core::expressions::ExprError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// For a cast without a target, and as [`Ast::data_type_is_type`].
    // py: expressions/core.py::Expression.is_type
    #[recursive::recursive]
    pub fn expr_is_type(
        &mut self,
        id: NodeId,
        dtypes: &[Value],
        check_nullable: bool,
    ) -> Result<bool, ExprError> {
        let info = self[id].kind.info();
        if info.is_data_type {
            return self.data_type_is_type(id, dtypes, check_nullable);
        }
        let operand = match info.is_cast {
            true => Some(self.require(id, "to")?),
            false => self[id].dtype,
        };
        match operand {
            Some(operand) => self.expr_is_type(operand, dtypes, false),
            None => Ok(false),
        }
    }

    /// `DataType.is_type`. Types with parameters, user defined ones and, with `check_nullable`,
    /// nullable ones are compared structurally.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, DType};
    ///
    /// let mut ast = Ast::new();
    /// let int = ast.build_data_type(&DType::INT.into(), false, true)?;
    /// ast.set(int, "nullable", true);
    /// assert!(ast.data_type_is_type(int, &[DType::INT.into()], false)?);
    /// assert!(!ast.data_type_is_type(int, &[DType::INT.into()], true)?);
    /// # Ok::<(), ferrosql_core::expressions::ExprError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// When a member of `dtypes` reached before a match names no data type.
    // py: expressions/datatypes.py::DataType.is_type
    pub fn data_type_is_type(
        &mut self,
        id: NodeId,
        dtypes: &[Value],
        check_nullable: bool,
    ) -> Result<bool, ExprError> {
        let is_nullable = self.get(id, "nullable").truthy();
        for dtype in dtypes {
            let other = self.build_data_type(dtype, true, false)?;
            let userdefined = Value::DType(DType::USERDEFINED);
            let matches = if !self.expressions(other).is_empty()
                || (check_nullable && (is_nullable || self.get(other, "nullable").truthy()))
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
