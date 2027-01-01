//! The builders of the `expressions` module: strings are parsed here, the tree is built by the core.

use ferrosql_core::ast::{Ast, Handle, Kind, NodeId, Value};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::expressions::{Convert, ExprError, JoinOptions, Name};
use pyo3::exceptions::{PyNotImplementedError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyBytes, PyDict, PyFloat, PyList, PyString, PyTuple, PyType};

use super::{Nesting, Node, Space, expr_error, handle, input, link, read, related, wrap};
use crate::api::{emit_logs, parse_one, resolve};
use crate::errors::{ParseError, TokenError, to_py};
use ferrosql_core::optimizer::schema::data_type_from_str;

#[path = "statements.rs"]
mod statements;

type Object<'py> = Bound<'py, PyAny>;
type Built<'py> = PyResult<Bound<'py, Node>>;

/// A new node from the arguments' nodes, which `fun` gets in the same order, in one arena.
fn build<'py>(
    py: Python<'py>,
    nodes: &[&Bound<'py, Node>],
    fun: impl FnOnce(&mut Ast, &[NodeId]) -> Result<NodeId, ExprError>,
) -> Built<'py> {
    let handles: PyResult<Vec<_>> = nodes.iter().map(|node| handle(node)).collect();
    let mut handles = handles?;
    // Without arguments the new node needs an arena of its own, started by a placeholder
    let is_empty = handles.is_empty();
    if is_empty {
        let mut ast = Ast::new();
        let placeholder = ast.push(Kind::Null);
        handles.push(Handle::new(ast, placeholder));
    }
    let built = handles[0].with(&handles[1..], |tree, first, others| {
        let mut ids = Vec::new();
        if !is_empty {
            ids.push(first);
            ids.extend_from_slice(others);
        }
        fun(tree.ast, &ids).map(|built| tree.handle(built))
    });
    let built = wrap(py, &built.map_err(expr_error)?)?;
    nodes.iter().try_for_each(|node| link(node))?;
    Ok(built)
}

/// The keyword arguments the builders share.
struct Options<'py> {
    dialect: Option<Object<'py>>,
    copy: bool,
    append: bool,
    /// The arguments are taken as [`Self::take_in`] takes them.
    keeps: bool,
    rest: Bound<'py, PyDict>,
}

impl<'py> Options<'py> {
    fn new(py: Python<'py>, kwargs: Option<&Bound<'py, PyDict>>, copy: bool) -> PyResult<Self> {
        let rest = match kwargs {
            Some(kwargs) => kwargs.copy()?,
            None => PyDict::new(py),
        };
        let mut options = Self {
            dialect: None,
            copy,
            append: true,
            keeps: false,
            rest,
        };
        options.dialect = options.take("dialect")?;
        if let Some(found) = options.take("copy")? {
            options.copy = found.is_truthy()?;
        }
        if let Some(found) = options.take("append")? {
            options.append = found.is_truthy()?;
        }
        Ok(options)
    }

    /// Removes a keyword; `None` counts as absent.
    fn take(&mut self, key: &str) -> PyResult<Option<Object<'py>>> {
        let found = self.rest.get_item(key)?;
        if found.is_some() {
            self.rest.del_item(key)?;
        }
        Ok(found.filter(|found| !found.is_none()))
    }

    fn flag(&mut self, key: &str) -> PyResult<Option<bool>> {
        self.take(key)?.map(|found| found.is_truthy()).transpose()
    }

    fn parse(&self, value: &Object<'py>, into: Option<Kind>, prefix: &str) -> Built<'py> {
        match self.keeps {
            true => self.take_in(value, into, prefix),
            false => parse(value, into, prefix, self.dialect.as_ref(), self.copy),
        }
    }

    /// As [`Self::parse`], but a node stays the caller's: sqlglot's builders copy the node they
    /// are called on, and of their arguments only those that they combine or check.
    fn take_in(&self, value: &Object<'py>, into: Option<Kind>, prefix: &str) -> Built<'py> {
        let copy = self.copy && is_placed(value)?;
        parse(value, into, prefix, self.dialect.as_ref(), copy)
    }

    /// The positional arguments, parsed; `None` is left out.
    fn parse_all(
        &self,
        values: &Bound<'py, PyTuple>,
        into: Option<Kind>,
        prefix: &str,
    ) -> PyResult<Vec<Bound<'py, Node>>> {
        let values = values.iter().filter(|value| !value.is_none());
        values
            .map(|value| self.parse(&value, into, prefix))
            .collect()
    }
}

/// Whether the value is a node in a tree already. Such a one is copied where sqlglot moves it:
/// one which is used again and again would keep every tree it was given to alive.
fn is_placed(value: &Object<'_>) -> PyResult<bool> {
    let node = value.cast::<Node>().ok();
    let placed = node.map(|node| read(node, |ast, id| ast[id].parent.is_some()));
    Ok(placed.transpose()?.unwrap_or(false))
}

// py: expressions/core.py::maybe_parse
fn parse<'py>(
    value: &Object<'py>,
    into: Option<Kind>,
    prefix: &str,
    dialect: Option<&Object<'py>>,
    copy: bool,
) -> Built<'py> {
    let py = value.py();
    if let Ok(node) = value.cast::<Node>() {
        return match copy {
            true => Node::copy(node),
            false => Ok(node.clone()),
        };
    }
    if value.is_none() {
        return Err(to_py(
            py,
            &SqlglotError::parse("SQL cannot be None".to_owned()),
        ));
    }
    let mut sql = value.str()?.to_string();
    if !prefix.is_empty() {
        sql = format!("{prefix} {sql}");
    }
    let into = into.map(|kind| PyString::new(py, kind.info().name).into_any());
    let found = parse_one(py, &sql, None, dialect, into.as_ref(), None)?;
    let found = found.ok_or_else(|| {
        to_py(
            py,
            &SqlglotError::parse("No expression was parsed".to_owned()),
        )
    })?;
    Ok(found.cast_into()?)
}

// py: expressions/builders.py::func
/// Returns a Func expression.
///
/// Examples:
///     >>> func("abs", 5).sql()
///     'ABS(5)'
///
///     >>> func("cast", this=5, to=DataType.build("DOUBLE")).sql()
///     'CAST(5 AS DOUBLE)'
///
/// Args:
///     name: the name of the function to build.
///     args: the args used to instantiate the function of interest.
///     copy: whether to copy the argument expressions.
///     dialect: the source dialect.
///     kwargs: the kwargs used to instantiate the function of interest.
///
/// Note:
///     The arguments `args` and `kwargs` are mutually exclusive.
///
/// Returns:
///     An instance of the function of interest, or an anonymous function, if `name` doesn't
///     correspond to an existing `sqlglot.expressions.Func` class.
#[pyfunction]
#[pyo3(signature = (name, *args, copy=true, dialect=None, **kwargs))]
fn func<'py>(
    name: &str,
    args: &Bound<'py, PyTuple>,
    copy: bool,
    dialect: Option<&Object<'py>>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = args.py();
    let resolved = resolve(dialect)?;
    let parsed = |value: Object<'py>| parse(&value, None, "", dialect, copy);
    let converted: Vec<_> = args.iter().map(parsed).collect::<PyResult<_>>()?;
    let mut keys = Vec::new();
    let mut nodes: Vec<_> = converted.iter().collect();
    let mut values = Vec::new();
    for (key, value) in kwargs.into_iter().flatten() {
        keys.push(key.extract::<String>()?);
        values.push(parsed(value)?);
    }
    nodes.extend(&values);
    let mut failure = None;
    let function = build(py, &nodes, |ast, ids| {
        let (args, values) = ids.split_at(converted.len());
        let keys = keys.iter().map(String::as_str);
        let kwargs: Vec<_> = keys.zip(values.iter().copied()).collect();
        let found = resolved.func(ast, name, args, &kwargs);
        found.map_err(|error| {
            failure = Some(error);
            ExprError::Invalid(String::new())
        })
    });
    emit_logs(py)?;
    if let Some(error) = failure {
        return Err(to_py(py, &error));
    }
    let function = function?;
    // error_messages also rejects unknown keywords
    function.call_method1("error_messages", (PyList::new(py, &converted)?,))?;
    Ok(function)
}

