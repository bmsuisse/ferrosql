//! Batch, cached and async entry points over `ferrosql_core::batch` and `ferrosql_core::tokio`.

use std::borrow::Borrow;
use std::sync::{Arc, LazyLock};

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::batch::{self, Outcome, parallel_arc};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::optimizer::schema::MappingSchema;
use ferrosql_core::tokio::Pool;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::pybacked::PyBackedStr;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};

use crate::api::{emit_logs, generator_options, parser_options, resolve, transpile_settings};
use crate::code;
use crate::errors::to_py;
use crate::expressions::{with_schema, wrap_roots};

/// What one item of a batch gives Python: the logs of its call, then its value or its exception.
pub(crate) fn item<'py, T>(
    py: Python<'py>,
    result: Result<T, &SqlglotError>,
    return_errors: bool,
    convert: impl FnOnce(T) -> PyResult<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    emit_logs(py)?;
    match result {
        Ok(found) => convert(found),
        Err(error) => {
            let error = to_py(py, error);
            match return_errors {
                true => Ok(error.into_value(py).into_bound(py).into_any()),
                false => Err(error),
            }
        }
    }
}

fn list<'py, T, O: Borrow<Outcome<T>>>(
    py: Python<'py>,
    outcomes: &[O],
    return_errors: bool,
    convert: impl Fn(&T) -> PyResult<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let items = outcomes.iter().map(|outcome| {
        item(
            py,
            outcome.borrow().replay().as_ref(),
            return_errors,
            &convert,
        )
    });
    PyList::new(py, items.collect::<PyResult<Vec<_>>>()?)
}

fn sqls_to_py<'py>(py: Python<'py>, found: &[String]) -> PyResult<Bound<'py, PyAny>> {
    Ok(PyList::new(py, found)?.into_any())
}

fn sql_to_py<'py>(py: Python<'py>, found: &str) -> PyResult<Bound<'py, PyAny>> {
    Ok(PyString::new(py, found).into_any())
}

/// `None` for a dialect with overrides, which batches and caches leave to the serial functions.
fn transpiler(
    py: Python<'_>,
    read: Option<&Bound<'_, PyAny>>,
    write: Option<&Bound<'_, PyAny>>,
    identity: bool,
    error_level: Option<&Bound<'_, PyAny>>,
    opts: Option<&Bound<'_, PyDict>>,
    cache: usize,
) -> PyResult<Option<batch::Transpiler>> {
    let (read, write, parser) = transpile_settings(read, write, identity, error_level)?;
    if read.user.is_some() || write.user.is_some() {
        return Ok(None);
    }
    let options = generator_options(py, opts)?;
    let found = batch::Transpiler::new(read, write, parser, options, cache);
    found.map(Some).map_err(|error| to_py(py, &error))
}

/// `None` as for [`transpiler`], and for a schema that calls back into Python.
fn optimizer(
    schema: Option<&Bound<'_, PyAny>>,
    dialect: Option<&Bound<'_, PyAny>>,
    py: Python<'_>,
    cache: usize,
) -> PyResult<Option<batch::Optimizer>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("dialect", dialect)?;
    let found = py.import("ferrosql.schema")?;
    let found = found.call_method("ensure_schema", (schema,), Some(&kwargs))?;
    let dialect = resolve(dialect)?;
    let schema: MappingSchema = with_schema(&found, false, |schema| Ok(schema.clone()))?;
    if dialect.user.is_some() || schema.dialect.user.is_some() || schema.host.is_some() {
        return Ok(None);
    }
    let found = batch::Optimizer::new(dialect, schema, cache);
    found.map(Some).map_err(|error| to_py(py, &error))
}

fn refused() -> PyErr {
    PyValueError::new_err("custom dialects and schemas cannot be cached")
}

/// `transpile` with settled settings, and a result cache if `cache` is above 0.
#[pyclass(frozen, module = "ferrosql")]
struct Transpiler(Arc<batch::Transpiler>);

#[pymethods]
impl Transpiler {
    #[new]
    #[pyo3(signature = (read=None, write=None, identity=true, error_level=None, *, cache=0, **opts))]
    fn new(
        py: Python<'_>,
        read: Option<&Bound<'_, PyAny>>,
        write: Option<&Bound<'_, PyAny>>,
        identity: bool,
        error_level: Option<&Bound<'_, PyAny>>,
        cache: usize,
        opts: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let found = transpiler(py, read, write, identity, error_level, opts, cache)?;
        found.map(|t| Self(Arc::new(t))).ok_or_else(refused)
    }

