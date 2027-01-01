//! Dialect resolution and the parse, transpile and generate entry points over `ferrosql-core`.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

use ferrosql_core::ast::{Ast, Kind, NodeId};
use ferrosql_core::compact;
use ferrosql_core::dialects::{Dialect, Identify, Setting, single_statement, split_spec};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::helper::suggest_closest_match_and_fail;
use ferrosql_core::log::Source;
use ferrosql_core::optimizer::schema::MappingSchema;
use ferrosql_core::parser::ParserOptions;
use ferrosql_core::parser::schema::{Target, parse_typed};
use ferrosql_core::serde::class_name;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple, PyType};

use crate::code;
use crate::errors::{self, level, to_py};
use crate::expressions::overrides;
use crate::expressions::{with_schema, wrap_compact_root, wrap_fresh_root, wrap_roots};

/// `ferrosql.dialects`; `import` takes longer than writing a short query.
pub(crate) fn dialects(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    static MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();
    let import = || Ok::<_, PyErr>(py.import("ferrosql.dialects")?.unbind());
    Ok(MODULE.get_or_try_init(py, import)?.bind(py))
}

/// A name that Python's registry holds another class for, as that class's instance.
// py: dialects/dialect.py::Dialect.get_or_raise
pub fn named<'py>(dialect: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    if dialect.cast::<PyString>().is_err() || !dialect.is_truthy()? {
        return Ok(dialect.clone());
    }
    let py = dialect.py();
    let found = dialects(py)?.call_method1(intern!(py, "_registered"), (dialect,))?;
    Ok(if found.is_none() {
        dialect.clone()
    } else {
        found
    })
}

/// Set once a name of the core may mean something else: Python changed a built in class or
/// registered a dialect under such a name. A custom dialect of its own name costs the others nothing.
static CUSTOM_DIALECTS: AtomicBool = AtomicBool::new(false);

pub(crate) fn has_custom_dialects() -> bool {
    CUSTOM_DIALECTS.load(Ordering::Acquire)
}

/// `name` is the one a dialect was registered under; `None` for a change of a built in class.
#[pyfunction]
#[pyo3(signature = (name=None))]
fn _mark_custom_dialect(name: Option<&str>) {
    if name.is_none_or(|name| Dialect::get_or_raise(name).is_ok()) {
        CUSTOM_DIALECTS.store(true, Ordering::Release);
    }
}

pub fn resolve(dialect: Option<&Bound<'_, PyAny>>) -> PyResult<Dialect> {
    let dialect = dialect.filter(|dialect| dialect.is_truthy().unwrap_or(true));
    let custom = CUSTOM_DIALECTS.load(Ordering::Acquire);
    let Some(dialect) = dialect else {
        let mut found = Dialect::get_or_raise("").map_err(|error| to_py_attached(&error))?;
        if custom {
            overrides::attach(&mut found, None)?;
        }
        return Ok(found);
    };
    // Skip the Python `_registered` call when only stock built-in dialects exist.
    if !custom && let Ok(name) = dialect.cast::<PyString>() {
        let spec = name.to_cow()?;
        if let Ok(found) = Dialect::get_or_raise(&spec) {
            return Ok(found);
        }
    }
    let dialect = named(dialect)?;
    let spec = match dialect.cast::<PyString>() {
        Ok(name) => name.to_cow()?.into_owned(),
        Err(_) => match dialect.getattr(intern!(dialect.py(), "_spec")) {
            Ok(spec) => spec.extract()?,
            Err(_) => {
                let message = format!(
                    "Invalid dialect type for '{dialect}': '{}'.",
                    dialect.get_type().repr()?
                );
                return Err(PyValueError::new_err(message));
            }
        },
    };
    let mut found = Dialect::get_or_raise(&spec).map_err(|error| to_py_attached(&error))?;
    overrides::attach(&mut found, Some(&dialect))?;
    Ok(found)
}

pub fn to_py_attached(error: &SqlglotError) -> PyErr {
    Python::attach(|py| to_py(py, error))
}

