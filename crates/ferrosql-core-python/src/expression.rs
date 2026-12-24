//! `sqlglot.expressions.Expr`, as far as overrides and tests need it: a handle on a node.

use ferrosql_core::ast::{Ast, Handle, Kind, NodeId, Value};
use pyo3::IntoPyObjectExt;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

#[pyclass(frozen, module = "ferrosql_core")]
pub struct Expression(Handle);

impl Expression {
    pub fn new(ast: Ast, id: NodeId) -> Self {
        Self(Handle::new(ast, id))
    }

    /// A copy of a node of an arena the parser or generator works on.
    pub fn copy_of(source: &Ast, id: NodeId) -> Self {
        let mut ast = Ast::new();
        let copy = ast.copy_from(source, id);
        Self::new(ast, copy)
    }

    /// Copies this node into such an arena.
    pub fn copy_into(&self, target: &mut Ast) -> NodeId {
        self.0
            .with(&[], |session, id, _| target.copy_from(session.ast, id))
    }

    fn value(&self, py: Python<'_>, key: &str) -> PyResult<Py<PyAny>> {
        self.0.with(&[], |session, id, _| {
            let value = session.ast.get(id, key).clone();
            to_object(py, &value, &mut |id| Expression(session.handle(id)))
        })
    }
}

fn to_object(
    py: Python<'_>,
    value: &Value,
    node: &mut impl FnMut(NodeId) -> Expression,
) -> PyResult<Py<PyAny>> {
    match value {
        Value::None => Ok(py.None()),
        Value::Bool(flag) => flag.into_py_any(py),
        Value::Int(number) => number.into_py_any(py),
        Value::BigInt(digits) => py
            .get_type::<pyo3::types::PyInt>()
            .call1((digits,))?
            .into_py_any(py),
        Value::Str(text) => text.into_py_any(py),
        Value::DType(dtype) => dtype.value().into_py_any(py),
        Value::Node(id) => node(*id).into_py_any(py),
        Value::List(values) => {
            let items = values
                .iter()
                .map(|value| to_object(py, value, node))
                .collect::<PyResult<Vec<_>>>()?;
            PyList::new(py, items)?.into_py_any(py)
        }
        // only the bindings that store host objects can give them back
        Value::Host(_) => Err(pyo3::exceptions::PyNotImplementedError::new_err(
            "not ported: host values in the ferrosql_core package",
        )),
    }
}

/// A Python argument value, its nodes copied into `ast`.
fn from_object(ast: &mut Ast, object: &Bound<'_, PyAny>) -> PyResult<Value> {
    if object.is_none() {
        Ok(Value::None)
    } else if let Ok(expression) = object.cast::<Expression>() {
        Ok(Value::Node(expression.get().copy_into(ast)))
    } else if let Ok(flag) = object.extract::<bool>() {
        Ok(Value::Bool(flag))
    } else if let Ok(number) = object.extract::<i64>() {
        Ok(Value::Int(number))
    } else if let Ok(text) = object.extract::<String>() {
        Ok(Value::Str(text))
    } else if let Ok(list) = object.cast::<PyList>() {
        let values = list.iter().map(|item| from_object(ast, &item));
        Ok(Value::List(values.collect::<PyResult<_>>()?))
    } else {
        Err(PyValueError::new_err(format!(
            "Unsupported argument {object}"
        )))
    }
}

#[pymethods]
impl Expression {
    /// `exp.<name>(**args)`, the argument nodes copied.
    #[staticmethod]
    #[pyo3(signature = (name, **args))]
    fn build(name: &str, args: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let kind = Kind::from_name(name)
            .ok_or_else(|| PyValueError::new_err(format!("Unknown expression '{name}'")))?;
        let mut ast = Ast::new();
        let mut values = Vec::new();
        for (key, value) in args.into_iter().flat_map(|args| args.iter()) {
            let key: String = key.extract()?;
            // argument names are the static ones of the class
            let key = kind
                .info()
                .arg_types
                .iter()
                .find(|(name, _)| *name == key)
                .ok_or_else(|| PyValueError::new_err(format!("Unexpected keyword: '{key}'")))?
                .0;
            values.push((key, from_object(&mut ast, &value)?));
        }
        let id = ast.create(kind, values);
        Ok(Self::new(ast, id))
    }

    #[getter]
    fn key(&self) -> &'static str {
        self.0
            .with(&[], |session, id, _| session.ast[id].kind.info().key)
    }

    #[getter]
    fn this(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.value(py, "this")
    }

    #[getter]
    fn expression(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.value(py, "expression")
    }

    #[getter]
    fn expressions(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.value(py, "expressions")? {
            none if none.is_none(py) => PyList::empty(py).into_py_any(py),
            list => Ok(list),
        }
    }

    fn arg(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        self.value(py, name)
    }

    fn __repr__(&self) -> String {
        self.0.with(&[], |session, id, _| session.ast.repr(id))
    }
}
