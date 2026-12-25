//! `ferrosql.redact` and `ferrosql.fingerprint` over `ferrosql_core::redact`.

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::redact::{self, RedactError};
use pyo3::prelude::*;
use pyo3::types::PyString;

use crate::api::resolve;
use crate::errors::to_py;

use super::{Node, handle};

/// Redacted canonical SQL and its versioned digest. Not semantic equivalence.
#[pyclass(frozen, get_all, eq, hash, module = "ferrosql")]
#[derive(Hash, PartialEq)]
struct Fingerprint {
    sql: String,
    digest: String,
}

#[pymethods]
impl Fingerprint {
    fn __repr__(&self) -> String {
        format!("Fingerprint(digest='{}', sql={:?})", self.digest, self.sql)
    }
}

/// Runs `on_sql` or, for an expression, `on_node`, in the dialect.
fn run<T>(
    query: &Bound<'_, PyAny>,
    dialect: Option<&Bound<'_, PyAny>>,
    on_sql: impl FnOnce(&str, &Dialect) -> Result<T, RedactError>,
    on_node: impl FnOnce(&Ast, NodeId, &Dialect) -> Result<T, RedactError>,
) -> PyResult<T> {
    let dialect = resolve(dialect)?;
    let result = match query.cast::<PyString>() {
        Ok(sql) => on_sql(sql.to_str()?, &dialect),
        Err(_) => {
            let node = handle(query.cast::<Node>()?)?;
            node.with(&[], |tree, id, _| on_node(tree.ast, id, &dialect))
        }
    };
    result.map_err(|error| to_py(query.py(), &SqlglotError::Other(error.to_string())))
}

/// SQL with every literal but TRUE, FALSE and NULL written as `?`, and no comments.
#[pyfunction]
#[pyo3(name = "redact", signature = (query, dialect=None))]
fn redact_query(query: &Bound<'_, PyAny>, dialect: Option<&Bound<'_, PyAny>>) -> PyResult<String> {
    run(query, dialect, redact::redact, redact::redact_node)
}

/// The redacted SQL of a query with its digest.
#[pyfunction]
#[pyo3(name = "fingerprint", signature = (query, dialect=None))]
fn fingerprint_query(
    query: &Bound<'_, PyAny>,
    dialect: Option<&Bound<'_, PyAny>>,
) -> PyResult<Fingerprint> {
    let found = run(
        query,
        dialect,
        redact::fingerprint,
        redact::fingerprint_node,
    )?;
    let redact::Fingerprint { sql, digest } = found;
    Ok(Fingerprint { sql, digest })
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<Fingerprint>()?;
    module.add_function(wrap_pyfunction!(redact_query, module)?)?;
    module.add_function(wrap_pyfunction!(fingerprint_query, module)?)
}
