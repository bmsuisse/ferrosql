//! Python module `ferrosql`. The goal is sqlglot's API; today it offers parsing and printing SQL.

mod errors;

use std::collections::HashMap;
use std::panic::catch_unwind;

use ::ferrosql::transpile::{TranspileError, transpile as fallback};
use ferrosql_engine::{Dialect, DialectType, Error, TranspileOptions, UnsupportedLevel};
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyNotImplementedError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;

create_exception!(ferrosql, SqlglotError, PyException);
create_exception!(ferrosql, ParseError, SqlglotError);
create_exception!(ferrosql, TokenError, SqlglotError);
create_exception!(ferrosql, UnsupportedError, SqlglotError);

/// `sqlglot.errors.ErrorLevel`.
#[pyclass(eq, frozen, from_py_object)]
#[derive(Clone, Copy, PartialEq)]
enum ErrorLevel {
    #[pyo3(name = "IGNORE")]
    Ignore,
    #[pyo3(name = "WARN")]
    Warn,
    #[pyo3(name = "RAISE")]
    Raise,
    #[pyo3(name = "IMMEDIATE")]
    Immediate,
}

/// The keyword arguments of `parse_one`, `transpile` and `Expression.sql` that we honour.
#[derive(Default)]
struct Options {
    pretty: bool,
    unsupported: Option<ErrorLevel>,
}

/// Options we do not implement must fail, not be silently ignored.
fn options(kwargs: Option<&Bound<'_, PyDict>>, generates: bool) -> PyResult<Options> {
    let mut found = Options::default();
    for (key, value) in kwargs.into_iter().flatten() {
        let key: String = key.extract()?;
        let is_default = match key.as_str() {
            "pretty" if generates => {
                found.pretty = value.is_truthy()?;
                true
            }
            "unsupported_level" if generates => {
                found.unsupported = value.extract()?;
                true
            }
            // Parsing always stops at the first error.
            "error_level" => matches!(
                value.extract::<Option<ErrorLevel>>()?,
                None | Some(ErrorLevel::Raise | ErrorLevel::Immediate)
            ),
            // The one option that is on by default.
            "comments" => value.is_none() || value.is_truthy()?,
            _ => !value.is_truthy()?,
        };
        if !is_default {
            return Err(PyNotImplementedError::new_err(format!("option {key}")));
        }
    }
    Ok(found)
}

fn dialect_type(name: &str) -> PyResult<DialectType> {
    if name.is_empty() {
        return Ok(DialectType::Generic);
    }
    name.parse()
        .map_err(|_| PyValueError::new_err(format!("Unknown dialect '{name}'")))
}

/// Runs the engine. A panic in it must not take the caller down.
fn engine(
    sql: &str,
    read: DialectType,
    write: DialectType,
    options: TranspileOptions,
) -> Option<Result<Vec<String>, Error>> {
    catch_unwind(|| Dialect::get(read).transpile_with(sql, write, options)).ok()
}

fn exception(error: &Error) -> PyErr {
    let message = error.to_string();
    match error {
        Error::Tokenize { .. } => TokenError::new_err(message),
        Error::Parse { .. } | Error::Syntax { .. } => ParseError::new_err(message),
        Error::Unsupported { .. } | Error::Generate(_) => UnsupportedError::new_err(message),
        _ => SqlglotError::new_err(message),
    }
}

/// The `sqlparser` fallback of `ferrosql::transpile`. It cannot pretty print.
fn plain(sql: &str, read: &str, write: &str) -> PyResult<Vec<String>> {
    fallback(sql, read, write).map_err(|error| match error {
        // The engine knows the dialect and failed, `sqlparser` does not: report the engine's error.
        TranspileError::UnknownDialect(_) => match (dialect_type(read), dialect_type(write)) {
            (Ok(read), Ok(write)) => match engine(sql, read, write, Default::default()) {
                Some(Err(failure)) => exception(&failure),
                _ => PyValueError::new_err(error.to_string()),
            },
            _ => PyValueError::new_err(error.to_string()),
        },
        TranspileError::Parse(_) => {
            let tokens = dialect_type(read)
                .ok()
                .and_then(|read| catch_unwind(|| Dialect::get(read).tokenize(sql)).ok());
            match tokens {
                Some(Err(token @ Error::Tokenize { .. })) => exception(&token),
                _ => ParseError::new_err(error.to_string()),
            }
        }
    })
}

