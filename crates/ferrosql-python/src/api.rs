//! `parse`, `parse_one`, `transpile` and `generate` over `ferrosql-core`. A dialect is a name (with
//! settings), or a class or instance of `ferrosql.dialects`, which holds that string in `_spec`.

use std::collections::BTreeSet;
use std::ffi::CString;

use ferrosql_core::ast::{Ast, Kind, NodeId, Value};
use ferrosql_core::dialects::{Dialect, Identify, ParserClass, Setting, split_spec};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::log::Source;
use ferrosql_core::parser::schema::infer_types;
use ferrosql_core::parser::{Parser, ParserOptions, into_error};
use ferrosql_core::serde::class_name;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple, PyType};

use crate::errors::{self, level, to_py};
use crate::expressions::overrides;
use crate::expressions::{with_schema, wrap_roots};

pub fn resolve(dialect: Option<&Bound<'_, PyAny>>) -> PyResult<Dialect> {
    // `if not dialect`
    let dialect = dialect.filter(|dialect| dialect.is_truthy().unwrap_or(true));
    let spec = match dialect {
        None => String::new(),
        Some(found) => match found.cast::<PyString>() {
            Ok(name) => name.to_cow()?.into_owned(),
            Err(_) => match found.getattr(intern!(found.py(), "_spec")) {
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

pub fn to_py_attached(error: &SqlglotError) -> PyErr {
    Python::attach(|py| to_py(py, error))
}

fn unexpected(key: &str) -> PyErr {
    PyTypeError::new_err(format!("got an unexpected keyword argument '{key}'"))
}

/// The keyword arguments of `Parser.__init__`.
pub fn parser_options(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<ParserOptions> {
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
            // Applied to the parsed tree by `infer`
            "schema" => {}
            _ => return Err(unexpected(&key)),
        }
    }
    Ok(options)
}

/// The keyword arguments of `Generator.__init__`.
pub fn generator_options(
    py: Python<'_>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<GeneratorOptions> {
    // `sqlglot.pretty`, unless the call says otherwise
    let mut options = GeneratorOptions {
        pretty: py
            .import(intern!(py, "ferrosql"))?
            .getattr(intern!(py, "pretty"))?
            .is_truthy()?,
        ..GeneratorOptions::default()
    };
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
                    Ok(mode) if !mode.is_empty() => {
                        let message = format!("Unexpected argument for identify: '{mode}'");
                        return Err(PyValueError::new_err(message));
                    }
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

/// Runs `fun` with the GIL released, unless the dialect may call back into Python.
pub fn unlocked<T: Send>(py: Python<'_>, dialect: &Dialect, fun: impl FnOnce() -> T + Send) -> T {
    match dialect.user {
        None => py.detach(fun),
        Some(_) => fun(),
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
    let result = match into.filter(|into| !into.is_none()) {
        None => parse_statements(py, sql, dialect, options, schema.as_ref(), None)?,
        Some(into) => match into.cast::<PyList>().is_ok() || into.cast::<PyTuple>().is_ok() {
            true => {
                let classes = into.try_iter()?;
                let kinds: PyResult<Vec<_>> = classes.map(|class| kind_of(&class?)).collect();
                let tuple = into.cast::<PyTuple>().is_ok();
                let kinds = kinds?;
                unlocked(py, dialect, || {
                    dialect.parse_into_any(&kinds, tuple, sql, options)
                })
            }
            false => {
                let kind = Some(kind_of(into)?);
                parse_statements(py, sql, dialect, options, schema.as_ref(), kind)?
            }
        },
    };
    emit_logs(py)?;
    let mut parsed = result.map_err(|error| to_py_attached(&error))?;
    if let Some(schema) = &schema {
        // one class: `parse_into` wraps the schema's errors too
        let into = match into.filter(|into| into.cast::<PyType>().is_ok()) {
            Some(into) => Some(kind_of(into)?),
            None => None,
        };
        infer(sql, dialect, schema, &mut parsed, options.max_nodes, into)?;
    }
    Ok(parsed)
}

/// `parse`, or `parse_into` a `kind`, handing `schema` to the parser that reads it.
// ponytail: a list of `into` types parses DAX without the schema
fn parse_statements(
    py: Python<'_>,
    sql: &str,
    dialect: &Dialect,
    options: ParserOptions,
    schema: Option<&Bound<'_, PyAny>>,
    kind: Option<Kind>,
) -> PyResult<Result<Parsed, SqlglotError>> {
    let Some(schema) = schema.filter(|_| dialect.data.parser == ParserClass::DAX) else {
        return Ok(unlocked(py, dialect, || match kind {
            Some(kind) => dialect.parse_into(kind, sql, options),
            None => dialect.parse(sql, options),
        }));
    };
    let schema = with_schema(&ensured(schema, dialect)?, false, |schema| {
        Ok(schema.clone())
    })?;
    Ok(
        Parser::new(dialect.clone(), options).and_then(|mut parser| {
            parser.schema = Some(schema);
            let tokens = dialect.tokenize(sql)?;
            match kind {
                Some(kind) => parser.parse_into(kind, tokens, sql),
                None => parser.parse(tokens, sql),
            }
        }),
    )
}

/// `ensure_schema(schema, dialect=self.dialect)`.
fn ensured<'py>(schema: &Bound<'py, PyAny>, dialect: &Dialect) -> PyResult<Bound<'py, PyAny>> {
    let py = schema.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("dialect", dialect.data.name)?;
    let found = py.import("ferrosql.schema")?;
    found.call_method("ensure_schema", (schema,), Some(&kwargs))
}

/// Types the tree from the `schema` argument, a dict or a `Schema`.
fn infer(
    sql: &str,
    dialect: &Dialect,
    schema: &Bound<'_, PyAny>,
    (ast, statements): &mut Parsed,
    max_nodes: i64,
    into: Option<Kind>,
) -> PyResult<()> {
    if schema.is_none() {
        return Ok(());
    }
    let py = schema.py();
    let inferred = with_schema(&ensured(schema, dialect)?, false, |schema| {
        Ok(infer_types(
            ast, statements, dialect, schema, sql, max_nodes,
        ))
    })?;
    emit_logs(py)?;
    inferred.map_err(|error| {
        let error = match into {
            Some(kind) => into_error(kind, sql, error),
            None => error,
        };
        to_py(py, &error)
    })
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

/// Several statements become a `Block`.
// py: __init__.py::parse_one
fn single(sql: &str, (mut ast, statements): Parsed) -> PyResult<Parsed> {
    let root = match statements[..] {
        [] | [None, ..] => {
            let message = format!("No expression was parsed from '{sql}'");
            return Err(to_py_attached(&SqlglotError::parse(message)));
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
    let (ast, roots) = parsed(py, sql, &resolve(dialect)?, into, opts)?;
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
    let (ast, roots) = single(sql, parsed(py, sql, &dialect, into, opts)?)?;
    Ok(wrap_roots(py, ast, &roots)?.pop().flatten())
}

/// The dialects and parser options of a `transpile` call. The write dialect comes unresolved:
/// sqlglot looks at it after parsing.
pub fn transpile_settings<'a, 'py>(
    read: Option<&'a Bound<'py, PyAny>>,
    write: Option<&'a Bound<'py, PyAny>>,
    identity: bool,
    error_level: Option<&Bound<'py, PyAny>>,
) -> PyResult<(
    Dialect,
    impl FnOnce() -> PyResult<Dialect> + use<'a, 'py>,
    ParserOptions,
)> {
    let write = match identity {
        // `write is None`, not truthiness: `""` names the base dialect
        true => write.filter(|found| !found.is_none()).or(read),
        false => write,
    };
    let parser = ParserOptions {
        error_level: match error_level {
            Some(found) => level(found)?,
            None => ParserOptions::default().error_level,
        },
        ..ParserOptions::default()
    };
    Ok((resolve(read)?, move || resolve(write), parser))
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
    error_level: Option<&Bound<'_, PyAny>>,
    opts: Option<&Bound<'_, PyDict>>,
) -> PyResult<Vec<String>> {
    let (read, write, parser) = transpile_settings(read, write, identity, error_level)?;
    // `schema` is for the parser, the other options for the generator
    let opts = opts.map(|opts| opts.copy()).transpose()?;
    let mut schema = None;
    if let Some(opts) = &opts
        && let Some(found) = opts.get_item("schema")?
    {
        opts.del_item("schema")?;
        schema = Some(found).filter(|schema| !schema.is_none());
    }
    let found = parse_statements(py, sql, &read, parser, schema.as_ref(), None)?;
    emit_logs(py)?;
    let mut parsed = found.map_err(|error| to_py(py, &error))?;
    if let Some(schema) = &schema {
        infer(sql, &read, schema, &mut parsed, parser.max_nodes, None)?;
    }
    let (mut ast, statements) = parsed;
    let write = write()?;
    let options = generator_options(py, opts.as_ref())?;
    let sqls: Result<_, _> = unlocked(py, &write, || {
        let written = statements.into_iter().map(|statement| match statement {
            Some(root) => write.generate_in_place(&mut ast, root, options.clone()),
            None => Ok(String::new()),
        });
        written.collect()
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

/// Adds `ferrosql.dialects`, after the functions it calls.
fn install_dialects(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let module = PyModule::new(py, "ferrosql.dialects")?;
    for name in [
        "_parse",
        "_dialects",
        "_settings",
        "_split_spec",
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
    // Over the Rust class, which `_BaseTokenizer` keeps
    parent.add("Tokenizer", module.getattr("Tokenizer")?)?;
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
    module.add("pretty", false)?;
    install_loggers(module)?;
    install_dialects(module)
}
