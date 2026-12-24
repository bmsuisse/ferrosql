//! `parse`, `parse_one`, `transpile` and `generate` over `ferrosql-core`. A dialect is a name (with
//! settings), or a class or instance of `ferrosql.dialects`, which holds that string in `_spec`.

use std::collections::BTreeSet;
use std::ffi::CString;

use ferrosql_core::ast::{Ast, Kind, NodeId, Value};
use ferrosql_core::dialects::{Dialect, Identify, Setting, split_spec};
use ferrosql_core::errors::{ParseError as CoreParseError, SqlglotError};
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::log::Source;
use ferrosql_core::parser::ParserOptions;
use pyo3::exceptions::{PyNotImplementedError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple, PyType};

use crate::errors::{self, ErrorLevel, ParseError, to_py};
use crate::expressions::overrides;
use crate::expressions::wrap_roots;

pub fn resolve(dialect: Option<&Bound<'_, PyAny>>) -> PyResult<Dialect> {
    let spec = match dialect.filter(|dialect| !dialect.is_none()) {
        None => String::new(),
        Some(found) => match found.cast::<PyString>() {
            Ok(name) => name.to_cow()?.into_owned(),
            Err(_) => match found.getattr("_spec") {
                Ok(spec) => spec.extract()?,
                Err(_) => {
                    let message = format!(
                        "Invalid dialect type for '{found}': '{}'.",
                        found.get_type().repr()?
                    );
                    return Err(PyValueError::new_err(message));
                }
            },
        },
    };
    let mut found = Dialect::get_or_raise(&spec).map_err(|error| to_py_attached(&error))?;
    overrides::attach(&mut found, dialect)?;
    Ok(found)
}

fn to_py_attached(error: &SqlglotError) -> PyErr {
    Python::attach(|py| to_py(py, error))
}

fn level(value: &Bound<'_, PyAny>) -> PyResult<ferrosql_core::errors::ErrorLevel> {
    Ok(value.extract::<ErrorLevel>()?.into())
}

fn unexpected(key: &str) -> PyErr {
    PyTypeError::new_err(format!("got an unexpected keyword argument '{key}'"))
}

