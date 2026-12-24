//! `sqlglot.errors`.

use ferrosql_core::errors::{ErrorDetail, SqlglotError as Error};
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyNotImplementedError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;

create_exception!(ferrosql_core, SqlglotError, PyException);
create_exception!(ferrosql_core, ParseError, SqlglotError);
create_exception!(ferrosql_core, TokenError, SqlglotError);
create_exception!(ferrosql_core, UnsupportedError, SqlglotError);

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    module.add("SqlglotError", py.get_type::<SqlglotError>())?;
    module.add("ParseError", py.get_type::<ParseError>())?;
    module.add("TokenError", py.get_type::<TokenError>())?;
    module.add("UnsupportedError", py.get_type::<UnsupportedError>())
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
            dict.set_item("into_expression", &error.into_expression)?;
            Ok(dict)
        })
        .collect()
}

/// The Python exception sqlglot would raise.
pub fn to_py(py: Python<'_>, error: &Error) -> PyErr {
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
        Error::Token(_) => TokenError::new_err(message),
        Error::Unsupported(_) => UnsupportedError::new_err(message),
        Error::Value(_) => PyValueError::new_err(message),
        Error::NotPorted(_) => PyNotImplementedError::new_err(message),
        _ => SqlglotError::new_err(message),
    }
}