fn run(sql: &str, read: &str, write: &str, options: &Options) -> PyResult<Vec<String>> {
    let level = match options.unsupported {
        None | Some(ErrorLevel::Warn) => UnsupportedLevel::Warn,
        Some(ErrorLevel::Ignore) => UnsupportedLevel::Ignore,
        Some(ErrorLevel::Raise) => UnsupportedLevel::Raise,
        Some(ErrorLevel::Immediate) => UnsupportedLevel::Immediate,
    };
    let strict = matches!(level, UnsupportedLevel::Raise | UnsupportedLevel::Immediate);
    if !options.pretty && !strict {
        return plain(sql, read, write);
    }
    let base = if options.pretty {
        TranspileOptions::pretty()
    } else {
        TranspileOptions::default()
    };
    let result = engine(
        sql,
        dialect_type(read)?,
        dialect_type(write)?,
        base.with_unsupported_level(level),
    );
    match result {
        Some(Ok(out)) => Ok(out),
        Some(Err(error @ (Error::Unsupported { .. } | Error::Generate(_)))) if strict => {
            Err(exception(&error))
        }
        _ if !options.pretty => plain(sql, read, write),
        Some(Err(error)) => Err(exception(&error)),
        None => Err(PyNotImplementedError::new_err("pretty output of this SQL")),
    }
}

/// A dialect given as a name. Classes and instances of `Dialect` are not offered yet.
fn name<'a>(dialect: Option<&'a Bound<'_, PyAny>>) -> PyResult<Option<&'a str>> {
    dialect
        .map(|d| {
            d.extract::<&str>()
                .map_err(|_| PyTypeError::new_err("the dialect must be a string"))
        })
        .transpose()
}

#[pymodule]
mod ferrosql {
    use super::*;

    #[pymodule_export]
    use super::{ErrorLevel, ParseError, SqlglotError, TokenError, UnsupportedError};

    #[pymodule_export]
    use super::errors::highlight_sql;

    // py: sqlglot/time.py::format_time
    #[pyfunction]
    #[pyo3(signature = (string, mapping))]
    fn format_time(string: &str, mapping: HashMap<String, String>) -> Option<String> {
        let mapping = mapping
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        ferrosql_engine::time::format_time(string, &mapping, None)
    }

    /// A parsed statement. It keeps the source text; the tree is not exposed yet.
    #[pyclass(frozen)]
    struct Expression {
        source: String,
        read: String,
    }

    #[pymethods]
    impl Expression {
        #[pyo3(signature = (dialect=None, **kwargs))]
        fn sql(
            &self,
            dialect: Option<&Bound<'_, PyAny>>,
            kwargs: Option<&Bound<'_, PyDict>>,
        ) -> PyResult<String> {
            let write = name(dialect)?.unwrap_or("");
            let out = run(&self.source, &self.read, write, &options(kwargs, true)?)?;
            Ok(out.into_iter().next().unwrap_or_default())
        }

        fn __str__(&self) -> PyResult<String> {
            self.sql(None, None)
        }
    }

    /// Same shape as `sqlglot.parse_one(sql, read)`.
    #[pyfunction]
    #[pyo3(signature = (sql, read=None, dialect=None, **kwargs))]
    fn parse_one(
        sql: &str,
        read: Option<&Bound<'_, PyAny>>,
        dialect: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Expression> {
        options(kwargs, false)?;
        let read = match name(read)? {
            Some(read) => read,
            None => name(dialect)?.unwrap_or(""),
        };
        if plain(sql, read, read)?.is_empty() {
            return Err(ParseError::new_err(format!(
                "No expression was parsed from '{sql}'"
            )));
        }
        Ok(Expression {
            source: sql.to_owned(),
            read: read.to_owned(),
        })
    }

    /// Same shape as `sqlglot.transpile(sql, read, write)`.
    #[pyfunction]
    #[pyo3(signature = (sql, read=None, write=None, **kwargs))]
    fn transpile(
        sql: &str,
        read: Option<&Bound<'_, PyAny>>,
        write: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Vec<String>> {
        let read = name(read)?.unwrap_or("");
        let write = name(write)?.unwrap_or(read);
        run(sql, read, write, &options(kwargs, true)?)
    }
}