/// The keyword arguments of `Parser.__init__`.
fn parser_options(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<ParserOptions> {
    let mut options = ParserOptions::default();
    for (key, value) in kwargs.into_iter().flatten() {
        let key: String = key.extract()?;
        if value.is_none() {
            continue;
        }
        match key.as_str() {
            "error_level" => options.error_level = level(&value)?,
            "error_message_context" => options.error_message_context = value.extract()?,
            "max_errors" => options.max_errors = value.extract()?,
            "max_nodes" => options.max_nodes = value.extract()?,
            "schema" => return Err(PyNotImplementedError::new_err("parsing with a schema")),
            _ => return Err(unexpected(&key)),
        }
    }
    Ok(options)
}

/// The keyword arguments of `Generator.__init__`.
pub fn generator_options(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<GeneratorOptions> {
    let mut options = GeneratorOptions::default();
    for (key, value) in kwargs.into_iter().flatten() {
        let key: String = key.extract()?;
        if value.is_none() {
            continue;
        }
        match key.as_str() {
            "pretty" => options.pretty = value.is_truthy()?,
            "identify" => {
                options.identify = match value.extract::<String>() {
                    Ok(mode) if mode == "safe" => Identify::Safe,
                    Ok(mode) if mode == "unsafe" => Identify::Unsafe,
                    _ if value.is_truthy()? => Identify::Always,
                    _ => Identify::Never,
                }
            }
            "normalize" => options.normalize = value.is_truthy()?,
            "pad" => options.pad = value.extract()?,
            "indent" => options.indent = value.extract()?,
            "normalize_functions" => {
                options.normalize_functions = Some(match value.extract::<String>() {
                    Ok(case) => case,
                    Err(_) if value.is_truthy()? => "upper".to_owned(),
                    Err(_) => String::new(),
                })
            }
            "unsupported_level" => options.unsupported_level = level(&value)?,
            "max_unsupported" => options.max_unsupported = value.extract()?,
            "leading_comma" => options.leading_comma = value.is_truthy()?,
            "max_text_width" => options.max_text_width = value.extract()?,
            "comments" => options.comments = value.is_truthy()?,
            _ => return Err(unexpected(&key)),
        }
    }
    Ok(options)
}

/// Hands what the core logged to `ferrosql.parser.logger` and `ferrosql.generator.logger`, once no
/// tree is locked.
pub fn emit_logs(py: Python<'_>) -> PyResult<()> {
    let records = ferrosql_core::log::take();
    if records.is_empty() {
        return Ok(());
    }
    let package = py.import("ferrosql")?;
    for (source, message) in records {
        let (module, method) = match source {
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
    let namespace = py.import("types")?.getattr("SimpleNamespace")?;
    for name in ["parser", "generator"] {
        let kwargs = PyDict::new(py);
        kwargs.set_item("logger", &logger)?;
        parent.add(name, namespace.call((), Some(&kwargs))?)?;
    }
    Ok(())
}

type Parsed = (Ast, Vec<Option<NodeId>>);

fn parsed(
    sql: &str,
    dialect: &Dialect,
    into: Option<&Bound<'_, PyAny>>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Parsed> {
    let options = parser_options(kwargs)?;
    let result = match into.filter(|into| !into.is_none()) {
        None => dialect.parse(sql, options),
        Some(into) => match into.cast::<PyList>().is_ok() || into.cast::<PyTuple>().is_ok() {
            true => parsed_into_any(sql, dialect, into, options)?,
            false => dialect.parse_into(kind_of(into)?, sql, options),
        },
    };
    Python::attach(emit_logs)?;
    result.map_err(|error| to_py_attached(&error))
}

/// The first of several classes that parses.
// py: parser.py::Parser.parse_into
fn parsed_into_any(
    sql: &str,
    dialect: &Dialect,
    into: &Bound<'_, PyAny>,
    options: ParserOptions,
) -> PyResult<Result<Parsed, SqlglotError>> {
    let mut errors = Vec::new();
    for class in into.try_iter()? {
        match dialect.parse_into(kind_of(&class?)?, sql, options) {
            Err(SqlglotError::Parse(error)) => errors.extend(error.errors),
            found => return Ok(found),
        }
    }
    let message = format!("Failed to parse '{sql}' into {}", into.str()?);
    let error = CoreParseError::with_errors(&message, errors);
    Ok(Err(SqlglotError::Parse(error)))
}

/// The kind named by an `into` argument: a class or a class name.
fn kind_of(into: &Bound<'_, PyAny>) -> PyResult<Kind> {
    let name: String = match into.cast::<PyType>() {
        Ok(class) => class.name()?.to_string(),
        Err(_) => into.extract()?,
    };
    Kind::from_name(&name)
        .ok_or_else(|| PyNotImplementedError::new_err(format!("parsing into {name}")))
}

/// Several statements become a `Block`.
// py: __init__.py::parse_one
fn single(sql: &str, (mut ast, statements): Parsed) -> PyResult<Parsed> {
    let root = match statements[..] {
        [] | [None, ..] => {
            let message = format!("No expression was parsed from '{sql}'");
            return Err(ParseError::new_err(message));
        }
        [Some(only)] => only,
        _ => {
            let items = statements.into_iter().map(Into::into).collect::<Vec<_>>();
            ast.create(Kind::Block, [("expressions", Value::List(items))])
        }
    };
    Ok((ast, vec![Some(root)]))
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
) -> PyResult<Vec<Option<Bound<'py, PyAny>>>> {
    let (ast, roots) = parsed(sql, &resolve(dialect)?, into, opts)?;
    wrap_roots(py, ast, &roots)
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
) -> PyResult<Vec<Option<Bound<'py, PyAny>>>> {
    _parse(py, sql, either(read, dialect)?, None, opts)
}

/// `read or dialect`.
fn either<'a, 'py>(
    first: Option<&'a Bound<'py, PyAny>>,
    second: Option<&'a Bound<'py, PyAny>>,
) -> PyResult<Option<&'a Bound<'py, PyAny>>> {
    match first {
        Some(found) if found.is_truthy()? => Ok(first),
        _ => Ok(second),
    }
}

// py: __init__.py::parse_one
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
    let (ast, roots) = single(sql, parsed(sql, &dialect, into, opts)?)?;
    Ok(wrap_roots(py, ast, &roots)?.pop().flatten())
}

// py: __init__.py::transpile
#[pyfunction]
#[pyo3(signature = (sql, read=None, write=None, identity=true, error_level=None, **opts))]
fn transpile(
    py: Python<'_>,
    sql: &str,
    read: Option<&Bound<'_, PyAny>>,
    write: Option<&Bound<'_, PyAny>>,
    identity: bool,
    error_level: Option<ErrorLevel>,
    opts: Option<&Bound<'_, PyDict>>,
) -> PyResult<Vec<String>> {
    let write = match identity {
        true => either(write, read)?,
        false => write,
    };
    let parser = ParserOptions {
        error_level: error_level.map_or(ParserOptions::default().error_level, Into::into),
        ..ParserOptions::default()
    };
    let found = resolve(read)?.parse(sql, parser);
    emit_logs(py)?;
    let (mut ast, statements) = found.map_err(|error| to_py(py, &error))?;
    let write = resolve(write)?;
    let options = generator_options(opts)?;
    let sqls: Result<_, _> = statements
        .into_iter()
        .map(|statement| match statement {
            Some(root) => write.generate(&mut ast, root, options.clone()),
            None => Ok(String::new()),
        })
        .collect();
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

/// Adds `ferrosql.dialects`, after the functions it calls.
fn install_dialects(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let module = PyModule::new(py, "ferrosql.dialects")?;
    for name in [
        "_parse",
        "_dialects",
        "_settings",
        "_split_spec",
        "Tokenizer",
        "expressions",
    ] {
        module.add(name, parent.getattr(name)?)?;
    }
    let code = CString::new(include_str!("dialects.py"))?;
    module.add("_BaseTokenizer", parent.getattr("Tokenizer")?)?;
    py.run(&code, Some(&module.dict()), None)?;
    let modules = py.import("sys")?.getattr("modules")?;
    modules.set_item("ferrosql.dialects", &module)?;
    parent.add("Dialect", module.getattr("Dialect")?)?;
    parent.add("Dialects", module.getattr("Dialects")?)?;
    parent.add("dialects", module)
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    errors::register(module)?;
    module.add_function(wrap_pyfunction!(_parse, module)?)?;
    module.add_function(wrap_pyfunction!(parse, module)?)?;
    module.add_function(wrap_pyfunction!(parse_one, module)?)?;
    module.add_function(wrap_pyfunction!(transpile, module)?)?;
    module.add_function(wrap_pyfunction!(_dialects, module)?)?;
    module.add_function(wrap_pyfunction!(_settings, module)?)?;
    module.add_function(wrap_pyfunction!(_split_spec, module)?)?;
    install_loggers(module)?;
    install_dialects(module)
}
