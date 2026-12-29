//! `ferrosql._lineage_app` over `ferrosql_lineage::run`, and `_check_paths`, both of the CLI.

use std::path::PathBuf;

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;

#[pyfunction]
fn _lineage_app(py: Python<'_>, args: Vec<String>, mcp_command: Vec<String>) -> PyResult<()> {
    py.detach(|| ferrosql_lineage::run(args.into_iter(), mcp_command))
        .map_err(PyRuntimeError::new_err)
}

#[pyfunction]
fn _check_paths(
    py: Python<'_>,
    paths: Vec<PathBuf>,
    dialect: &str,
    schema: Option<PathBuf>,
    names: bool,
) -> PyResult<Vec<String>> {
    py.detach(|| ferrosql_lineage::check::check_paths(&paths, dialect, schema.as_deref(), names))
        .map_err(PyRuntimeError::new_err)
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(_lineage_app, module)?)?;
    module.add_function(wrap_pyfunction!(_check_paths, module)?)
}