// py: expressions/core.py::Column.parts
// py: expressions/query.py::Table.parts
// py: expressions/core.py::Dot.parts
#[pyfunction]
fn _parts<'py>(expression: &Bound<'py, Node>) -> PyResult<Vec<Bound<'py, Node>>> {
    // Only the three classes that have parts are given this
    related(expression, |ast, id| ast.parts(id).unwrap_or_default())
}

// py: expressions/core.py::Dot.build
#[pyfunction]
fn _dot_build<'py>(py: Python<'py>, expressions: Vec<Bound<'py, Node>>) -> Built<'py> {
    build(py, &expressions.iter().collect::<Vec<_>>(), |ast, ids| {
        ast.dot_build(ids)
    })
}

/// Gracefully handle a possible string or expression.
///
/// Example:
///     >>> maybe_parse("1")
///     Literal(this=1, is_string=False)
///     >>> maybe_parse(to_identifier("x"))
///     Identifier(this=x, quoted=False)
///
/// Args:
///     sql_or_expression: the SQL code string or an expression
///     into: the SQLGlot Expr to parse into
///     dialect: the dialect used to parse the input expressions (in the case that an
///         input expression is a SQL string).
///     prefix: a string to prefix the sql with before it gets parsed
///         (automatically includes a space)
///     copy: whether to copy the expression.
///     **opts: other options to use to parse the input expressions (again, in the case
///         that an input expression is a SQL string).
///
/// Returns:
///     Expr: the parsed or given expression.
#[pyfunction]
#[pyo3(signature = (sql_or_expression, *, into=None, dialect=None, prefix=None, copy=false))]
fn maybe_parse<'py>(
    sql_or_expression: &Object<'py>,
    into: Option<&Bound<'py, PyType>>,
    dialect: Option<&Object<'py>>,
    prefix: Option<&str>,
    copy: bool,
) -> Built<'py> {
    let into = into.map(|class| {
        let name = class.name()?.to_string();
        Kind::from_name(&name)
            .ok_or_else(|| PyTypeError::new_err(format!("No parser registered for {name}")))
    });
    let into = into.transpose()?;
    parse(sql_or_expression, into, prefix.unwrap_or(""), dialect, copy)
}

/// The node of a data type given as SQL; `None` for anything else, `UNKNOWN` included.
// py: expressions/datatypes.py::DataType.build
pub fn parse_type<'py>(
    dtype: &Object<'py>,
    dialect: Option<&Object<'py>>,
    udt: bool,
) -> PyResult<Option<Bound<'py, Node>>> {
    let py = dtype.py();
    let Ok(sql) = dtype.cast::<PyString>() else {
        return Ok(None);
    };
    // A member of the `DType` enum is a type, not SQL
    if !dtype.is_exact_instance_of::<PyString>() || sql.to_str()?.to_uppercase() == "UNKNOWN" {
        return Ok(None);
    }
    let dialect = resolve(dialect)?;
    let parsed = data_type_from_str(&dialect, sql.to_str()?, udt);
    emit_logs(py)?;
    let (ast, root) = parsed.map_err(|error| to_py(py, &error))?;
    Ok(Some(wrap(py, &Handle::new(ast, root))?))
}

// py: expressions/core.py::convert
fn convert_value<'py>(value: &Object<'py>, copy: bool) -> Built<'py> {
    ferrosql_core::helper::maybe_grow(|| {
        let _nesting = Nesting::enter()?;
        let py = value.py();
        let leaf = |found: Convert| build(py, &[], |ast, _| Ok(ast.convert(&found, false)));
        if let Ok(node) = value.cast::<Node>() {
            return match copy {
                true => Node::copy(node),
                false => Ok(node.clone()),
            };
        }
        if let Ok(text) = value.cast::<PyString>() {
            return leaf(Convert::Str(text.to_str()?));
        }
        if let Ok(flag) = value.cast::<PyBool>() {
            return leaf(Convert::Bool(flag.is_true()));
        }
        let is_nan = value
            .cast::<PyFloat>()
            .is_ok_and(|number| number.value().is_nan());
        if value.is_none() || is_nan {
            return leaf(Convert::Null);
        }
        if value.is_instance(&py.import("numbers")?.getattr("Number")?)? {
            return leaf(Convert::Number(&value.str()?.to_cow()?));
        }
        if let Ok(bytes) = value.cast::<PyBytes>() {
            return leaf(Convert::Bytes(bytes.as_bytes()));
        }
        let datetime = py.import("datetime")?;
        if value.is_instance(&datetime.getattr("datetime")?)? {
            let iso = value.call_method1("isoformat", (" ",))?;
            let zone = value.getattr("tzinfo")?;
            let zone = zone.is_truthy()?.then(|| zone.str()).transpose()?;
            return leaf(Convert::DateTime {
                iso: &iso.extract::<String>()?,
                zone: zone
                    .as_ref()
                    .map(|zone| zone.to_cow())
                    .transpose()?
                    .as_deref(),
            });
        }
        if value.is_instance(&datetime.getattr("date")?)? {
            let text = value.call_method1("strftime", ("%Y-%m-%d",))?;
            return leaf(Convert::Date(&text.extract::<String>()?));
        }
        if value.is_instance(&datetime.getattr("time")?)? {
            let text = value.call_method0("isoformat")?;
            return leaf(Convert::Time(&text.extract::<String>()?));
        }
        let all = |items: Vec<Object<'py>>| -> PyResult<Vec<Bound<'py, Node>>> {
            items.iter().map(|item| convert_value(item, copy)).collect()
        };
        let container = |items: &[Bound<'py, Node>], is_tuple: bool| {
            build(py, &items.iter().collect::<Vec<_>>(), |ast, ids| {
                let items = ids.iter().map(|&id| Convert::Node(id)).collect();
                let found = match is_tuple {
                    true => Convert::Tuple(items),
                    false => Convert::List(items),
                };
                Ok(ast.convert(&found, false))
            })
        };
        if value.cast::<PyTuple>().is_ok() && !value.hasattr("_fields")? {
            let items = all(value.try_iter()?.collect::<PyResult<_>>()?)?;
            return container(&items, true);
        }
        if value.cast::<PyList>().is_ok() {
            let items = all(value.try_iter()?.collect::<PyResult<_>>()?)?;
            return container(&items, false);
        }
        if let Ok(dict) = value.cast::<PyDict>() {
            let count = dict.len();
            let mut items = all(dict.keys().iter().collect())?;
            items.extend(all(dict.values().iter().collect())?);
            return build(py, &items.iter().collect::<Vec<_>>(), |ast, ids| {
                let node = |&id: &NodeId| Convert::Node(id);
                let (keys, values) = ids.split_at(count);
                let entries = keys.iter().map(node).zip(values.iter().map(node));
                Ok(ast.convert(&Convert::Dict(entries.collect()), false))
            });
        }
        // A namedtuple, or an object with `__dict__`
        let fields: Vec<(String, Object<'py>)> = if value.hasattr("_fields")? {
            let names: Vec<String> = value.getattr("_fields")?.extract()?;
            let pair = |name: String| Ok::<_, PyErr>((name.clone(), value.getattr(name.as_str())?));
            names.into_iter().map(pair).collect::<PyResult<_>>()?
        } else if value.hasattr("__dict__")? {
            // A class has a `mappingproxy`, not a dict
            let items = value.getattr("__dict__")?.call_method0("items")?;
            items
                .try_iter()?
                .map(|item| item?.extract())
                .collect::<PyResult<_>>()?
        } else {
            return Err(PyValueError::new_err(format!("Cannot convert {value}")));
        };
        let (names, values): (Vec<_>, Vec<_>) = fields.into_iter().unzip();
        let items = all(values)?;
        build(py, &items.iter().collect::<Vec<_>>(), |ast, ids| {
            let fields = names.iter().zip(ids);
            let fields = fields.map(|(name, &id)| (name.as_str(), Convert::Node(id)));
            Ok(ast.convert(&Convert::Struct(fields.collect()), false))
        })
    })
}