fn unexpected(key: &str) -> PyErr {
    PyTypeError::new_err(format!("got an unexpected keyword argument '{key}'"))
}

pub fn parser_options(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<ParserOptions> {
    let mut options = ParserOptions::default();
    let Some(kwargs) = kwargs.filter(|d| !d.is_empty()) else {
        return Ok(options);
    };
    for (key, value) in kwargs {
        let key_cow = match key.cast::<PyString>() {
            Ok(s) => s.to_cow()?,
            Err(_) => std::borrow::Cow::Owned(key.extract::<String>()?),
        };
        if value.is_none() {
            continue;
        }
        match key_cow.as_ref() {
            "error_level" => options.error_level = level(&value)?,
            "error_message_context" => options.error_message_context = value.extract()?,
            "max_errors" => options.max_errors = value.extract()?,
            "max_nodes" => options.max_nodes = value.extract()?,
            // Read by `typed`
            "schema" => {}
            other => return Err(unexpected(other)),
        }
    }
    Ok(options)
}

pub fn generator_options(
    py: Python<'_>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<GeneratorOptions> {
    // The package-level `pretty` default, which the call may override.
    let mut options = GeneratorOptions::default();
    static PACKAGE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();
    options.pretty = PACKAGE
        .get_or_try_init(py, || Ok::<_, PyErr>(py.import("ferrosql")?.unbind()))?
        .bind(py)
        .dict()
        .get_item(intern!(py, "pretty"))?
        .is_some_and(|v| v.is_truthy().unwrap_or(false));
    let Some(kwargs) = kwargs.filter(|d| !d.is_empty()) else {
        return Ok(options);
    };
    for (key, value) in kwargs {
        let key_cow = match key.cast::<PyString>() {
            Ok(s) => s.to_cow()?,
            Err(_) => std::borrow::Cow::Owned(key.extract::<String>()?),
        };
        if value.is_none() {
            continue;
        }
        match key_cow.as_ref() {
            "pretty" => options.pretty = value.is_truthy()?,
            "identify" => {
                options.identify = if let Ok(mode) = value.cast::<PyString>() {
                    let mode = mode.to_cow()?;
                    match mode.as_ref() {
                        "safe" => Identify::Safe,
                        "unsafe" => Identify::Unsafe,
                        "" => Identify::Never,
                        other => {
                            let message = format!("Unexpected argument for identify: '{other}'");
                            return Err(PyValueError::new_err(message));
                        }
                    }
                } else if value.is_truthy()? {
                    Identify::Always
                } else {
                    Identify::Never
                };
            }
            "normalize" => options.normalize = value.is_truthy()?,
            "pad" => options.pad = value.extract()?,
            "indent" => options.indent = value.extract()?,
            "normalize_functions" => {
                options.normalize_functions = Some(if let Ok(case) = value.cast::<PyString>() {
                    case.to_cow()?.into_owned()
                } else if value.is_truthy()? {
                    "upper".to_owned()
                } else {
                    String::new()
                });
            }
            "unsupported_level" => options.unsupported_level = level(&value)?,
            "max_unsupported" => options.max_unsupported = value.extract()?,
            "leading_comma" => options.leading_comma = value.is_truthy()?,
            "max_text_width" => options.max_text_width = value.extract()?,
            "comments" => options.comments = value.is_truthy()?,
            other => return Err(unexpected(other)),
        }
    }
    Ok(options)
}

/// Forwards the core's log records to Python logging, once no tree is locked.
pub fn emit_logs(py: Python<'_>) -> PyResult<()> {
    let records = ferrosql_core::log::take();
    if records.is_empty() {
        return Ok(());
    }
    let package = py.import("ferrosql")?;
    for (source, message) in records {
        let (module, method) = match source {
            Source::ScopeWarning(kind) => {
                let scope = package.getattr("optimizer")?.getattr("scope")?;
                let logger = scope.getattr("logger")?;
                let class = format!("<class '{}'>", class_name(kind, None));
                let template = "Cannot traverse scope %s with type '%s'";
                logger.call_method1("warning", (template, message, class))?;
                continue;
            }
            Source::ParserWarning => ("parser", "warning"),
            Source::ParserError => ("parser", "error"),
            Source::GeneratorWarning => ("generator", "warning"),
            Source::BuilderInfo => ("generator", "info"),
        };
        let logger = package.getattr(module)?.getattr("logger")?;
        logger.call_method1(method, (message,))?;
    }
    Ok(())
}

/// `ferrosql.parser` and `ferrosql.generator`, which hold the loggers.
fn install_loggers(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let logger = py.import("logging")?;
    let logger = logger.call_method1("getLogger", ("sqlglot",))?;
    let modules = py.import("sys")?.getattr("modules")?;
    for name in ["parser", "generator"] {
        let full = format!("ferrosql.{name}");
        let module = PyModule::new(py, &full)?;
        module.add("logger", &logger)?;
        modules.set_item(&full, &module)?;
        parent.add(name, module)?;
    }
    Ok(())
}

const DETACH_THRESHOLD: usize = 4096;

/// Runs `fun` with the GIL released, unless the dialect may call back into Python.
pub fn unlocked<T: Send>(py: Python<'_>, dialect: &Dialect, fun: impl FnOnce() -> T + Send) -> T {
    unlocked_for(py, dialect, DETACH_THRESHOLD, fun)
}

/// Like [`unlocked`], skipping GIL detach/reattach on short SQL where the bounce dominates.
pub fn unlocked_for<T: Send>(
    py: Python<'_>,
    dialect: &Dialect,
    len: usize,
    fun: impl FnOnce() -> T + Send,
) -> T {
    if dialect.user.is_none() && len >= DETACH_THRESHOLD {
        py.detach(fun)
    } else {
        fun()
    }
}

type Parsed = (Ast, Vec<Option<NodeId>>);

fn parsed(
    py: Python<'_>,
    sql: &str,
    dialect: &Dialect,
    into: Option<&Bound<'_, PyAny>>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Parsed> {
    let options = parser_options(kwargs)?;
    let schema = match kwargs.and_then(|kwargs| kwargs.get_item("schema").transpose()) {
        Some(schema) => Some(schema?).filter(|schema| !schema.is_none()),
        None => None,
    };
    let Some(into) = into.filter(|into| !into.is_none()) else {
        let target = Target::Statements;
        return typed(py, sql, dialect, options, target, schema.as_ref());
    };
    let tuple = into.cast::<PyTuple>().is_ok();
    let kinds: Vec<Kind>;
    let target = match tuple || into.cast::<PyList>().is_ok() {
        true => {
            let classes = into.try_iter()?;
            kinds = classes
                .map(|class| kind_of(&class?))
                .collect::<PyResult<_>>()?;
            Target::Any(&kinds, tuple)
        }
        false => Target::One(kind_of(into)?),
    };
    typed(py, sql, dialect, options, target, schema.as_ref())
}

/// The core's `parse_typed`, holding a Python `schema` (a dict or a `Schema`) for the whole call.
fn typed(
    py: Python<'_>,
    sql: &str,
    dialect: &Dialect,
    options: ParserOptions,
    target: Target<'_>,
    schema: Option<&Bound<'_, PyAny>>,
) -> PyResult<Parsed> {
    let _pending = dialect
        .user
        .is_some()
        .then(crate::expressions::overrides::PendingGuard::enter);
    let parse = |schema: Option<&mut MappingSchema>| {
        unlocked_for(py, dialect, sql.len(), || {
            parse_typed(dialect, sql, options, target, schema)
        })
    };
    let result = match schema {
        None => Ok(parse(None)),
        Some(schema) => {
            // An override may use the schema object while the parser runs
            let calls_back = dialect.user.is_some();
            with_schema(&ensured(schema, dialect)?, calls_back, |schema| {
                Ok(parse(Some(schema)))
            })
        }
    };
    emit_logs(py)?;
    result?.map_err(|error| to_py(py, &error))
}

fn ensured<'py>(schema: &Bound<'py, PyAny>, dialect: &Dialect) -> PyResult<Bound<'py, PyAny>> {
    let py = schema.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("dialect", dialect.data.name)?;
    let found = py.import("ferrosql.schema")?;
    found.call_method("ensure_schema", (schema,), Some(&kwargs))
}