    fn transpile<'py>(&self, py: Python<'py>, sql: &str) -> PyResult<Bound<'py, PyAny>> {
        // Warm uncontended cache hits avoid releasing and re-acquiring the GIL.
        let outcome = match self.0.try_get_cached(sql) {
            Some(found) if !found.has_logs() => {
                return match found.result() {
                    Ok(found) => sqls_to_py(py, found),
                    Err(error) => Err(to_py(py, error)),
                };
            }
            Some(found) => found,
            None => py.detach(|| self.0.transpile(sql)),
        };
        item(py, outcome.replay().as_ref(), false, |found| {
            sqls_to_py(py, found)
        })
    }

    #[pyo3(signature = (sqls, *, threads=0, return_errors=false))]
    fn transpile_many<'py>(
        &self,
        py: Python<'py>,
        sqls: Vec<PyBackedStr>,
        threads: usize,
        return_errors: bool,
    ) -> PyResult<Bound<'py, PyList>> {
        let transpiler = Arc::clone(&self.0);
        let sqls: Arc<[PyBackedStr]> = sqls.into();
        let outcomes =
            py.detach(|| parallel_arc(sqls, threads, move |sql| transpiler.transpile(sql)));
        list(py, &outcomes, return_errors, |found| sqls_to_py(py, found))
    }
}

/// `optimize(sql).sql(dialect)` against one schema, and a result cache if `cache` is above 0.
#[pyclass(frozen, module = "ferrosql")]
struct Optimizer(Arc<batch::Optimizer>);

#[pymethods]
impl Optimizer {
    #[new]
    #[pyo3(signature = (schema=None, dialect=None, *, cache=0))]
    fn new(
        py: Python<'_>,
        schema: Option<&Bound<'_, PyAny>>,
        dialect: Option<&Bound<'_, PyAny>>,
        cache: usize,
    ) -> PyResult<Self> {
        let found = optimizer(schema, dialect, py, cache)?;
        found.map(|o| Self(Arc::new(o))).ok_or_else(refused)
    }

    fn optimize<'py>(&self, py: Python<'py>, sql: &str) -> PyResult<Bound<'py, PyAny>> {
        let outcome = match self.0.try_get_cached(sql) {
            Some(found) if !found.has_logs() => {
                return match found.result() {
                    Ok(found) => sql_to_py(py, found),
                    Err(error) => Err(to_py(py, error)),
                };
            }
            Some(found) => found,
            None => py.detach(|| self.0.optimize(sql)),
        };
        item(py, outcome.replay().as_ref(), false, |found| {
            sql_to_py(py, found)
        })
    }

    #[pyo3(signature = (sqls, *, threads=0, return_errors=false))]
    fn optimize_many<'py>(
        &self,
        py: Python<'py>,
        sqls: Vec<PyBackedStr>,
        threads: usize,
        return_errors: bool,
    ) -> PyResult<Bound<'py, PyList>> {
        let optimizer = Arc::clone(&self.0);
        let sqls: Arc<[PyBackedStr]> = sqls.into();
        let outcomes =
            py.detach(|| parallel_arc(sqls, threads, move |sql| optimizer.optimize(sql)));
        list(py, &outcomes, return_errors, |found| sql_to_py(py, found))
    }
}

/// `read`, `write`, `identity` and `error_level` of a `transpile` call.
type Settings<'py> = (
    Option<Bound<'py, PyAny>>,
    Option<Bound<'py, PyAny>>,
    bool,
    Option<Bound<'py, PyAny>>,
);

#[pyfunction]
fn _transpile_many<'py>(
    py: Python<'py>,
    sqls: Vec<PyBackedStr>,
    settings: Settings<'py>,
    threads: usize,
    return_errors: bool,
    opts: &Bound<'py, PyDict>,
) -> PyResult<Option<Bound<'py, PyList>>> {
    let (read, write, identity, error_level) = settings;
    let (read, write) = (read.as_ref(), write.as_ref());
    let error_level = error_level.as_ref();
    let found = transpiler(py, read, write, identity, error_level, Some(opts), 0)?;
    let Some(found) = found else { return Ok(None) };
    let found = Arc::new(found);
    let sqls: Arc<[PyBackedStr]> = sqls.into();
    let outcomes =
        py.detach(|| parallel_arc(sqls, threads, move |sql| found.transpile_uncached(sql)));
    list(py, &outcomes, return_errors, |found| sqls_to_py(py, found)).map(Some)
}