#[pyfunction]
#[pyo3(signature = (value, copy=false))]
fn convert<'py>(value: &Object<'py>, copy: bool) -> Built<'py> {
    convert_value(value, copy)
}

/// A `str | Identifier | None` argument.
enum Ident<'py> {
    None,
    Str(String),
    Node(Bound<'py, Node>),
}

impl<'py> Ident<'py> {
    fn new(value: Option<&Object<'py>>) -> PyResult<Self> {
        let Some(value) = value.filter(|value| !value.is_none()) else {
            return Ok(Self::None);
        };
        if let Ok(node) = value.cast::<Node>() {
            return Ok(Self::Node(node.clone()));
        }
        let text = value.extract::<String>().map_err(|_| {
            let found = value.get_type();
            PyValueError::new_err(format!(
                "Name needs to be a string or an Identifier, got: {found}"
            ))
        });
        Ok(Self::Str(text?))
    }

    /// The name in the arena of [`build`], taking the node's id from `ids` in argument order.
    fn name<'a>(&'a self, ids: &mut impl Iterator<Item = NodeId>) -> Option<Name<'a>> {
        match self {
            Self::None => None,
            Self::Str(text) => Some(Name::Str(text)),
            Self::Node(_) => ids.next().map(Name::Node),
        }
    }
}

/// Runs a core builder whose arguments are names.
fn named<'py, const N: usize>(
    py: Python<'py>,
    names: [Option<&Object<'py>>; N],
    fun: impl FnOnce(&mut Ast, [Option<Name>; N]) -> Result<NodeId, ExprError>,
) -> Built<'py> {
    let names: PyResult<Vec<_>> = names.into_iter().map(Ident::new).collect();
    let names = names?;
    let nodes: Vec<_> = names
        .iter()
        .filter_map(|name| match name {
            Ident::Node(node) => Some(node),
            _ => None,
        })
        .collect();
    build(py, &nodes, |ast, ids| {
        let mut ids = ids.iter().copied();
        fun(ast, std::array::from_fn(|at| names[at].name(&mut ids)))
    })
}

fn required<'a>(name: Option<Name<'a>>) -> Result<Name<'a>, ExprError> {
    name.ok_or_else(|| ExprError::Invalid("Name cannot be None".to_owned()))
}

// py: expressions/core.py::to_identifier
#[pyfunction]
#[pyo3(signature = (name, quoted=None, copy=true))]
fn to_identifier<'py>(
    name: &Object<'py>,
    quoted: Option<bool>,
    copy: bool,
) -> PyResult<Option<Bound<'py, Node>>> {
    if name.is_none() {
        return Ok(None);
    }
    let found = named(name.py(), [Some(name)], |ast, [name]| {
        ast.to_identifier(required(name)?, quoted, copy)
    });
    found.map(Some)
}

// py: expressions/core.py::column
#[pyfunction]
#[pyo3(signature = (col, table=None, db=None, catalog=None, *, fields=None, quoted=None, copy=true))]
fn column<'py>(
    col: &Object<'py>,
    table: Option<&Object<'py>>,
    db: Option<&Object<'py>>,
    catalog: Option<&Object<'py>>,
    fields: Option<Vec<Object<'py>>>,
    quoted: Option<bool>,
    copy: bool,
) -> Built<'py> {
    let py = col.py();
    let fields = fields.unwrap_or_default();
    let fields: PyResult<Vec<_>> = fields
        .iter()
        .map(|field| to_identifier(field, quoted, copy))
        .collect();
    let fields: Vec<_> = fields?.into_iter().flatten().collect();
    let column = named(
        py,
        [Some(col), table, db, catalog],
        |ast, [col, table, db, catalog]| {
            ast.column(required(col)?, [table, db, catalog], &[], quoted, copy)
        },
    )?;
    if fields.is_empty() {
        return Ok(column);
    }
    let parts: Vec<_> = std::iter::once(&column).chain(&fields).collect();
    build(py, &parts, |ast, ids| ast.dot_build(ids))
}

// py: expressions/builders.py::table_
#[pyfunction]
#[pyo3(signature = (table, db=None, catalog=None, quoted=None, alias=None))]
fn table_<'py>(
    table: &Object<'py>,
    db: Option<&Object<'py>>,
    catalog: Option<&Object<'py>>,
    quoted: Option<bool>,
    alias: Option<&Object<'py>>,
) -> Built<'py> {
    named(
        table.py(),
        [Some(table), db, catalog, alias],
        |ast, [table, db, catalog, alias]| ast.table_(table, db, catalog, quoted, alias),
    )
}

/// Whether `value` is a node of the class of `kind`.
fn is_kind(value: &Object<'_>, kind: Kind) -> PyResult<bool> {
    let Ok(node) = value.cast::<Node>() else {
        return Ok(false);
    };
    super::read(node, |ast, id| ast.is(id, kind))
}

// py: helper.py::split_num_words
/// Splits a dotted name, padding the front with `None` up to `num_words` parts.
fn split_words(value: &str, num_words: usize) -> Vec<Option<&str>> {
    let words: Vec<_> = value.split('.').collect();
    let padding = num_words.saturating_sub(words.len());
    let padding = std::iter::repeat_n(None, padding);
    padding.chain(words.into_iter().map(Some)).collect()
}

fn set_kwargs<'py>(node: Bound<'py, Node>, kwargs: &Bound<'py, PyDict>) -> Built<'py> {
    for (key, value) in kwargs {
        node.call_method1("set", (key, value))?;
    }
    Ok(node)
}

