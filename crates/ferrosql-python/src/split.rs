//! `iter_statements`: `ferrosql_core::split` over Python types. sqlglot has none.

use std::fs::File;
use std::io::{BufRead, BufReader, Cursor};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use ferrosql_core::split::{self, Statements, statements};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};

use crate::api::{emit_logs, parser_options, resolve};
use crate::errors::to_py;
use crate::expressions::wrap_roots;

/// One statement of a script: its UTF-8 byte span, first line and text, then either the parsed
/// `expressions` (as `parse` gives them) or the `error` of parsing them.
#[pyclass(frozen, get_all, module = "ferrosql")]
struct Statement {
    start: usize,
    end: usize,
    line: usize,
    sql: String,
    expressions: Py<PyList>,
    error: Option<Py<PyAny>>,
}

#[pyclass(frozen, module = "ferrosql")]
struct StatementIterator(Mutex<Statements<Box<dyn BufRead + Send>>>);

#[pymethods]
impl StatementIterator {
    fn __iter__(this: PyRef<'_, Self>) -> PyRef<'_, Self> {
        this
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Statement>> {
        let next = py.detach(|| self.0.lock().unwrap_or_else(PoisonError::into_inner).next());
        emit_logs(py)?;
        let Some(found) = next else { return Ok(None) };
        let split::Statement {
            span,
            line,
            sql,
            trees,
        } = found?;
        let (expressions, error) = match trees {
            Ok((ast, roots)) => (wrap_roots(py, ast, &roots)?, None),
            Err(error) => (Vec::new(), Some(to_py(py, &error))),
        };
        Ok(Some(Statement {
            start: span.start,
            end: span.end,
            line,
            sql,
            expressions: PyList::new(py, expressions)?.unbind(),
            error: error.map(|error| error.into_value(py).into_any()),
        }))
    }
}

/// The statements of `source`, one at a time: SQL text, or the path (`os.PathLike`) of a file which
/// is read as it goes. `threads` parse (0: one per CPU). Keywords are those of `parse`.
#[pyfunction]
#[pyo3(signature = (source, read=None, *, threads=1, **opts))]
fn iter_statements(
    source: &Bound<'_, PyAny>,
    read: Option<&Bound<'_, PyAny>>,
    threads: usize,
    opts: Option<&Bound<'_, PyDict>>,
) -> PyResult<StatementIterator> {
    let dialect = resolve(read)?;
    if dialect.user.is_some() {
        return Err(PyValueError::new_err(
            "custom dialects cannot be read statement by statement",
        ));
    }
    let reader: Box<dyn BufRead + Send> = match source.cast::<PyString>() {
        Ok(sql) => Box::new(Cursor::new(sql.to_cow()?.into_owned())),
        Err(_) => Box::new(BufReader::new(File::open(source.extract::<PathBuf>()?)?)),
    };
    let found = statements(dialect, reader, parser_options(opts)?);
    let found = found.map_err(|error| to_py(source.py(), &error))?;
    Ok(StatementIterator(Mutex::new(found.threads(threads))))
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<Statement>()?;
    module.add_function(wrap_pyfunction!(iter_statements, module)?)
}