/// `[parse_one(sql, read=read) for sql in sqls]`.
#[pyfunction]
fn _parse_many<'py>(
    py: Python<'py>,
    sqls: Vec<PyBackedStr>,
    read: Option<&Bound<'py, PyAny>>,
    threads: usize,
    return_errors: bool,
    opts: &Bound<'py, PyDict>,
) -> PyResult<Option<Bound<'py, PyList>>> {
    let dialect = resolve(read)?;
    // `schema` types the trees through Python, `into` is read by `parse_one` alone
    if dialect.user.is_some() || opts.contains("schema")? || opts.contains("into")? {
        return Ok(None);
    }
    let options = parser_options(Some(opts))?;
    let dialect = Arc::new(dialect);
    let sqls: Arc<[PyBackedStr]> = sqls.into();
    let outcomes = py.detach(|| {
        parallel_arc(sqls, threads, move |sql| {
            Outcome::of(|| dialect.parse_one(sql, options))
        })
    });
    trees(py, outcomes, return_errors).map(Some)
}

fn trees<'py>(
    py: Python<'py>,
    outcomes: Vec<Outcome<(Ast, NodeId)>>,
    return_errors: bool,
) -> PyResult<Bound<'py, PyList>> {
    let items = outcomes.into_iter().map(|outcome| {
        let (result, mut tree) = match outcome.into_result() {
            Ok(tree) => (Ok(()), Some(tree)),
            Err(error) => (Err(error), None),
        };
        item(py, result.as_ref().copied(), return_errors, |()| {
            let (ast, root) = tree.take().ok_or_else(refused)?;
            let found = wrap_roots(py, ast, &[Some(root)])?.pop().flatten();
            found.ok_or_else(refused)
        })
    });
    PyList::new(py, items.collect::<PyResult<Vec<_>>>()?)
}

/// `None` as for [`optimizer`].
#[pyfunction]
fn _optimize_many<'py>(
    py: Python<'py>,
    sqls: Vec<PyBackedStr>,
    schema: Option<&Bound<'py, PyAny>>,
    dialect: Option<&Bound<'py, PyAny>>,
    threads: usize,
    return_errors: bool,
) -> PyResult<Option<Bound<'py, PyList>>> {
    let Some(found) = optimizer(schema, dialect, py, 0)? else {
        return Ok(None);
    };
    let found = Arc::new(found);
    let sqls: Arc<[PyBackedStr]> = sqls.into();
    let outcomes =
        py.detach(|| parallel_arc(sqls, threads, move |sql| Outcome::of(|| found.tree(sql))));
    trees(py, outcomes, return_errors).map(Some)
}

/// An awaitable for `function(*args, **kwargs)`, run on a tokio blocking thread. The GIL is held
/// only where the function itself holds it. Batches pass `pooled=false` so they do not hold a
/// `POOL` permit while waiting on `WorkPool`.
#[pyfunction]
#[pyo3(signature = (pooled, function, /, *args, **kwargs))]
fn _spawn<'py>(
    py: Python<'py>,
    pooled: bool,
    function: Py<PyAny>,
    args: Py<PyTuple>,
    kwargs: Option<Py<PyDict>>,
) -> PyResult<Bound<'py, PyAny>> {
    static POOL: LazyLock<Pool> = LazyLock::new(|| Pool::new(0));
    let call = move || {
        // `None` while the interpreter shuts down
        Python::try_attach(|py| {
            let kwargs = kwargs.as_ref().map(|kwargs| kwargs.bind(py));
            function.call(py, args, kwargs)
        })
    };
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        let found = if pooled {
            POOL.run(call).await
        } else {
            tokio::task::spawn_blocking(call)
                .await
                .map_err(|error| PyRuntimeError::new_err(format!("batch task failed: {error}")))?
        };
        found.unwrap_or_else(|| Err(PyRuntimeError::new_err("the interpreter is shutting down")))
    })
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        // Jobs run on the blocking threads, which need a main thread's stack for Python callbacks
        builder.worker_threads(1).thread_stack_size(8 << 20);
        pyo3_async_runtimes::tokio::init(builder);
    });
    parent.add_class::<Transpiler>()?;
    parent.add_class::<Optimizer>()?;
    let module = PyModule::new(py, "ferrosql._batch")?;
    for function in [
        wrap_pyfunction!(_transpile_many, &module)?,
        wrap_pyfunction!(_parse_many, &module)?,
        wrap_pyfunction!(_optimize_many, &module)?,
        wrap_pyfunction!(_spawn, &module)?,
    ] {
        module.add_function(function)?;
    }
    for name in ["transpile", "parse", "parse_one"] {
        module.add(name, parent.getattr(name)?)?;
    }
    code::run(py, code::python_file!("batch"), &module.dict())?;
    for name in module.getattr("__all__")?.try_iter()? {
        let name: String = name?.extract()?;
        parent.add(name.as_str(), module.getattr(name.as_str())?)?;
    }
    Ok(())
}
