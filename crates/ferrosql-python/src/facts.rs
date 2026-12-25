//! `ferrosql.query_facts` over `ferrosql_core::facts`.

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::facts::{TableRef, query_facts};
use ferrosql_core::redact::redact_node;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use crate::api::resolve;
use crate::errors::to_py;

/// Nodes of predicates written out, in all: nested subqueries repeat one another.
const MAX_WRITTEN: usize = 1_000_000;

fn table<'py>(py: Python<'py>, table: &TableRef) -> PyResult<Bound<'py, PyTuple>> {
    (&table.catalog, &table.db, &table.name).into_pyobject(py)
}

fn tables<'py>(py: Python<'py>, found: &[TableRef]) -> PyResult<Bound<'py, PyList>> {
    let found: PyResult<Vec<_>> = found.iter().map(|t| table(py, t)).collect();
    PyList::new(py, found?)
}

/// The SQL of a condition; `None` if it cannot be written in full.
fn render(ast: &Ast, node: NodeId, dialect: &Dialect, redact: bool) -> Option<String> {
    if redact {
        return redact_node(ast, node, dialect).ok();
    }
    let mut copy = Ast::new();
    let root = copy.copy_from(ast, node);
    dialect
        .generate_in_place(&mut copy, root, Default::default())
        .ok()
}

/// What each statement of `sql` reads and writes, as dicts. Tables are `(catalog, db, name)`.
/// Where `complete` is false, a table may be missing: `incomplete` says why. The literals in the
/// SQL of the predicates are `?` unless `redact=False`.
#[pyfunction]
#[pyo3(name = "query_facts", signature = (sql, dialect=None, *, redact=true))]
fn facts_of_query<'py>(
    py: Python<'py>,
    sql: &str,
    dialect: Option<&Bound<'_, PyAny>>,
    redact: bool,
) -> PyResult<Bound<'py, PyList>> {
    let dialect = resolve(dialect)?;
    let found = py.detach(|| query_facts(sql, &dialect, |_, _, _| None));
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

    let mut budget = MAX_WRITTEN;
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
            let size = found
                .ast
                .walk(predicate.node, true)
                .take(budget + 1)
                .count();
            let fits = size <= budget;
            budget = budget.saturating_sub(size);
            let written = fits
                .then(|| render(&found.ast, predicate.node, &dialect, redact))
                .flatten();
            entry.set_item("sql", written)?;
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
