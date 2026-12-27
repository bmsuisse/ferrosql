//! Reads a t-string `Template` for `ferrosql.sql` and hands its parts to `ferrosql_core::template`.

use std::borrow::Cow;

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::template::{Arg, Fragment, Param, ParamStyle, Template, TemplateError};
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
    Fragment(Vec<String>, Vec<(String, String)>, Vec<Owned>),
}

impl Owned {
    fn arg(&self) -> Arg<'_> {
        match self {
            Self::Plain(arg) => arg.clone(),
            Self::List(items) => Arg::List(items.iter().map(Self::arg).collect()),
            Self::Expr(ast, id) => Arg::Expr(ast, *id),
            Self::Fragment(texts, slots, args) => Arg::Fragment(Fragment {
                texts: texts.iter().map(|s| Cow::Borrowed(s.as_str())).collect(),
                slots: slots
                    .iter()
                    .map(|(n, s)| (Cow::Borrowed(n.as_str()), Cow::Borrowed(s.as_str())))
                    .collect(),
                args: args.iter().map(Self::arg).collect(),
            }),
        }
    }
}

fn template_parts<'py>(template: &Object<'py>) -> Option<(Bound<'py, PyAny>, Bound<'py, PyAny>)> {
    match (
        template.getattr("strings"),
        template.getattr("interpolations"),
    ) {
        (Ok(strings), Ok(interpolations)) => Some((strings, interpolations)),
        _ => None,
    }
}

type TemplateParts = (Vec<String>, Vec<(String, String)>, Vec<Owned>);

fn read_template(
    template: &Object<'_>,
    mut bound: Option<&mut Vec<Py<PyAny>>>,
) -> PyResult<TemplateParts> {
    let Some((strings, interpolations)) = template_parts(template) else {
        return Err(PyTypeError::new_err(format!(
            "sql() takes a t-string (Python 3.14+), not a {}",
            template.get_type().name()?
        )));
    };
    let strings: Vec<String> = strings.extract()?;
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
        let val = item.getattr("value")?;
        let owned = match bound.as_deref_mut() {
            Some(objs) => read_for_bind(&val, &name, &spec, objs)?,
            None => read(&val, &name, false)?,
        };
        values.push(owned);
        slots.push((name, spec));
    }
    Ok((strings, slots, values))
}

fn is_list_like(value: &Object<'_>) -> PyResult<bool> {
    Ok(value.cast::<PyList>().is_ok()
        || (value.cast::<PyTuple>().is_ok() && !value.hasattr("_fields")?))
}

fn copy_node(node: &Bound<'_, Node>) -> PyResult<Owned> {
    let (ast, id) = handle(node)?.with(&[], |tree, id, _| {
        let mut ast = Ast::new();
        let id = ast.copy_from(tree.ast, id);
        (ast, id)
    });
    Ok(Owned::Expr(ast, id))
}

fn read_for_bind(
    value: &Object<'_>,
    name: &str,
    spec: &str,
    bound: &mut Vec<Py<PyAny>>,
) -> PyResult<Owned> {
    match spec {
        "i" | "ident" | "table" | "column" | "l" | "literal" => read(value, name, false),
        "q" => {
            if let Ok(node) = value.cast::<Node>() {
                return copy_node(node);
            }
            if template_parts(value).is_some() {
                let (s, sl, v) = read_template(value, Some(bound))?;
                return Ok(Owned::Fragment(s, sl, v));
            }
            Err(PyValueError::new_err(format!(
                "{{{name}:q}} needs a SQL expression or a t-string"
            )))
        }
        "" => {
            if let Ok(node) = value.cast::<Node>() {
                return copy_node(node);
            }
            if template_parts(value).is_some() {
                let (s, sl, v) = read_template(value, Some(bound))?;
                return Ok(Owned::Fragment(s, sl, v));
            }
            if is_list_like(value)? {
                let mut items = Vec::new();
                for item in value.try_iter()? {
                    let item = item?;
                    if is_list_like(&item)? {
                        return Err(PyTypeError::new_err(format!(
                            "{{{name}}}: a list cannot be nested"
                        )));
                    }
                    let idx = bound.len();
                    bound.push(item.unbind());
                    items.push(Owned::Plain(Arg::Bind(idx)));
                }
                return Ok(Owned::List(items));
            }
            let idx = bound.len();
            bound.push(value.clone().unbind());
            Ok(Owned::Plain(Arg::Bind(idx)))
        }
        _ => Err(PyValueError::new_err(format!(
            "Unknown format spec {spec:?} on {{{name}}}: use i, l, q, ident, table or column"
        ))),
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
        return copy_node(node);
    }
    if template_parts(value).is_some() {
        let (s, sl, v) = read_template(value, None)?;
        return Ok(Owned::Fragment(s, sl, v));
    }
    if is_list_like(value)? && !in_list {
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
/// copy of an expression or nested t-string), `{x:i}` (`:ident`), `{x:table}` and `{x:column}` are
/// quoted names, `{x:l}` is a literal, and `{x:q}` is a SQL expression or fragment.
#[pyfunction]
#[pyo3(signature = (template, dialect=None))]
pub fn sql<'py>(
    py: Python<'py>,
    template: &Object<'py>,
    dialect: Option<&Object<'py>>,
) -> PyResult<Bound<'py, Node>> {
    let (strings, slots, values) = read_template(template, None)?;
    let strings: Vec<_> = strings.iter().map(String::as_str).collect();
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

/// Psycopg-style parameterized query from a t-string: `{x}` becomes a dialect placeholder (`$1`,
/// `?`, `@p1`, `:1`, `%s`), `:i`/`:ident`/`:table`/`:column` quote names, `:l` inlines literals,
/// and `:q` splices expressions or nested t-strings. Returns `(sql, params)`.
#[pyfunction]
#[pyo3(signature = (template, dialect=None, param_style=None))]
pub fn bind<'py>(
    py: Python<'py>,
    template: &Object<'py>,
    dialect: Option<&Object<'py>>,
    param_style: Option<&str>,
) -> PyResult<(String, Vec<Py<PyAny>>)> {
    let Some(_) = template_parts(template) else {
        return Err(PyTypeError::new_err(format!(
            "bind() takes a t-string (Python 3.14+), not a {}",
            template.get_type().name()?
        )));
    };
    let mut bound_objs = Vec::new();
    let (strings, slots, values) = read_template(template, Some(&mut bound_objs))?;
    let strings: Vec<_> = strings.iter().map(String::as_str).collect();
    let slots: Vec<_> = slots
        .iter()
        .map(|(name, spec)| (name.as_str(), spec.as_str()))
        .collect();
    let style = match param_style {
        Some(name) => Some(ParamStyle::parse(name).map_err(|error| template_error(py, error))?),
        None => None,
    };
    let checked = Template::new(&strings, &slots, &resolve(dialect)?)
        .map_err(|error| template_error(py, error))?;
    let args: Vec<_> = values.iter().map(Owned::arg).collect();
    let bound = checked
        .bind(&args, style, Default::default())
        .map_err(|error| template_error(py, error))?;
    let mut params = Vec::with_capacity(bound.params.len());
    for param in bound.params {
        match param {
            Param::Bind(idx) => {
                let obj = bound_objs
                    .get(idx)
                    .ok_or_else(|| PyValueError::new_err("Missing bound parameter"))?;
                params.push(obj.clone_ref(py));
            }
            _ => {
                return Err(PyValueError::new_err("Unexpected literal bound parameter"));
            }
        }
    }
    Ok((bound.sql, params))
}