/// The kind named by an `into` argument: a class or a class name.
fn kind_of(into: &Bound<'_, PyAny>) -> PyResult<Kind> {
    let name: String = match into.cast::<PyType>() {
        Ok(class) => class.name()?.to_string(),
        Err(_) => into.extract()?,
    };
    Kind::from_name(&name)
        .ok_or_else(|| PyTypeError::new_err(format!("No parser registered for {name}")))
}

/// `Dialect.parse` and, with `into`, `Dialect.parse_into`.
#[pyfunction]
#[pyo3(signature = (sql, dialect=None, into=None, **opts))]
fn _parse<'py>(
    py: Python<'py>,
    sql: &str,
    dialect: Option<&Bound<'py, PyAny>>,
    into: Option<&Bound<'py, PyAny>>,
    opts: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyList>> {
    let (ast, roots) = parsed(py, sql, &resolve(dialect)?, into, opts)?;
    if let [Some(root)] = roots.as_slice() {
        let node = wrap_fresh_root(py, ast, *root)?;
        return PyList::new(py, [node]);
    }
    PyList::new(py, wrap_roots(py, ast, &roots)?)
}

// py: __init__.py::parse
#[pyfunction]
#[pyo3(signature = (sql, read=None, dialect=None, **opts))]
fn parse<'py>(
    py: Python<'py>,
    sql: &str,
    read: Option<&Bound<'py, PyAny>>,
    dialect: Option<&Bound<'py, PyAny>>,
    opts: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyList>> {
    _parse(py, sql, either(read, dialect)?, None, opts)
}

