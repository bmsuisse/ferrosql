//! Python module `ferrosql`. The goal is sqlglot's API; today it offers parsing and printing SQL.

use pyo3::create_exception;
use pyo3::exceptions::{PyNotImplementedError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;

create_exception!(ferrosql, ParseError, PyValueError);

fn run(sql: &str, read: &str, write: &str) -> PyResult<Vec<String>> {
    use ::ferrosql::transpile::{TranspileError, transpile};
    transpile(sql, read, write).map_err(|error| match error {
        TranspileError::Parse(_) => ParseError::new_err(error.to_string()),
        TranspileError::UnknownDialect(_) => PyValueError::new_err(error.to_string()),
    })
}

/// Options we do not implement must fail, not be silently ignored.
fn reject(options: Option<&Bound<'_, PyDict>>, ignored: &[&str]) -> PyResult<()> {
    for (key, value) in options.into_iter().flatten() {
        let key: String = key.extract()?;
        if !ignored.contains(&key.as_str()) && value.is_truthy()? {
            return Err(PyNotImplementedError::new_err(format!("option {key}")));
        }
    }
    Ok(())
}

#[pymodule]
mod ferrosql {
    use super::*;

    #[pymodule_export]
    use super::ParseError;

    /// A parsed statement. It keeps the source text; the tree is not exposed yet.
    #[pyclass(frozen)]
    struct Expression {
        source: String,
        read: String,
    }

    #[pymethods]
    impl Expression {
        #[pyo3(signature = (dialect=None, **options))]
        fn sql(
            &self,
            dialect: Option<&str>,
            options: Option<&Bound<'_, PyDict>>,
        ) -> PyResult<String> {
            reject(options, &["unsupported_level"])?;
            let out = run(&self.source, &self.read, dialect.unwrap_or(""))?;
            Ok(out.into_iter().next().unwrap_or_default())
        }
    }

    /// Same shape as `sqlglot.parse_one(sql, read)`.
    #[pyfunction]
    #[pyo3(signature = (sql, read=None, dialect=None, **options))]
    fn parse_one(
        sql: &str,
        read: Option<&str>,
        dialect: Option<&str>,
        options: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Expression> {
        reject(options, &[])?;
        let read = read.or(dialect).unwrap_or("");
        run(sql, read, read)?;
        Ok(Expression {
            source: sql.to_owned(),
            read: read.to_owned(),
        })
    }

    /// Same shape as `sqlglot.transpile(sql, read, write)`.
    #[pyfunction]
    #[pyo3(signature = (sql, read=None, write=None, **options))]
    fn transpile(
        sql: &str,
        read: Option<&str>,
        write: Option<&str>,
        options: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Vec<String>> {
        reject(options, &["unsupported_level"])?;
        let read = read.unwrap_or("");
        run(sql, read, write.unwrap_or(read))
    }
}