// py: expressions/builders.py::to_table
#[pyfunction]
#[pyo3(signature = (sql_path, dialect=None, copy=true, **kwargs))]
fn to_table<'py>(
    sql_path: &Object<'py>,
    dialect: Option<&Object<'py>>,
    copy: bool,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = sql_path.py();
    if is_kind(sql_path, Kind::Table)? {
        return parse(sql_path, None, "", None, copy);
    }
    let table = match parse(sql_path, Some(Kind::Table), "", dialect, false) {
        Err(error) if error.is_instance_of::<ParseError>(py) => {
            let text: String = sql_path.extract()?;
            let words = split_words(&text, 3);
            let [catalog, db, this] = words[..] else {
                return Err(error);
            };
            if this.is_none_or(str::is_empty) {
                return Err(error);
            }
            build(py, &[], |ast, _| {
                let [this, db, catalog] = [this, db, catalog].map(|word| word.map(Name::Str));
                ast.table_(this, db, catalog, None, None)
            })?
        }
        found => found?,
    };
    match kwargs {
        Some(kwargs) => set_kwargs(table, kwargs),
        None => Ok(table),
    }
}

// py: expressions/builders.py::to_column
#[pyfunction]
#[pyo3(signature = (sql_path, quoted=None, dialect=None, copy=true, **kwargs))]
fn to_column<'py>(
    sql_path: &Object<'py>,
    quoted: Option<bool>,
    dialect: Option<&Object<'py>>,
    copy: bool,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = sql_path.py();
    if is_kind(sql_path, Kind::Column)? {
        return parse(sql_path, None, "", None, copy);
    }
    let found = match parse(sql_path, Some(Kind::Column), "", dialect, false) {
        Err(error) if error.is_instance_of::<ParseError>(py) => {
            let text: String = sql_path.extract()?;
            let words = PyTuple::new(py, text.split('.').rev().collect::<Vec<_>>())?;
            let options = match kwargs {
                Some(kwargs) => kwargs.copy()?,
                None => PyDict::new(py),
            };
            options.set_item("quoted", quoted)?;
            let column = wrap_pyfunction!(column, py)?.call(words, Some(&options))?;
            return Ok(column.cast_into()?);
        }
        found => found?,
    };
    if let Some(kwargs) = kwargs {
        set_kwargs(found.clone(), kwargs)?;
    }
    if quoted == Some(true) {
        handle(&found)?.with(&[], |tree, id, _| {
            let nodes: Vec<_> = tree.ast.dfs(id).collect();
            for node in nodes {
                if tree.ast.is(node, Kind::Identifier) {
                    tree.ast.set(node, "quoted", true);
                }
            }
        });
    }
    Ok(found)
}

// py: expressions/builders.py::parse_identifier
#[pyfunction]
#[pyo3(signature = (name, dialect=None))]
fn parse_identifier<'py>(name: &Object<'py>, dialect: Option<&Object<'py>>) -> Built<'py> {
    let py = name.py();
    if let Ok(text) = name.extract::<String>() {
        let found = build(py, &[], |ast, _| ast.parse_identifier(&text));
        if found.is_ok() {
            return found;
        }
    }
    match parse(name, Some(Kind::Identifier), "", dialect, false) {
        Err(error)
            if error.is_instance_of::<ParseError>(py) || error.is_instance_of::<TokenError>(py) =>
        {
            named(py, [Some(name)], |ast, [name]| {
                ast.to_identifier(required(name)?, None, true)
            })
        }
        // A name like `$t` parses as a parameter: the identifier is the name itself.
        Ok(found) if name.extract::<String>().is_ok() && !is_identifier(&found)? => {
            named(py, [Some(name)], |ast, [name]| {
                ast.to_identifier(required(name)?, None, true)
            })
        }
        found => found,
    }
}

fn is_identifier(node: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(node.get_type().name()? == "Identifier")
}

// py: expressions/core.py::_combine
/// Parses the conditions, leaving out `None`, and combines them with `kind`.
fn combine<'py>(
    expressions: &[Object<'py>],
    kind: Kind,
    options: &Options<'py>,
    wrap_operands: bool,
) -> Built<'py> {
    let found: PyResult<Vec<_>> = expressions
        .iter()
        .filter(|value| !value.is_none())
        .map(|value| options.parse(value, Some(Kind::Condition), ""))
        .collect();
    let found = found?;
    let Some(first) = found.first() else {
        let message = "not enough values to unpack (expected at least 1, got 0)";
        return Err(PyValueError::new_err(message));
    };
    let py = first.py();
    // The operands were copied by the parse above
    build(
        py,
        &found.iter().collect::<Vec<_>>(),
        |ast, ids| match kind {
            Kind::And => ast.and_(ids, false, wrap_operands),
            Kind::Or => ast.or_(ids, false, wrap_operands),
            _ => ast.xor(ids, false, wrap_operands),
        },
    )
}

fn connector<'py>(
    kind: Kind,
    expressions: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let mut options = Options::new(expressions.py(), kwargs, true)?;
    let wrap_operands = options.flag("wrap")?.unwrap_or(true);
    let expressions: Vec<_> = expressions.iter().collect();
    combine(&expressions, kind, &options, wrap_operands)
}

/// Combine multiple conditions with an AND logical operator.
///
/// Example:
///     >>> and_("x=1", and_("y=1", "z=1")).sql()
///     'x = 1 AND (y = 1 AND z = 1)'
///
/// Args:
///     *expressions: the SQL code strings to parse.
///         If an Expr instance is passed, this is used as-is.
///     dialect: the dialect used to parse the input expression.
///     copy: whether to copy `expressions` (only applies to Exprs).
///     wrap: whether to wrap the operands in `Paren`s. This is true by default to avoid
///         precedence issues, but can be turned off when the produced AST is too deep and
///         causes recursion-related issues.
///     **opts: other options to use to parse the input expressions.
///
/// Returns:
///     The new condition
#[pyfunction]
#[pyo3(signature = (*expressions, **kwargs))]
fn and_<'py>(expressions: &Bound<'py, PyTuple>, kwargs: Option<&Bound<'py, PyDict>>) -> Built<'py> {
    connector(Kind::And, expressions, kwargs)
}

/// Combine multiple conditions with an OR logical operator.
///
/// Example:
///     >>> or_("x=1", or_("y=1", "z=1")).sql()
///     'x = 1 OR (y = 1 OR z = 1)'
///
/// Args:
///     *expressions: the SQL code strings to parse.
///         If an Expr instance is passed, this is used as-is.
///     dialect: the dialect used to parse the input expression.
///     copy: whether to copy `expressions` (only applies to Exprs).
///     wrap: whether to wrap the operands in `Paren`s. This is true by default to avoid
///         precedence issues, but can be turned off when the produced AST is too deep and
///         causes recursion-related issues.
///     **opts: other options to use to parse the input expressions.
///
/// Returns:
///     The new condition
#[pyfunction]
#[pyo3(signature = (*expressions, **kwargs))]
fn or_<'py>(expressions: &Bound<'py, PyTuple>, kwargs: Option<&Bound<'py, PyDict>>) -> Built<'py> {
    connector(Kind::Or, expressions, kwargs)
}

/// Combine multiple conditions with an XOR logical operator.
///
/// Example:
///     >>> xor("x=1", xor("y=1", "z=1")).sql()
///     'x = 1 XOR (y = 1 XOR z = 1)'
///
/// Args:
///     *expressions: the SQL code strings to parse.
///         If an Expr instance is passed, this is used as-is.
///     dialect: the dialect used to parse the input expression.
///     copy: whether to copy `expressions` (only applies to Exprs).
///     wrap: whether to wrap the operands in `Paren`s. This is true by default to avoid
///         precedence issues, but can be turned off when the produced AST is too deep and
///         causes recursion-related issues.
///     **opts: other options to use to parse the input expressions.
///
/// Returns:
///     The new condition
#[pyfunction]
#[pyo3(signature = (*expressions, **kwargs))]
fn xor<'py>(expressions: &Bound<'py, PyTuple>, kwargs: Option<&Bound<'py, PyDict>>) -> Built<'py> {
    connector(Kind::Xor, expressions, kwargs)
}

