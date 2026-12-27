//! `ferrosql._lineage_app` over `ferrosql_lineage::run`.

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;

#[pyfunction]
fn _lineage_app(py: Python<'_>, args: Vec<String>, mcp_command: Vec<String>) -> PyResult<()> {
    py.detach(|| ferrosql_lineage::run(args.into_iter(), mcp_command))
        .map_err(PyRuntimeError::new_err)
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(_lineage_app, module)?)
}
