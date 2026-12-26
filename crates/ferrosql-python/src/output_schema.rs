//! `ferrosql.output_schema` over `ferrosql_core::output_schema`.

use ferrosql_core::output_schema::{OutputSchema, output_schema_tables};
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::api::resolve;
use crate::check::tables_of;
use crate::errors::to_py;

/// The columns `sql` returns, as `{"columns": [(name, type or None)], "complete": bool}`.
/// `schema` is as for `check`: table name to its columns, a `dict` of them to their types, or
/// `None` if they are not known. The tables in `incomplete` may have more.
#[pyfunction]
#[pyo3(name = "output_schema", signature = (sql, schema, dialect=None, *, incomplete=Vec::new()))]
fn schema_of_query<'py>(
    py: Python<'py>,
    sql: &str,
    schema: &Bound<'py, PyDict>,
    dialect: Option<&Bound<'_, PyAny>>,
    incomplete: Vec<String>,
) -> PyResult<Bound<'py, PyAny>> {
    let dialect = resolve(dialect)?;
    let tables = tables_of(schema, &incomplete, true)?;
    let found = py.detach(|| output_schema_tables(sql, &dialect, &tables));
    schema_dict(py, found.map_err(|error| to_py(py, &error))?)
}

pub(crate) fn schema_dict(py: Python<'_>, found: OutputSchema) -> PyResult<Bound<'_, PyAny>> {
    let columns: Vec<_> = found
        .columns
        .into_iter()
        .map(|column| (column.name, column.data_type))
        .collect();
    let result = PyDict::new(py);
    result.set_item("columns", columns)?;
    result.set_item("complete", found.complete)?;
    Ok(result.into_any())
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(schema_of_query, module)?)
}