/// Initialize a logical condition expression.
///
/// Example:
///     >>> condition("x=1").sql()
///     'x = 1'
///
///     This is helpful for composing larger logical syntax trees:
///     >>> where = condition("x=1")
///     >>> where = where.and_("y=1")
///     >>> where.sql()
///     'x = 1 AND y = 1'
///
/// Args:
///     *expression: the SQL code string to parse.
///         If an Expr instance is passed, this is used as-is.
///     dialect: the dialect used to parse the input expression (in the case that the
///         input expression is a SQL string).
///     copy: Whether to copy `expression` (only applies to expressions).
///     **opts: other options to use to parse the input expressions (again, in the case
///         that the input expression is a SQL string).
///
/// Returns:
///     The new Condition instance
#[pyfunction]
#[pyo3(signature = (expression, dialect=None, copy=true))]
fn condition<'py>(
    expression: &Object<'py>,
    dialect: Option<&Object<'py>>,
    copy: bool,
) -> Built<'py> {
    parse(expression, Some(Kind::Condition), "", dialect, copy)
}

/// Wrap a condition with a NOT operator.
///
/// Example:
///     >>> not_("this_suit='black'").sql()
///     "NOT this_suit = 'black'"
///
/// Args:
///     expression: the SQL code string to parse.
///         If an Expr instance is passed, this is used as-is.
///     dialect: the dialect used to parse the input expression.
///     copy: whether to copy the expression or not.
///     **opts: other options to use to parse the input expressions.
///
/// Returns:
///     The new condition.
#[pyfunction]
#[pyo3(signature = (expression, dialect=None, copy=true))]
fn not_<'py>(expression: &Object<'py>, dialect: Option<&Object<'py>>, copy: bool) -> Built<'py> {
    let this = condition(expression, dialect, copy)?;
    build(expression.py(), &[&this], |ast, ids| {
        Ok(ast.not_(ids[0], false))
    })
}

/// Wrap an expression in parentheses.
///
/// Example:
///     >>> paren("5 + 3").sql()
///     '(5 + 3)'
///
/// Args:
///     expression: the SQL code string to parse.
///         If an Expr instance is passed, this is used as-is.
///     copy: whether to copy the expression or not.
///
/// Returns:
///     The wrapped expression.
#[pyfunction]
#[pyo3(signature = (expression, copy=true))]
fn paren<'py>(expression: &Object<'py>, copy: bool) -> Built<'py> {
    let this = parse(expression, None, "", None, copy)?;
    build(expression.py(), &[&this], |ast, ids| {
        Ok(ast.paren(ids[0], false))
    })
}

// py: expressions/core.py::alias_
/// Create an Alias expression.
///
/// Example:
///     >>> alias_('foo', 'bar').sql()
///     'foo AS bar'
///
///     >>> alias_('(select 1, 2)', 'bar', table=['a', 'b']).sql()
///     '(SELECT 1, 2) AS bar(a, b)'
///
/// Args:
///     expression: the SQL code strings to parse.
///         If an Expr instance is passed, this is used as-is.
///     alias: the alias name to use. If the name has
///         special characters it is quoted.
///     table: Whether to create a table alias, can also be a list of columns.
///     quoted: whether to quote the alias
///     dialect: the dialect used to parse the input expression.
///     copy: Whether to copy the expression.
///     **opts: other options to use to parse the input expressions.
///
/// Returns:
///     Alias: the aliased expression
#[pyfunction]
#[pyo3(signature = (expression, alias, table=None, quoted=None, dialect=None, copy=true))]
fn alias_<'py>(
    expression: &Object<'py>,
    alias: Option<&Object<'py>>,
    table: Option<&Object<'py>>,
    quoted: Option<bool>,
    dialect: Option<&Object<'py>>,
    copy: bool,
) -> Built<'py> {
    let py = expression.py();
    let this = parse(expression, None, "", dialect, copy)?;
    let alias = Ident::new(alias)?;
    let table = table.filter(|table| table.is_truthy().unwrap_or(false));
    let columns: Option<Vec<_>> = table
        .map(|table| match table.cast::<PyBool>() {
            Ok(_) => Ok(Vec::new()),
            Err(_) => table
                .try_iter()?
                .map(|column| Ident::new(Some(&column?)))
                .collect::<PyResult<_>>(),
        })
        .transpose()?;
    let mut nodes = vec![&this];
    for name in std::iter::once(&alias).chain(columns.iter().flatten()) {
        if let Ident::Node(node) = name {
            nodes.push(node);
        }
    }
    build(py, &nodes, |ast, ids| {
        let mut ids = ids.iter().copied();
        let this = ids.next().unwrap_or_else(|| ast.push(Kind::Null));
        let alias = alias.name(&mut ids);
        let columns: Option<Vec<_>> = columns.as_ref().map(|columns| {
            let columns = columns.iter();
            columns.filter_map(|name| name.name(&mut ids)).collect()
        });
        ast.alias_(this, alias, columns.as_deref(), quoted, false)
    })
}

// py: expressions/builders.py::cast
/// Cast an expression to a data type.
///
/// Example:
///     >>> cast('x + 1', 'int').sql()
///     'CAST(x + 1 AS INT)'
///
/// Args:
///     expression: The expression to cast.
///     to: The datatype to cast to.
///     copy: Whether to copy the supplied expressions.
///     dialect: The target dialect. This is used to prevent a re-cast in the following scenario:
///         - The expression to be cast is already a exp.Cast expression
///         - The existing cast is to a type that is logically equivalent to new type
///
///         For example, if :expression='CAST(x as DATETIME)' and :to=Type.TIMESTAMP,
///         but in the target dialect DATETIME is mapped to TIMESTAMP, then we will NOT return `CAST(x (as DATETIME) as TIMESTAMP)`
///         and instead just return the original expression `CAST(x as DATETIME)`.
///
///         This is to prevent it being output as a double cast `CAST(x (as TIMESTAMP) as TIMESTAMP)` once the DATETIME -> TIMESTAMP
///         mapping is applied in the target dialect generator.
///
/// Returns:
///     The new Cast instance.
#[pyfunction]
#[pyo3(signature = (expression, to, copy=true, dialect=None))]
fn cast<'py>(
    expression: &Object<'py>,
    to: &Object<'py>,
    copy: bool,
    dialect: Option<&Object<'py>>,
) -> Built<'py> {
    let py = expression.py();
    let this = parse(expression, None, "", dialect, copy)?;
    let data_type = py.import("ferrosql.expressions")?.getattr("DataType")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("copy", copy)?;
    kwargs.set_item("dialect", dialect)?;
    let data_type = data_type.call_method("build", (to,), Some(&kwargs))?;
    let data_type = data_type.cast_into::<Node>()?;
    let target = resolve(dialect)?;
    let mapping = target.data.generator.flags().type_mapping;
    build(py, &[&this, &data_type], |ast, ids| {
        ast.cast(ids[0], &Value::Node(ids[1]), mapping, false)
    })
}

