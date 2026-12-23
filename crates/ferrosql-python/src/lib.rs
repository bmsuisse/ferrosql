//! Python module `ferrosql`. The goal is sqlglot's API; today it offers `transpile`.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

#[pymodule]
mod ferrosql {
    use super::*;

    /// Same shape as `sqlglot.transpile(sql, read, write)`.
    #[pyfunction]
    #[pyo3(signature = (sql, read=None, write=None))]
    fn transpile(sql: &str, read: Option<&str>, write: Option<&str>) -> PyResult<Vec<String>> {
        let read = read.unwrap_or("");
        ::ferrosql::transpile::transpile(sql, read, write.unwrap_or(read))
            .map_err(|error| PyValueError::new_err(error.to_string()))
    }
}