pub(crate) fn either<'a, 'py>(
    first: Option<&'a Bound<'py, PyAny>>,
    second: Option<&'a Bound<'py, PyAny>>,
) -> PyResult<Option<&'a Bound<'py, PyAny>>> {
    match first {
        Some(found) if found.is_truthy()? => Ok(first),
        _ => Ok(second),
    }
}

// py: __init__.py::parse_one
/// Parses one SQL string into a syntax tree. Several statements give a `Block` of them.
///
/// Args:
///     sql: the SQL to parse.
///     read: the dialect of `sql`, such as "databricks", "duckdb" or "tsql".
///     dialect: alias for `read`.
///     into: the expression class, or its name, to parse into.
///     schema: source tables and their column types, to infer types with.
///     **opts: parser options: `error_level`, `error_message_context`, `max_errors`, `max_nodes`.
///
/// Raises:
///     ParseError: the SQL does not parse; `errors` has the line and column.
///     TokenError: the SQL does not tokenize.
#[pyfunction]
#[pyo3(signature = (sql, read=None, dialect=None, into=None, **opts))]
pub fn parse_one<'py>(
    py: Python<'py>,
    sql: &str,
    read: Option<&Bound<'py, PyAny>>,
    dialect: Option<&Bound<'py, PyAny>>,
    into: Option<&Bound<'py, PyAny>>,
    opts: Option<&Bound<'py, PyDict>>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let dialect = resolve(either(read, dialect)?)?;
    if into.is_none()
        && !has_custom_dialects()
        && opts.is_none_or(|d| d.is_empty())
        && let Some(tree) = compact::parse_tree(sql, &dialect, &ParserOptions::default())
    {
        return Ok(Some(wrap_compact_root(py, tree)?.into_any()));
    }
    let found = single_statement(sql, parsed(py, sql, &dialect, into, opts)?);
    let (ast, root) = found.map_err(|error| to_py(py, &error))?;
    let node = wrap_fresh_root(py, ast, root)?;
    Ok(Some(node.into_any()))
}