// py: expressions/builders.py::var
/// Build a SQL variable.
///
/// Example:
///     >>> repr(var('x'))
///     'Var(this=x)'
///
///     >>> repr(var(column('x', table='y')))
///     'Var(this=x)'
///
/// Args:
///     name: The name of the var or an expression who's name will become the var.
///
/// Returns:
///     The new variable node.
#[pyfunction]
#[pyo3(signature = (name))]
fn var<'py>(name: &Object<'py>) -> Built<'py> {
    let py = name.py();
    if !name.is_truthy()? {
        return Err(PyValueError::new_err("Cannot convert empty name into var."));
    }
    named(py, [Some(name)], |ast, [name]| ast.var(required(name)?))
}

// py: expressions/builders.py::null
#[pyfunction]
fn null(py: Python<'_>) -> Built<'_> {
    build(py, &[], |ast, _| Ok(ast.create(Kind::Null, [])))
}

#[pyfunction(name = "true")]
fn true_(py: Python<'_>) -> Built<'_> {
    build(py, &[], |ast, _| {
        Ok(ast.create(Kind::Boolean, [("this", true.into())]))
    })
}

#[pyfunction(name = "false")]
fn false_(py: Python<'_>) -> Built<'_> {
    build(py, &[], |ast, _| {
        Ok(ast.create(Kind::Boolean, [("this", false.into())]))
    })
}

fn set_operation<'py>(
    kind: Kind,
    first: Option<&Bound<'py, Node>>,
    expressions: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    let py = expressions.py();
    let mut options = Options::new(py, kwargs, true)?;
    let distinct = options.flag("distinct")?.unwrap_or(true);
    let copy = options.copy;
    // `copy` applies to the operands once, in the core
    options.copy = false;
    let mut found: Vec<_> = first.into_iter().cloned().collect();
    found.extend(options.parse_all(expressions, None, "")?);
    build(py, &found.iter().collect::<Vec<_>>(), |ast, ids| {
        ast.set_operation(kind, ids, distinct, copy)
    })
}

/// Initializes a syntax tree for the `UNION` operation.
///
/// Example:
///     >>> union("SELECT * FROM foo", "SELECT * FROM bla").sql()
///     'SELECT * FROM foo UNION SELECT * FROM bla'
///
/// Args:
///     expressions: the SQL code strings, corresponding to the `UNION`'s operands.
///         If `Expr` instances are passed, they will be used as-is.
///     distinct: set the DISTINCT flag if and only if this is true.
///     dialect: the dialect used to parse the input expression.
///     copy: whether to copy the expression.
///     opts: other options to use to parse the input expressions.
///
/// Returns:
///     The new Union instance.
#[pyfunction]
#[pyo3(signature = (*expressions, **kwargs))]
fn union<'py>(
    expressions: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    set_operation(Kind::Union, None, expressions, kwargs)
}

/// Initializes a syntax tree for the `INTERSECT` operation.
///
/// Example:
///     >>> intersect("SELECT * FROM foo", "SELECT * FROM bla").sql()
///     'SELECT * FROM foo INTERSECT SELECT * FROM bla'
///
/// Args:
///     expressions: the SQL code strings, corresponding to the `INTERSECT`'s operands.
///         If `Expr` instances are passed, they will be used as-is.
///     distinct: set the DISTINCT flag if and only if this is true.
///     dialect: the dialect used to parse the input expression.
///     copy: whether to copy the expression.
///     opts: other options to use to parse the input expressions.
///
/// Returns:
///     The new Intersect instance.
#[pyfunction]
#[pyo3(signature = (*expressions, **kwargs))]
fn intersect<'py>(
    expressions: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    set_operation(Kind::Intersect, None, expressions, kwargs)
}

/// Initializes a syntax tree for the `EXCEPT` operation.
///
/// Example:
///     >>> except_("SELECT * FROM foo", "SELECT * FROM bla").sql()
///     'SELECT * FROM foo EXCEPT SELECT * FROM bla'
///
/// Args:
///     expressions: the SQL code strings, corresponding to the `EXCEPT`'s operands.
///         If `Expr` instances are passed, they will be used as-is.
///     distinct: set the DISTINCT flag if and only if this is true.
///     dialect: the dialect used to parse the input expression.
///     copy: whether to copy the expression.
///     opts: other options to use to parse the input expressions.
///
/// Returns:
///     The new Except instance.
#[pyfunction]
#[pyo3(signature = (*expressions, **kwargs))]
fn except_<'py>(
    expressions: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> Built<'py> {
    set_operation(Kind::Except, None, expressions, kwargs)
}

/// A builder method of a query class, by its Python name.
#[pyfunction]
fn _query_method<'py>(
    node: &Bound<'py, Node>,
    name: &str,
    args: &Bound<'py, PyTuple>,
    kwargs: &Bound<'py, PyDict>,
) -> Built<'py> {
    let py = node.py();
    if let Some(built) = statements::method(node, name, args, kwargs)? {
        return Ok(built);
    }
    let operation = match name {
        "union" => Some(Kind::Union),
        "intersect" => Some(Kind::Intersect),
        "except_" => Some(Kind::Except),
        _ => None,
    };
    if let Some(kind) = operation {
        return set_operation(kind, Some(node), args, Some(kwargs));
    }
    let mut options = Options::new(py, Some(kwargs), true)?;
    let (append, copy) = (options.append, options.copy);
    let argument = |at: usize, key: &str, options: &mut Options<'py>| match args.get_item(at) {
        Ok(found) => Ok(Some(found)),
        Err(_) => options.take(key),
    };
    // The node kind and SQL prefix each string argument is parsed as
    let (into, prefix) = match name {
        "select" => (Some(Kind::Expr), ""),
        "from_" => (Some(Kind::From), "FROM"),
        "group_by" => (Some(Kind::Group), "GROUP BY"),
        "sort_by" => (Some(Kind::Sort), "SORT BY"),
        "cluster_by" => (Some(Kind::Cluster), "CLUSTER BY"),
        "order_by" => (Some(Kind::Order), "ORDER BY"),
        "limit" => (Some(Kind::Limit), "LIMIT"),
        "offset" => (Some(Kind::Offset), "OFFSET"),
        "where" | "having" | "qualify" => (Some(Kind::Condition), ""),
        "lateral" => (Some(Kind::Lateral), "LATERAL VIEW"),
        "window" => (Some(Kind::Window), ""),
        "distinct" => (None, ""),
        "join" => return join(node, args, options),
        "with_" => return with_(node, args, options),
        "subquery" => {
            let alias = argument(0, "alias", &mut options)?;
            let alias = Ident::new(alias.as_ref())?;
            let mut nodes = vec![node];
            if let Ident::Node(alias) = &alias {
                nodes.push(alias);
            }
            return build(py, &nodes, |ast, ids| {
                let mut rest = ids[1..].iter().copied();
                ast.subquery(ids[0], alias.name(&mut rest), copy)
            });
        }
        _ => return Err(PyNotImplementedError::new_err(format!("{name}()"))),
    };
    let is_condition = into == Some(Kind::Condition);
    // The one argument of these, by sqlglot's name for it
    let single = matches!(name, "from_" | "limit" | "offset");
    let named = match single && args.is_empty() {
        true => options.take("expression")?,
        false => None,
    };
    let args = match named {
        Some(found) => PyTuple::new(py, [found])?,
        None => args.clone(),
    };
    // Conditions drop empty strings too
    let args = match is_condition {
        true => {
            let kept = args
                .iter()
                .filter(|arg| !arg.is_none() && !arg.extract::<&str>().is_ok_and(str::is_empty));
            PyTuple::new(py, kept.collect::<Vec<_>>())?
        }
        false => args,
    };
    if args.is_empty() && is_condition {
        return Ok(node.clone());
    }
    // The parsed arguments are copies already, where `copy` asks for them
    options.keeps = !(is_condition || name == "distinct");
    let distinct = options.flag("distinct")?.unwrap_or(true);
    let found = options.parse_all(&args, into, prefix)?;
    let mut nodes = vec![node];
    nodes.extend(&found);
    build(py, &nodes, |ast, ids| {
        let (this, rest) = (ids[0], &ids[1..]);
        let first = || {
            let first = rest.first().copied();
            first.ok_or_else(|| ExprError::Invalid("SQL cannot be None".to_owned()))
        };
        match name {
            "select" => ast.query_select(this, rest, append, copy),
            "from_" => Ok(ast.from_(this, first()?, copy)),
            "group_by" => ast.group_by(this, Kind::Group, rest, append, copy),
            "sort_by" => ast.group_by(this, Kind::Sort, rest, append, copy),
            "cluster_by" => ast.group_by(this, Kind::Cluster, rest, append, copy),
            "order_by" => ast.order_by(this, rest, append, copy),
            "limit" => Ok(ast.limit(this, first()?, copy)),
            "offset" => Ok(ast.offset(this, first()?, copy)),
            "where" => ast.where_(this, rest, append, copy),
            "having" => ast.having(this, rest, append, copy),
            "qualify" => ast.qualify(this, rest, append, copy),
            "lateral" => Ok(ast.lateral(this, rest, append, copy)),
            "window" => Ok(ast.window(this, rest, append, copy)),
            _ => Ok(ast.distinct(this, rest, distinct, copy)),
        }
    })
}

