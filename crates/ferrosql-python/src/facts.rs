//! `ferrosql.query_facts` over `ferrosql_core::facts`.

use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::facts::{TableRef, function_matches, query_facts_with};
use ferrosql_core::partial_lineage::NamedTables;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use crate::api::resolve;
use crate::errors::to_py;

fn table<'py>(py: Python<'py>, table: &TableRef) -> PyResult<Bound<'py, PyTuple>> {
    (&table.catalog, &table.db, &table.name).into_pyobject(py)
}

fn tables<'py>(py: Python<'py>, found: &[TableRef]) -> PyResult<Bound<'py, PyList>> {
    let found: PyResult<Vec<_>> = found.iter().map(|t| table(py, t)).collect();
    PyList::new(py, found?)
}

/// What each statement of `sql` reads and writes, as dicts. Tables are `(catalog, db, name)`.
/// Where `complete` is false, a table may be missing: `incomplete` says why. The literals in the
/// SQL of the predicates are `?` unless `redact=False`. `known_functions` read no tables: a list
/// of names, `udf_*` for a prefix, or a `(name) -> bool`.
#[pyfunction]
#[pyo3(name = "query_facts", signature = (sql, dialect=None, *, redact=true, known_functions=None))]
fn facts_of_query<'py>(
    py: Python<'py>,
    sql: &str,
    dialect: Option<&Bound<'_, PyAny>>,
    redact: bool,
    known_functions: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let dialect = resolve(dialect)?;
    facts(py, sql, &dialect, None, redact, known_functions)
}

/// `query_facts` against the tables of an `AnalysisSchema`.
pub(crate) fn facts<'py>(
    py: Python<'py>,
    sql: &str,
    dialect: &Dialect,
    tables_known: Option<&NamedTables>,
    redact: bool,
    known_functions: Option<&Bound<'_, PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let predicate = known_functions
        .filter(|known| known.is_callable())
        .map(|known| known.clone().unbind());
    let names: Vec<String> = match known_functions {
        Some(known) if predicate.is_none() => known.extract()?,
        _ => Vec::new(),
    };
    let mut raised = None;
    let found = py.detach(|| {
        let known = |name: &str| match &predicate {
            Some(predicate) if raised.is_none() => Python::attach(|py| {
                let answer = predicate.bind(py).call1((name,));
                answer.and_then(|answer| answer.is_truthy())
            })
            .unwrap_or_else(|error| {
                raised = Some(error);
                false
            }),
            _ => function_matches(&names, name),
        };
        let schema = |c: Option<&str>, d: Option<&str>, n: &str| tables_known?.get(c, d, n);
        query_facts_with(sql, dialect, schema, known)
    });
    if let Some(error) = raised {
        return Err(error);
    }
    let found = found.map_err(|error| match redact {
        // The parser's message quotes the SQL
        true => to_py(
            py,
            &SqlglotError::Other(
                "no query facts: the SQL does not parse or is too large".to_owned(),
            ),
        ),
        false => to_py(py, &error),
    })?;

    let mut written = found.predicate_sql(dialect, redact);
    let statements = PyList::empty(py);
    for statement in &found.statements {
        let columns = PyList::empty(py);
        for column in &statement.columns {
            let entry = PyDict::new(py);
            entry.set_item("name", &column.name)?;
            entry.set_item("reads", tables(py, &column.reads)?)?;
            entry.set_item("complete", column.complete)?;
            columns.append(entry)?;
        }
        let predicates = PyList::empty(py);
        for predicate in &statement.predicates {
            let resolved = PyList::empty(py);
            for column in &predicate.columns {
                let entry = PyDict::new(py);
                entry.set_item("name", &column.name)?;
                let sources: Vec<String> = column.sources.iter().map(ToString::to_string).collect();
                entry.set_item("sources", sources)?;
                entry.set_item("complete", column.unresolved.is_empty())?;
                resolved.append(entry)?;
            }
            let entry = PyDict::new(py);
            entry.set_item("clause", predicate.clause.as_str())?;
            entry.set_item("sql", written.next().flatten())?;
            entry.set_item("columns", resolved)?;
            predicates.append(entry)?;
        }
        let entry = PyDict::new(py);
        entry.set_item("kind", statement.kind.as_str())?;
        entry.set_item("reads", tables(py, &statement.reads)?)?;
        entry.set_item("writes", tables(py, &statement.writes)?)?;
        entry.set_item("columns", columns)?;
        entry.set_item("predicates", predicates)?;
        entry.set_item("complete", statement.is_complete())?;
        let why: Vec<String> = statement
            .incomplete
            .iter()
            .map(ToString::to_string)
            .collect();
        entry.set_item("incomplete", why)?;
        statements.append(entry)?;
    }
    Ok(statements)
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(facts_of_query, module)?)
}