/// The dialects and parser options of a `transpile` call; `write` is resolved first.
pub fn transpile_settings(
    read: Option<&Bound<'_, PyAny>>,
    write: Option<&Bound<'_, PyAny>>,
    identity: bool,
    error_level: Option<&Bound<'_, PyAny>>,
) -> PyResult<(Dialect, Dialect, ParserOptions)> {
    let mut parser = ParserOptions::default();
    if let Some(found) = error_level {
        parser.error_level = level(found)?;
    }
    let write_arg = match identity {
        // Only None falls back to `read`: `""` names the base dialect
        true => write.filter(|found| !found.is_none()),
        false => write,
    };
    if identity && write_arg.is_none() {
        let resolved = resolve(read)?;
        return Ok((resolved.clone(), resolved, parser));
    }
    let write = resolve(write_arg)?;
    Ok((resolve(read)?, write, parser))
}

// py: __init__.py::transpile
/// Parses SQL in one dialect and writes it in another, one string per statement.
///
/// Args:
///     sql: the SQL to transpile.
///     read: the dialect of `sql`, such as "databricks", "duckdb" or "tsql".
///     write: the dialect to write; `read` if left out and `identity` is true.
///     identity: whether `write` defaults to `read`.
///     error_level: how to treat parse errors.
///     schema: source tables and their column types, to infer types with.
///     **opts: generator options, such as `pretty`, `identify` or `unsupported_level`.
///
/// Raises:
///     ParseError: the SQL does not parse; `errors` has the line and column.
///     TokenError: the SQL does not tokenize.
///     UnsupportedError: with `unsupported_level=ErrorLevel.RAISE`, `write` lacks a construct.
#[pyfunction]
#[pyo3(signature = (sql, read=None, write=None, identity=true, error_level=None, **opts))]
fn transpile(
    py: Python<'_>,
    sql: &str,
    read: Option<&Bound<'_, PyAny>>,
    write: Option<&Bound<'_, PyAny>>,
    identity: bool,
    error_level: Option<&Bound<'_, PyAny>>,
    opts: Option<&Bound<'_, PyDict>>,
) -> PyResult<Vec<String>> {
    let (read, write, parser) = transpile_settings(read, write, identity, error_level)?;
    let _pending = (read.user.is_some() || write.user.is_some())
        .then(crate::expressions::overrides::PendingGuard::enter);
    // `schema` is for the parser, the other options for the generator
    let (mut schema, mut copied) = (None, None);
    if let Some(opts) = opts
        && !opts.is_empty()
        && opts.contains(intern!(py, "schema"))?
    {
        let copy = opts.copy()?;
        if let Some(found) = copy.get_item(intern!(py, "schema"))? {
            copy.del_item(intern!(py, "schema"))?;
            schema = Some(found).filter(|schema| !schema.is_none());
        }
        copied = Some(copy);
    }
    let options = generator_options(py, copied.as_ref().or(opts));
    if let (Ok(options), None) = (&options, &schema)
        && let Some(found) = unlocked_for(py, &write, sql.len(), || {
            compact::transpile(sql, &read, &write, &parser, options)
        })
    {
        emit_logs(py)?;
        return Ok(found);
    }
    let target = Target::Statements;
    let (mut ast, statements) = typed(py, sql, &read, parser, target, schema.as_ref())?;
    let options = options?;
    let sqls = unlocked_for(py, &write, sql.len(), || {
        write.generate_all(&mut ast, &statements, &options)
    });
    emit_logs(py)?;
    sqls.map_err(|error| to_py(py, &error))
}

/// `(sqlglot name, class name)` of every dialect.
#[pyfunction]
fn _dialects() -> Vec<(&'static str, &'static str)> {
    let dialects = ferrosql_core::dialects::DIALECTS.iter();
    dialects.map(|data| (data.name, data.class_name)).collect()
}

/// `(version, normalization_strategy)` of a dialect string, checking it.
#[pyfunction]
fn _split_spec<'py>(py: Python<'py>, spec: &str) -> PyResult<(String, Bound<'py, PyDict>)> {
    let (name, settings) = split_spec(spec);
    Ok((name.to_owned(), settings_dict(py, &settings)?))
}