/// Accepts one value or a list/tuple of values, as a Vec.
fn listed<'py>(value: Option<Object<'py>>) -> PyResult<Vec<Object<'py>>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    match value.cast::<PyList>().is_ok() || value.cast::<PyTuple>().is_ok() {
        true => value.try_iter()?.collect(),
        false => Ok(vec![value]),
    }
}

// py: expressions/query.py::Select.join
fn join<'py>(
    node: &Bound<'py, Node>,
    args: &Bound<'py, PyTuple>,
    mut options: Options<'py>,
) -> Built<'py> {
    let py = node.py();
    let expression = match args.get_item(0) {
        Ok(found) => found,
        Err(_) => options
            .take("expression")?
            .ok_or_else(|| PyTypeError::new_err("join() needs an expression"))?,
    };
    let (append, copy) = (options.append, options.copy);
    let on = listed(options.take("on")?)?;
    let using = listed(options.take("using")?)?;
    let join_type = options.take("join_type")?;
    let join_alias = options.take("join_alias")?;
    let expression = match options.take_in(&expression, Some(Kind::Join), "JOIN") {
        Err(error) if error.is_instance_of::<ParseError>(py) => {
            // Retry without the JOIN prefix, then as a plain expression
            match options.take_in(&expression, Some(Kind::Join), "") {
                Err(error) if error.is_instance_of::<ParseError>(py) => {
                    options.take_in(&expression, Some(Kind::Expr), "")?
                }
                found => found?,
            }
        }
        found => found?,
    };
    let join_type = join_type
        .filter(|found| found.is_truthy().unwrap_or(false))
        .map(|found| {
            let sql = PyString::new(py, &format!("FROM _ {found} JOIN _")).into_any();
            parse(&sql, None, "", options.dialect.as_ref(), false)
        })
        .transpose()?;
    let on = (!on.is_empty())
        .then(|| combine(&on, Kind::And, &options, true))
        .transpose()?;
    let using: PyResult<Vec<_>> = using
        .iter()
        .map(|using| options.take_in(using, Some(Kind::Identifier), ""))
        .collect();
    let using = using?;
    let join_alias = Ident::new(join_alias.as_ref())?;
    let mut nodes = vec![node, &expression];
    nodes.extend(join_type.iter());
    nodes.extend(on.iter());
    nodes.extend(&using);
    if let Ident::Node(alias) = &join_alias {
        nodes.push(alias);
    }
    build(py, &nodes, |ast, ids| {
        let mut rest = ids[2..].iter().copied();
        let join_type = join_type.as_ref().and_then(|_| rest.next());
        let join_type =
            join_type.and_then(|select| ast.walk(select, true).find(|&n| ast.is(n, Kind::Join)));
        let on: Vec<_> = on.iter().filter_map(|_| rest.next()).collect();
        let using: Vec<_> = using.iter().filter_map(|_| rest.next()).collect();
        let found = JoinOptions {
            on: &on,
            using: &using,
            join_type,
            join_alias: join_alias.name(&mut rest),
        };
        ast.join(ids[0], ids[1], found, append, copy)
    })
}

// py: expressions/query.py::Query.with_
fn with_<'py>(
    node: &Bound<'py, Node>,
    args: &Bound<'py, PyTuple>,
    mut options: Options<'py>,
) -> Built<'py> {
    let py = node.py();
    let mut argument = |at: usize, key: &str| match args.get_item(at) {
        Ok(found) => Ok(found),
        Err(_) => options
            .take(key)?
            .ok_or_else(|| PyTypeError::new_err(format!("with_() needs {key}"))),
    };
    let alias = argument(0, "alias")?;
    let as_ = argument(1, "as_")?;
    let (append, copy) = (options.append, options.copy);
    let flags = [
        options.flag("recursive")?,
        options.flag("materialized")?,
        options.flag("scalar")?,
    ];
    let alias = options.take_in(&alias, Some(Kind::TableAlias), "")?;
    let as_ = options.parse(&as_, None, "")?;
    build(py, &[node, &alias, &as_], |ast, ids| {
        ast.with_(ids[0], ids[1], ids[2], flags, append, copy)
    })
}

/// The operators and predicates that `Expr` builds from a value.
#[pyfunction]
#[pyo3(signature = (node, name, other, reverse=false))]
fn _binop<'py>(
    node: &Bound<'py, Node>,
    name: &str,
    other: &Object<'py>,
    reverse: bool,
) -> Built<'py> {
    let kind = Kind::from_name(name)
        .ok_or_else(|| PyValueError::new_err(format!("Unknown expression '{name}'")))?;
    let other = convert_value(other, false)?;
    build(node.py(), &[node, &other], |ast, ids| {
        let other = Convert::Node(ids[1]);
        Ok(match kind {
            Kind::Is => ast.is_(ids[0], &other),
            _ => ast.binop(ids[0], kind, &other, reverse),
        })
    })
}

#[pyfunction]
#[pyo3(signature = (node, typed=false, safe=false, other=None))]
fn _div<'py>(
    node: &Bound<'py, Node>,
    typed: bool,
    safe: bool,
    other: Option<&Object<'py>>,
) -> Built<'py> {
    let py = node.py();
    let other = match other {
        Some(other) => convert_value(other, false)?,
        None => null(py)?,
    };
    build(py, &[node, &other], |ast, ids| {
        Ok(ast.div(ids[0], &Convert::Node(ids[1]), typed, safe))
    })
}

