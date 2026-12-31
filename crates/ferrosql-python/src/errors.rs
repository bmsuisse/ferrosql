//! The Python exception classes, `ErrorLevel` and `highlight_sql`.

use crate::expressions::overrides;
use ferrosql_core::errors::{self, ErrorDetail, SqlglotError as Error};
use pyo3::create_exception;
use pyo3::exceptions::{
    PyAttributeError, PyException, PyNotImplementedError, PyTypeError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};

create_exception!(ferrosql, SqlglotError, PyException);
create_exception!(ferrosql, ParseError, SqlglotError);
create_exception!(ferrosql, TokenError, SqlglotError);
create_exception!(ferrosql, UnsupportedError, SqlglotError);
create_exception!(ferrosql, OptimizeError, SqlglotError);
create_exception!(ferrosql, SchemaError, SqlglotError);
create_exception!(ferrosql, ExecuteError, SqlglotError);

/// Converts an `ErrorLevel` member or string (case-insensitive) to the core's level.
pub fn level(value: &Bound<'_, PyAny>) -> PyResult<errors::ErrorLevel> {
    let name: String = if let Ok(s) = value.cast::<PyString>() {
        s.to_cow()?.to_ascii_uppercase()
    } else {
        value.getattr("name")?.extract()?
    };
    Ok(match name.as_str() {
        "IGNORE" => errors::ErrorLevel::Ignore,
        "WARN" => errors::ErrorLevel::Warn,
        "RAISE" => errors::ErrorLevel::Raise,
        "IMMEDIATE" => errors::ErrorLevel::Immediate,
        _ => return Err(PyValueError::new_err(format!("unknown error level {name}"))),
    })
}

// py: sqlglot/errors.py::highlight_sql
#[pyfunction]
#[pyo3(signature = (sql, positions, context_length=100))]
pub fn highlight_sql(
    sql: &str,
    positions: Vec<(i64, i64)>,
    context_length: i64,
) -> PyResult<(String, String, String, String)> {
    let found = errors::highlight_sql(sql, &positions, context_length)
        .map_err(|error| PyValueError::new_err(error.to_string()))?;
    Ok((
        found.formatted_sql,
        found.start_context,
        found.highlight,
        found.end_context,
    ))
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    let members = ["IGNORE", "WARN", "RAISE", "IMMEDIATE"].map(|name| (name, name));
    let kwargs = PyDict::new(py);
    kwargs.set_item("module", "ferrosql")?;
    let level = py.import("enum")?.getattr("Enum")?;
    module.add(
        "ErrorLevel",
        level.call(("ErrorLevel", members), Some(&kwargs))?,
    )?;
    module.add("SqlglotError", py.get_type::<SqlglotError>())?;
    module.add("ParseError", py.get_type::<ParseError>())?;
    module.add("TokenError", py.get_type::<TokenError>())?;
    module.add("UnsupportedError", py.get_type::<UnsupportedError>())?;
    module.add("OptimizeError", py.get_type::<OptimizeError>())?;
    module.add("SchemaError", py.get_type::<SchemaError>())?;
    module.add("ExecuteError", py.get_type::<ExecuteError>())
}

fn details<'py>(py: Python<'py>, errors: &[ErrorDetail]) -> PyResult<Vec<Bound<'py, PyDict>>> {
    errors
        .iter()
        .map(|error| {
            let dict = PyDict::new(py);
            dict.set_item("description", &error.description)?;
            dict.set_item("line", error.line)?;
            dict.set_item("col", error.col)?;
            dict.set_item("start_context", &error.start_context)?;
            dict.set_item("highlight", &error.highlight)?;
            dict.set_item("end_context", &error.end_context)?;
            let into = match &error.into_expression {
                Some(name) => Some(py.import("ferrosql.expressions")?.getattr(name)?),
                None => None,
            };
            dict.set_item("into_expression", into)?;
            Ok(dict)
        })
        .collect()
}

/// The Python exception for a core error.
pub fn to_py(py: Python<'_>, error: &Error) -> PyErr {
    // What an override raised comes out as it is
    if let Some(raised) = overrides::take_pending() {
        return raised;
    }
    let message = error.to_string();
    match error {
        Error::Parse(parse) => {
            let raised = ParseError::new_err(message);
            let attached = details(py, &parse.errors)
                .and_then(|errors| raised.value(py).setattr("errors", errors));
            match attached {
                Ok(()) => raised,
                Err(failure) => failure,
            }
        }
        Error::Token(token) => {
            let raised = TokenError::new_err(message);
            let value = raised.value(py);
            let attached = value
                .setattr("start", token.start)
                .and_then(|()| value.setattr("end", token.end));
            match attached {
                Ok(()) => raised,
                Err(failure) => failure,
            }
        }
        Error::Unsupported(_) => UnsupportedError::new_err(message),
        // An unknown `into` class is a TypeError.
        Error::Value(_) if message.starts_with("No parser registered for ") => {
            PyTypeError::new_err(message)
        }
        Error::Value(_) => PyValueError::new_err(message),
        Error::Attribute(_) => PyAttributeError::new_err(message),
        Error::NotPorted(_) => PyNotImplementedError::new_err(message),
        Error::Other(_) => SqlglotError::new_err(message),
        Error::Optimize(_) => OptimizeError::new_err(message),
        Error::Schema(_) => SchemaError::new_err(message),
        Error::Execute(_) => ExecuteError::new_err(message),
        _ => SqlglotError::new_err(message),
    }
}