fn settings_dict<'py>(
    py: Python<'py>,
    settings: &[(String, Setting)],
) -> PyResult<Bound<'py, PyDict>> {
    let found = PyDict::new(py);
    for (key, value) in settings {
        match value {
            Setting::None => found.set_item(key, py.None())?,
            Setting::Bool(value) => found.set_item(key, value)?,
            Setting::Str(value) => found.set_item(key, value)?,
        }
    }
    Ok(found)
}

type Settings<'py> = (String, (i64, i64, i64), String, Bound<'py, PyDict>);

/// What `Dialect(**kwargs)` holds: the spec that hands it to the core, its version, its
/// strategy and its other settings.
#[pyfunction]
fn _settings<'py>(
    py: Python<'py>,
    base: &str,
    kwargs: &Bound<'py, PyDict>,
    supported: BTreeSet<String>,
) -> PyResult<Settings<'py>> {
    let mut settings = Vec::new();
    for (key, value) in kwargs {
        let value = if value.is_none() {
            Setting::None
        } else if let Ok(value) = value.cast::<PyBool>() {
            Setting::Bool(value.is_true())
        } else if let Ok(value) = value.cast::<PyString>() {
            Setting::Str(value.to_cow()?.into_owned())
        } else {
            Setting::Str(value.str()?.to_cow()?.into_owned())
        };
        settings.push((key.extract::<String>()?, value));
    }
    let core = Dialect::get_or_raise(base).map_err(|error| to_py(py, &error))?;
    // The core is not told what only a user's subclass knows
    let spec = settings
        .iter()
        .filter(|(key, value)| {
            core.supported_settings.contains(&key.as_str()) && *value != Setting::None
        })
        .fold(base.to_owned(), |spec, (key, value)| {
            format!("{spec}, {key}={value}")
        });
    let dialect = core
        .with_settings(settings, &Vec::from_iter(supported))
        .map_err(|error| to_py(py, &error))?;
    let strategy = format!("{:?}", dialect.normalization_strategy);
    let others = settings_dict(py, &dialect.settings)?;
    Ok((spec, dialect.version, strategy, others))
}

#[pyfunction]
fn _unknown_dialect(name: &str, names: Vec<String>) -> PyResult<()> {
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let Err(error) = suggest_closest_match_and_fail("dialect", name, &names);
    Err(PyValueError::new_err(error.to_string()))
}

/// Adds `ferrosql.dialects`, after the functions it calls.
fn install_dialects(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let module = PyModule::new(py, "ferrosql.dialects")?;
    for name in [
        "_parse",
        "_dialects",
        "_fast_tokenize",
        "_mark_custom_dialect",
        "_settings",
        "_split_spec",
        "_unknown_dialect",
        "_tokenizer_attribute",
        "expressions",
    ] {
        module.add(name, parent.getattr(name)?)?;
    }
    code::run(py, code::python_file!("sqlglot_names"), &module.dict())?;
    module.add("_BaseTokenizer", parent.getattr("Tokenizer")?)?;
    code::run(py, code::python_file!("dialects"), &module.dict())?;
    let modules = py.import("sys")?.getattr("modules")?;
    modules.set_item("ferrosql.dialects", &module)?;
    parent.add("Dialect", module.getattr("Dialect")?)?;
    // Over the Rust class, which `_BaseTokenizer` keeps
    parent.add("Tokenizer", module.getattr("Tokenizer")?)?;
    parent.add("Dialects", module.getattr("Dialects")?)?;
    parent.add("dialects", module)
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    errors::register(module)?;
    macro_rules! add {
        ($($fun:path),* $(,)?) => {
            $(module.add_function(wrap_pyfunction!($fun, module)?)?;)*
        };
    }
    add!(
        _parse,
        parse,
        parse_one,
        transpile,
        _dialects,
        _mark_custom_dialect,
        _settings,
        _split_spec,
        _unknown_dialect,
        crate::tokens::tokenize,
        crate::tokens::_fast_tokenize,
        crate::tokens::_tokenizer_attribute,
    );
    module.add("pretty", false)?;
    install_loggers(module)?;
    install_dialects(module)
}