/// `asc`, `desc`, `-x` and `~x`.
#[pyfunction]
#[pyo3(signature = (node, name, nulls_first=false))]
fn _unary<'py>(node: &Bound<'py, Node>, name: &str, nulls_first: bool) -> Built<'py> {
    build(node.py(), &[node], |ast, ids| {
        Ok(match name {
            "asc" => ast.asc(ids[0], nulls_first),
            "desc" => ast.desc(ids[0], nulls_first),
            "neg" => ast.neg(ids[0]),
            _ => ast.not_(ids[0], true),
        })
    })
}

#[pyfunction]
fn _getitem<'py>(node: &Bound<'py, Node>, other: &Object<'py>) -> Built<'py> {
    let others = listed(Some(other.clone()))?;
    let others: PyResult<Vec<_>> = others
        .iter()
        .map(|other| convert_value(other, true))
        .collect();
    let others = others?;
    let mut nodes = vec![node];
    nodes.extend(&others);
    build(node.py(), &nodes, |ast, ids| {
        let others: Vec<_> = ids[1..].iter().map(|&id| Convert::Node(id)).collect();
        Ok(ast.getitem(ids[0], &others))
    })
}

#[pyfunction]
#[pyo3(signature = (node, low, high, copy=true, symmetric=None))]
fn _between<'py>(
    node: &Bound<'py, Node>,
    low: &Object<'py>,
    high: &Object<'py>,
    copy: bool,
    symmetric: Option<bool>,
) -> Built<'py> {
    let (low, high) = (convert_value(low, copy)?, convert_value(high, copy)?);
    build(node.py(), &[node, &low, &high], |ast, ids| {
        let (low, high) = (Convert::Node(ids[1]), Convert::Node(ids[2]));
        let between = ast.between(ids[0], &low, &high, false, symmetric);
        if copy {
            let this = ast.copy(ids[0]);
            ast.set(between, "this", this);
        }
        Ok(between)
    })
}

// py: expressions/core.py::Expression.isin
#[pyfunction]
#[pyo3(signature = (node, args, kwargs))]
fn _isin<'py>(
    node: &Bound<'py, Node>,
    args: &Bound<'py, PyTuple>,
    kwargs: &Bound<'py, PyDict>,
) -> Built<'py> {
    let py = node.py();
    let mut options = Options::new(py, Some(kwargs), true)?;
    let copy = options.copy;
    let query = options.take("query")?;
    let query = query
        .filter(|query| query.is_truthy().unwrap_or(false))
        .map(|query| options.parse(&query, None, ""))
        .transpose()?;
    let unnest = listed(options.take("unnest")?)?;
    let unnest: PyResult<Vec<_>> = unnest
        .iter()
        .map(|unnest| parse(unnest, None, "", options.dialect.as_ref(), false))
        .collect();
    let unnest = unnest?;
    let values: PyResult<Vec<_>> = args
        .iter()
        .map(|value| convert_value(&value, copy))
        .collect();
    let values = values?;
    let mut nodes = vec![node];
    nodes.extend(&values);
    nodes.extend(&unnest);
    nodes.extend(&query);
    build(py, &nodes, |ast, ids| {
        let (values, rest) = ids[1..].split_at(values.len());
        let (unnest, query) = rest.split_at(unnest.len());
        let values: Vec<_> = values.iter().map(|&id| Convert::Node(id)).collect();
        let query = query.first().copied();
        let this = match copy {
            true => ast.copy(ids[0]),
            false => ids[0],
        };
        // The query and the values are copies already
        let found = ast.isin(this, &values, query, unnest, false)?;
        Ok(found)
    })
}

/// `selects` and `named_selects` of a query.
#[pyfunction]
fn _selects<'py>(node: &Bound<'py, Node>) -> PyResult<Vec<Bound<'py, Node>>> {
    let found = handle(node)?.with(&[], |tree, id, _| {
        let found = tree.ast.selects(id)?;
        let found = found.into_iter().map(|id| tree.handle(id));
        Ok(found.collect::<Vec<_>>())
    });
    super::wrap_all(node.py(), &found.map_err(expr_error)?)
}

#[pyfunction]
fn _ctes<'py>(node: &Bound<'py, Node>) -> PyResult<Vec<Bound<'py, Node>>> {
    super::related(node, |ast, id| {
        ast.ctes(id).iter().filter_map(Value::as_node).collect()
    })
}

#[pyfunction]
fn _named_selects(node: &Bound<'_, Node>) -> PyResult<Vec<String>> {
    let found = handle(node)?.with(&[], |tree, id, _| tree.ast.named_selects(id));
    found.map_err(expr_error)
}

// py: expressions/core.py::IntervalOp.interval
#[pyfunction]
fn _interval<'py>(node: &Bound<'py, Node>) -> Built<'py> {
    let found = handle(node)?.with(&[], |tree, id, _| {
        let new = tree.ast.interval(id);
        tree.handle(new)
    });
    wrap(node.py(), &found)
}

// py: expressions/builders.py::replace_children
/// `fun` sees the children in order, before any of them is replaced.
#[pyfunction]
#[pyo3(signature = (expression, fun, *args, **kwargs))]
fn replace_children<'py>(
    expression: &Bound<'py, Node>,
    fun: &Object<'py>,
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<()> {
    let py = expression.py();
    let children: Vec<_> = handle(expression)?.with(&[], |tree, id, _| {
        let found: Vec<_> = tree.ast.iter_expressions(id).collect();
        found.into_iter().map(|child| tree.handle(child)).collect()
    });
    let mut handles = Vec::new();
    let mut found = Vec::new();
    for child in children {
        let mut arguments = vec![wrap(py, &child)?.into_any()];
        arguments.extend(args.iter());
        let new = fun.call(PyTuple::new(py, arguments)?, kwargs)?;
        // Other iterables, not strings or nodes, are collected into a list
        let new = match new.cast::<PyString>().is_err() && new.cast::<Node>().is_err() {
            true if !new.is_none() => {
                PyList::new(py, new.try_iter()?.collect::<PyResult<Vec<_>>>()?)?.into_any()
            }
            _ => new,
        };
        found.push(input(&new, Space::Args, &mut handles)?);
    }
    handle(expression)?.with(&handles, |tree, id, ids| {
        let mut found = found.into_iter().map(|new| new.resolve(ids));
        tree.ast
            // a child that `fun` added meanwhile stays
            .replace_children(id, |_, child| found.next().unwrap_or(Value::Node(child)));
    });
    Ok(())
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    statements::register(module)?;
    macro_rules! add {
        ($($function:ident),*) => {
            $(module.add_function(wrap_pyfunction!($function, module)?)?;)*
        };
    }
    add!(
        _interval,
        replace_children,
        _parts,
        _dot_build,
        func,
        maybe_parse,
        convert,
        to_identifier,
        column,
        table_,
        to_table,
        to_column,
        parse_identifier,
        and_,
        or_,
        xor,
        condition,
        not_,
        paren,
        alias_,
        cast,
        var,
        null,
        true_,
        false_,
        union,
        intersect,
        except_,
        _query_method,
        _binop,
        _div,
        _unary,
        _getitem,
        _between,
        _isin,
        _selects,
        _named_selects,
        _ctes
    );
    Ok(())
}
