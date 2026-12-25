//! `ferrosql.sql(t"...")`: reads a PEP 750 `Template` by its attributes (the wheel is abi3-py310)
//! and hands its parts to `ferrosql_core::template`. A child module of `expressions`, for its
//! node handles.

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::template::{Arg, Template, TemplateError};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyBytes, PyDate, PyDateTime, PyFloat, PyInt, PyList, PyString, PyTuple, PyType,
};

use super::{Node, handle, wrap};
use crate::api::{parse_one, resolve};
use crate::errors::to_py;

type Object<'py> = Bound<'py, PyAny>;

/// A value read from Python; a tree is copied out of its arena, so that [`Arg`] can borrow it.
enum Owned {
    Plain(Arg<'static>),
    List(Vec<Owned>),
    Expr(Ast, NodeId),
}

impl Owned {
    fn arg(&self) -> Arg<'_> {
        match self {
            Self::Plain(arg) => arg.clone(),
            Self::List(items) => Arg::List(items.iter().map(Self::arg).collect()),
            Self::Expr(ast, id) => Arg::Expr(ast, *id),
        }
    }
}

/// `base.method(value)`: the base type's text, not what a subclass prints.
fn base_text(base: Bound<'_, PyType>, method: &str, value: &Object<'_>) -> PyResult<String> {
    base.call_method1(method, (value,))?.extract()
}

fn read(value: &Object<'_>, name: &str, in_list: bool) -> PyResult<Owned> {
    let py = value.py();
    let plain = |arg| Ok(Owned::Plain(arg));
    if value.is_none() {
        return plain(Arg::Null);
    }
    if let Ok(flag) = value.cast::<PyBool>() {
        return plain(Arg::Bool(flag.is_true()));
    }
    if let Ok(text) = value.cast::<PyString>() {
        return plain(Arg::Str(text.to_str()?.to_owned().into()));
    }
    if value.cast::<PyInt>().is_ok() {
        let text = base_text(py.get_type::<PyInt>(), "__repr__", value)?;
        return plain(Arg::Number(text));
    }
    if value.cast::<PyFloat>().is_ok() {
        let text = base_text(py.get_type::<PyFloat>(), "__repr__", value)?;
        return plain(Arg::Number(text));
    }
    let decimal = py
        .import("decimal")?
        .getattr("Decimal")?
        .cast_into::<PyType>()?;
    if value.is_instance(&decimal)? {
        return plain(Arg::Number(base_text(decimal, "__str__", value)?));
    }
    if let Ok(bytes) = value.cast::<PyBytes>() {
        return plain(Arg::Bytes(bytes.as_bytes().to_vec().into()));
    }
    let datetime = py.import("datetime")?;
    if value.cast::<PyDateTime>().is_ok() {
        let class = datetime.getattr("datetime")?;
        let iso = class.call_method1("isoformat", (value, " "))?;
        return plain(Arg::DateTime(iso.extract::<String>()?.into()));
    }
    if value.cast::<PyDate>().is_ok() {
        let class = datetime.getattr("date")?.cast_into::<PyType>()?;
        return plain(Arg::Date(base_text(class, "isoformat", value)?.into()));
    }
    if let Ok(node) = value.cast::<Node>() {
        let (ast, id) = handle(node)?.with(&[], |tree, id, _| {
            let mut ast = Ast::new();
            let id = ast.copy_from(tree.ast, id);
            (ast, id)
        });
        return Ok(Owned::Expr(ast, id));
    }
    let is_list = value.cast::<PyList>().is_ok()
        || (value.cast::<PyTuple>().is_ok() && !value.hasattr("_fields")?);
    if is_list && !in_list {
        let items: PyResult<_> = value
            .try_iter()?
            .map(|item| read(&item?, name, true))
            .collect();
        return Ok(Owned::List(items?));
    }
    Err(PyTypeError::new_err(format!(
        "{{{name}}}: cannot write a {} into SQL",
        value.get_type().name()?
    )))
}

fn template_error(py: Python<'_>, error: TemplateError) -> PyErr {
    match error {
        TemplateError::Invalid(message) => PyValueError::new_err(message),
        TemplateError::Sql(error) => to_py(py, &error),
        other => PyValueError::new_err(other.to_string()),
    }
}

/// The expression of a t-string, each interpolation in place as a node: `{x}` is a literal (or a
/// copy of an expression), `{x:ident}`, `{x:table}` and `{x:column}` are quoted names.
#[pyfunction]
#[pyo3(signature = (template, dialect=None))]
pub fn sql<'py>(
    py: Python<'py>,
    template: &Object<'py>,
    dialect: Option<&Object<'py>>,
) -> PyResult<Bound<'py, Node>> {
    let (Ok(strings), Ok(interpolations)) = (
        template.getattr("strings"),
        template.getattr("interpolations"),
    ) else {
        return Err(PyTypeError::new_err(format!(
            "sql() takes a t-string (Python 3.14+), not a {}",
            template.get_type().name()?
        )));
    };
    let strings: Vec<String> = strings.extract()?;
    let strings: Vec<_> = strings.iter().map(String::as_str).collect();
    let mut slots = Vec::new();
    let mut values = Vec::new();
    for item in interpolations.try_iter()? {
        let item = item?;
        let name: String = item.getattr("expression")?.extract()?;
        let spec: String = item.getattr("format_spec")?.extract()?;
        if !item.getattr("conversion")?.is_none() {
            return Err(PyValueError::new_err(format!(
                "{{{name}}}: conversions (!r, !s, !a and =) are not supported"
            )));
        }
        values.push(read(&item.getattr("value")?, &name, false)?);
        slots.push((name, spec));
    }
    let slots: Vec<_> = slots
        .iter()
        .map(|(name, spec)| (name.as_str(), spec.as_str()))
        .collect();
    let checked = Template::new(&strings, &slots, &resolve(dialect)?)
        .map_err(|error| template_error(py, error))?;
    let parsed = parse_one(py, checked.sql(), None, dialect, None, None)?
        .ok_or_else(|| PyValueError::new_err("No expression was parsed"))?;
    let args: Vec<_> = values.iter().map(Owned::arg).collect();
    let filled = handle(parsed.cast::<Node>()?)?.with(&[], |tree, root, _| {
        let root = checked.fill(tree.ast, root, &args)?;
        Ok(tree.handle(root))
    });
    wrap(py, &filled.map_err(|error| template_error(py, error))?)
}
