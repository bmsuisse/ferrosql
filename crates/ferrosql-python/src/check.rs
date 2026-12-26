//! `ferrosql.check` over `ferrosql_core::check`.

use ferrosql_core::check::{Diagnostic as CoreDiagnostic, check_tables};
use ferrosql_core::partial_lineage::TableSchema;
use pyo3::IntoPyObjectExt;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};

use crate::api::resolve;

/// One finding of `check`. `start` and `end` are bytes of the SQL as UTF-8.
#[pyclass(frozen, get_all, module = "ferrosql")]
struct Diagnostic {
    kind: &'static str,
    start: usize,
    end: usize,
    message: String,
    suggestions: Vec<String>,
}

#[pymethods]
impl Diagnostic {
    fn __repr__(&self) -> String {
        let Self {
            kind,
            start,
            end,
            message,
            ..
        } = self;
        format!("Diagnostic(kind='{kind}', start={start}, end={end}, message={message:?})")
    }
}

/// The `schema` of `check` and `output_schema`; the types of its columns are read if `typed`.
pub(crate) fn tables_of(
    schema: &Bound<'_, PyDict>,
    incomplete: &[String],
    typed: bool,
) -> PyResult<Vec<(String, TableSchema)>> {
    let mut tables = Vec::with_capacity(schema.len());
    for (name, columns) in schema.iter() {
        let name: String = name.extract()?;
        let mut table = TableSchema {
            complete: !columns.is_none() && !incomplete.contains(&name),
            ..TableSchema::default()
        };
        if let Some(types) = columns.cast::<PyDict>().ok().filter(|_| typed) {
            for (column, data_type) in types.iter() {
                table
                    .columns
                    .push((column.extract()?, data_type.extract()?));
            }
        } else if !columns.is_none() {
            // A string would read as its characters
            if columns.is_instance_of::<PyString>() {
                let message = format!("the columns of {name} must be a list, a dict or None");
                return Err(PyTypeError::new_err(message));
            }
            for column in columns.try_iter()? {
                table.columns.push((column?.extract()?, None));
            }
        }
        tables.push((name, table));
    }
    Ok(tables)
}

/// Every problem of a query against `schema`: table name to its column names, a `dict` of them to
/// their types, or `None` if they are not known. The tables in `incomplete` may have more.
#[pyfunction]
#[pyo3(name = "check", signature = (sql, schema, dialect=None, *, incomplete=Vec::new()))]
fn check_query(
    py: Python<'_>,
    sql: &str,
    schema: &Bound<'_, PyDict>,
    dialect: Option<&Bound<'_, PyAny>>,
    incomplete: Vec<String>,
) -> PyResult<Vec<Diagnostic>> {
    let dialect = resolve(dialect)?;
    let tables = tables_of(schema, &incomplete, false)?;
    let found = py.detach(|| check_tables(sql, &dialect, &tables));
    Ok(into_py(found))
}

/// The findings as a list.
pub(crate) fn diagnostics(
    py: Python<'_>,
    found: Vec<CoreDiagnostic>,
) -> PyResult<Bound<'_, PyAny>> {
    into_py(found).into_bound_py_any(py)
}

fn into_py(found: Vec<CoreDiagnostic>) -> Vec<Diagnostic> {
    found
        .into_iter()
        .map(|d| Diagnostic {
            kind: d.kind.as_str(),
            start: d.span.start,
            end: d.span.end,
            message: d.message,
            suggestions: d.suggestions,
        })
        .collect()
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<Diagnostic>()?;
    module.add_function(wrap_pyfunction!(check_query, module)?)
}
