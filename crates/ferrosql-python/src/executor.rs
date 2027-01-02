//! Converts values, tables and errors between Python and `ferrosql_core::executor`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, PoisonError};

use ferrosql_core::ast::{Ast, DTYPES, NodeId};
use ferrosql_core::executor::{
    Clock, Data, ExecuteError as Failure, ExecuteOptions, Function, PyError, PyErrorKind,
    PythonExecutor, StepError, Table, Tables, Temporal, Value, execute, execute_expression,
};
use ferrosql_core::optimizer::schema::Mapping;
use ferrosql_core::planner::{Plan, StepKind};
use pyo3::exceptions::{
    PyAssertionError, PyAttributeError, PyIndexError, PyKeyError, PyNameError,
    PyNotImplementedError, PyOverflowError, PySyntaxError, PyTypeError, PyValueError,
    PyZeroDivisionError,
};
use pyo3::prelude::*;
use pyo3::sync::MutexExt;
use pyo3::types::{
    PyBool, PyComplex, PyDict, PyFloat, PyFrozenSet, PyInt, PyList, PySet, PyString, PyTuple,
};

use super::{DTYPE_MEMBERS, Nesting, Node, handle, wrap};
use crate::api::{emit_logs, named, resolve};
use crate::errors::{ExecuteError, to_py};

/// Proleptic ordinal of 1970-01-01, as Python's `toordinal` counts days.
const EPOCH_ORDINAL: i64 = 719_163;

thread_local! {
    /// What the last custom function raised, to come out as the cause.
    static RAISED: RefCell<Option<PyErr>> = const { RefCell::new(None) };
}

struct RaisedGuard;

impl RaisedGuard {
    fn enter() -> Self {
        RAISED.take();
        Self
    }
}

impl Drop for RaisedGuard {
    fn drop(&mut self) {
        RAISED.take();
    }
}

fn micros(delta: &Bound<'_, PyAny>) -> PyResult<i128> {
    let part = |name: &str| -> PyResult<i128> { delta.getattr(name)?.extract() };
    Ok((part("days")? * 86_400 + part("seconds")?) * 1_000_000 + part("microseconds")?)
}

fn clock(value: &Bound<'_, PyAny>) -> PyResult<Clock> {
    let part = |name: &str| -> PyResult<i64> { value.getattr(name)?.extract() };
    let seconds = (part("hour")? * 60 + part("minute")?) * 60 + part("second")?;
    let offset = value.call_method0("utcoffset")?;
    let offset = match offset.is_none() {
        true => None,
        false => Some(micros(&offset)? as i64),
    };
    Ok(Clock {
        micros: seconds * 1_000_000 + part("microsecond")?,
        offset,
    })
}

/// A Python object as the value a query works with.
fn to_value(object: &Bound<'_, PyAny>) -> PyResult<Value> {
    ferrosql_core::helper::maybe_grow(|| {
        let _nesting = Nesting::enter()?;
        let py = object.py();
        if object.is_none() {
            return Ok(Value::None);
        }
        if let Ok(value) = object.cast::<PyBool>() {
            return Ok(Value::Bool(value.is_true()));
        }
        if object.cast::<PyInt>().is_ok() {
            return Ok(Value::Int(object.extract()?));
        }
        if let Ok(value) = object.cast::<PyFloat>() {
            return Ok(Value::Float(value.value()));
        }
        if let Ok(value) = object.cast::<PyString>() {
            return Ok(Value::from(&*value.to_cow()?));
        }
        if let Ok(value) = object.cast::<PyComplex>() {
            return Ok(Value::Complex(value.real(), value.imag()));
        }
        let items = |object: &Bound<'_, PyAny>| -> PyResult<Rc<[Value]>> {
            object.try_iter()?.map(|item| to_value(&item?)).collect()
        };
        if object.cast::<PyList>().is_ok() {
            return Ok(Value::List(items(object)?));
        }
        if object.cast::<PyTuple>().is_ok() {
            return Ok(Value::Tuple(items(object)?));
        }
        if object.cast::<PySet>().is_ok() || object.cast::<PyFrozenSet>().is_ok() {
            return Ok(Value::Set(items(object)?));
        }
        if let Ok(dict) = object.cast::<PyDict>() {
            let entries = dict
                .iter()
                .map(|(key, value)| Ok((to_value(&key)?, to_value(&value)?)));
            return Ok(Value::Dict(entries.collect::<PyResult<_>>()?));
        }
        if let Some(members) = DTYPE_MEMBERS.get(py)
            && let Some(at) = members.iter().position(|member| object.is(member))
        {
            return Ok(Value::DType(DTYPES[at].0));
        }
        let datetime = py.import("datetime")?;
        let is = |name: &str| object.is_instance(&datetime.getattr(name)?);
        // A datetime is also a date
        if is("date")? {
            let ordinal: i64 = object.call_method0("toordinal")?.extract()?;
            let clock = is("datetime")?.then(|| clock(object)).transpose()?;
            return Ok(Value::Temporal(Temporal {
                days: ordinal - EPOCH_ORDINAL,
                clock,
            }));
        }
        if is("time")? {
            return Ok(Value::Time(clock(object)?));
        }
        if is("timedelta")? {
            return Ok(Value::Delta(micros(object)?));
        }
        let kind = object.get_type();
        if kind.module()? == "numpy" {
            let name = kind.name()?.to_string();
            if name.starts_with("bool") {
                return Ok(Value::Bool(object.is_truthy()?));
            }
            if name.contains("int") {
                return Ok(Value::Int(object.extract()?));
            }
            if name.starts_with("float") {
                return Ok(Value::Float(object.extract()?));
            }
        }
        Err(PyTypeError::new_err(format!(
            "unsupported value in a query: {}",
            kind.name()?
        )))
    })
}

fn py_zone<'py>(py: Python<'py>, offset: Option<i64>) -> PyResult<Bound<'py, PyAny>> {
    let Some(offset) = offset else {
        return Ok(py.None().into_bound(py));
    };
    let datetime = py.import("datetime")?;
    let delta = datetime.getattr("timedelta")?.call1((0, 0, offset))?;
    datetime.getattr("timezone")?.call1((delta,))
}

fn clock_parts(clock: Clock) -> (i64, i64, i64, i64) {
    let seconds = clock.micros / 1_000_000;
    (
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        clock.micros % 1_000_000,
    )
}

fn to_object<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    ferrosql_core::helper::maybe_grow(|| {
        let datetime = || py.import("datetime");
        let all = |items: &[Value]| -> PyResult<Vec<Bound<'py, PyAny>>> {
            items.iter().map(|item| to_object(py, item)).collect()
        };
        Ok(match value {
            Value::None => py.None().into_bound(py),
            Value::Bool(value) => PyBool::new(py, *value).to_owned().into_any(),
            Value::Int(value) => value.into_pyobject(py)?.into_any(),
            Value::Float(value) => PyFloat::new(py, *value).into_any(),
            Value::Complex(re, im) => PyComplex::from_doubles(py, *re, *im).into_any(),
            Value::Str(value) => PyString::new(py, value).into_any(),
            Value::List(items) => PyList::new(py, all(items)?)?.into_any(),
            Value::Tuple(items) => PyTuple::new(py, all(items)?)?.into_any(),
            Value::Set(items) => PySet::new(py, all(items)?)?.into_any(),
            Value::Dict(entries) => {
                let dict = PyDict::new(py);
                for (key, value) in entries.iter() {
                    dict.set_item(to_object(py, key)?, to_object(py, value)?)?;
                }
                dict.into_any()
            }
            Value::Temporal(t) => {
                let (year, month, day) = t.civil();
                match t.clock {
                    None => datetime()?.getattr("date")?.call1((year, month, day))?,
                    Some(clock) => {
                        let (hour, minute, second, micro) = clock_parts(clock);
                        let zone = py_zone(py, clock.offset)?;
                        datetime()?
                            .getattr("datetime")?
                            .call1((year, month, day, hour, minute, second, micro, zone))?
                    }
                }
            }
            Value::Time(clock) => {
                let (hour, minute, second, micro) = clock_parts(*clock);
                let zone = py_zone(py, clock.offset)?;
                datetime()?
                    .getattr("time")?
                    .call1((hour, minute, second, micro, zone))?
            }
            Value::Delta(micros) => datetime()?.getattr("timedelta")?.call1((0, 0, *micros))?,
            Value::Reverse(inner) => to_object(py, inner)?,
            Value::DType(dtype) => DTYPE_MEMBERS
                .get(py)
                .and_then(|members| members.get(*dtype as usize))
                .map_or_else(|| py.None(), |member| member.clone_ref(py))
                .into_bound(py),
        })
    })
}

/// The exception of a kind, as the cause of an `ExecuteError`.
fn exception(kind: PyErrorKind, message: String) -> PyErr {
    match kind {
        PyErrorKind::Attribute => PyAttributeError::new_err(message),
        PyErrorKind::Execute => ExecuteError::new_err(message),
        PyErrorKind::Index => PyIndexError::new_err(message),
        PyErrorKind::Key => PyKeyError::new_err(message),
        PyErrorKind::Name => PyNameError::new_err(message),
        PyErrorKind::NotImplemented => PyNotImplementedError::new_err(message),
        PyErrorKind::Overflow => PyOverflowError::new_err(message),
        PyErrorKind::Syntax => PySyntaxError::new_err(message),
        PyErrorKind::Type => PyTypeError::new_err(message),
        PyErrorKind::Value => PyValueError::new_err(message),
        PyErrorKind::ZeroDivision => PyZeroDivisionError::new_err(message),
    }
}

/// What a custom function raised, else the exception of the core.
fn cause_of(cause: PyError) -> PyErr {
    RAISED
        .take()
        .unwrap_or_else(|| exception(cause.kind, cause.message))
}

fn step_error(py: Python<'_>, error: StepError) -> PyErr {
    let raised = ExecuteError::new_err(error.message);
    raised.set_cause(py, Some(cause_of(error.cause)));
    raised
}

fn functions(env: &Bound<'_, PyDict>) -> PyResult<Vec<(String, Function)>> {
    env.iter()
        .map(|(name, callable)| {
            let callable = callable.unbind();
            let function: Function = Rc::new(move |args: &[Value]| {
                Python::attach(|py| {
                    let args = args
                        .iter()
                        .map(|arg| to_object(py, arg))
                        .collect::<PyResult<Vec<_>>>()?;
                    let result = callable.bind(py).call1(PyTuple::new(py, args)?)?;
                    to_value(&result)
                })
                .map_err(|error: PyErr| {
                    let message = error.to_string();
                    RAISED.set(Some(error));
                    PyError {
                        kind: PyErrorKind::Execute,
                        message,
                    }
                })
            });
            Ok((name.extract()?, function))
        })
        .collect()
}

/// `executor.table.Table`. It keeps the Python rows, so that it can change threads, and
/// converts them when a query reads it.
#[pyclass(name = "Table", module = "ferrosql.executor.table", frozen, subclass)]
struct PyTable {
    columns: Vec<String>,
    rows: Py<PyList>,
}

impl PyTable {
    fn from_core(py: Python<'_>, table: &Table) -> PyResult<Self> {
        let rows = table
            .rows()
            .iter()
            .map(|row| {
                let values = row
                    .iter()
                    .map(|value| to_object(py, value))
                    .collect::<PyResult<Vec<_>>>()?;
                PyTuple::new(py, values)
            })
            .collect::<PyResult<Vec<_>>>()?;
        Ok(Self {
            columns: table.columns().to_vec(),
            rows: PyList::new(py, rows)?.unbind(),
        })
    }

    fn core(&self, py: Python<'_>) -> PyResult<Table> {
        let mut table = Table::new(self.columns.clone());
        for row in self.rows.bind(py).iter() {
            let values = row
                .try_iter()?
                .map(|value| to_value(&value?))
                .collect::<PyResult<Vec<_>>>()?;
            table
                .append(values)
                .map_err(|error| PyAssertionError::new_err(error.to_string()))?;
        }
        Ok(table)
    }

    // py: executor/table.py::Table.append
    fn check(&self, row: &Bound<'_, PyAny>) -> PyResult<()> {
        match row.len()? == self.columns.len() {
            true => Ok(()),
            false => Err(PyAssertionError::new_err(())),
        }
    }
}

#[pymethods]
impl PyTable {
    #[new]
    #[pyo3(signature = (columns, rows=None))]
    fn new(
        py: Python<'_>,
        columns: &Bound<'_, PyAny>,
        rows: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let columns = columns
            .try_iter()?
            .map(|column| column?.extract())
            .collect::<PyResult<Vec<String>>>()?;
        let rows = match rows.filter(|rows| !rows.is_none()) {
            None => PyList::empty(py),
            Some(rows) => match rows.cast::<PyList>() {
                Ok(list) => list.clone(),
                Err(_) => PyList::new(py, rows.try_iter()?.collect::<PyResult<Vec<_>>>()?)?,
            },
        };
        let table = Self {
            columns,
            rows: rows.clone().unbind(),
        };
        for row in rows.iter() {
            table.check(&row)?;
        }
        Ok(table)
    }

    #[getter]
    fn columns<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, &self.columns)
    }

    #[getter]
    fn rows(&self, py: Python<'_>) -> Py<PyList> {
        self.rows.clone_ref(py)
    }

    fn append(&self, row: &Bound<'_, PyAny>) -> PyResult<()> {
        self.check(row)?;
        self.rows.bind(row.py()).append(row)
    }

    fn pop(&self, py: Python<'_>) -> PyResult<()> {
        self.rows.bind(py).call_method0("pop")?;
        Ok(())
    }

    fn to_pylist<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyDict>>> {
        self.rows
            .bind(py)
            .iter()
            .map(|row| {
                let dict = PyDict::new(py);
                for (column, value) in self.columns.iter().zip(row.try_iter()?) {
                    dict.set_item(column, value?)?;
                }
                Ok(dict)
            })
            .collect()
    }

    #[getter]
    fn width(&self) -> usize {
        self.columns.len()
    }

    fn __len__(&self, py: Python<'_>) -> usize {
        self.rows.bind(py).len()
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let rows = PyList::new(py, self.to_pylist(py)?)?;
        Ok(rows.try_iter()?.into_any())
    }

    fn __getitem__<'py>(&self, py: Python<'py>, index: isize) -> PyResult<Bound<'py, PyDict>> {
        let mut rows = self.to_pylist(py)?;
        let at = match index < 0 {
            true => index + rows.len() as isize,
            false => index,
        };
        match usize::try_from(at).ok().filter(|&at| at < rows.len()) {
            Some(at) => Ok(rows.swap_remove(at)),
            None => Err(PyIndexError::new_err("list index out of range")),
        }
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.core(py)?.to_string())
    }

    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
        let py = slf.py();
        let columns = slf.get().columns(py)?.into_any();
        let rows = slf.get().rows(py).into_bound(py).into_any();
        Ok((
            slf.get_type().into_any(),
            PyTuple::new(py, [columns, rows])?,
        ))
    }
}

/// The `tables=` argument: `Table`s, lists of dicts, or dicts of those.
fn data(tables: &Bound<'_, PyDict>) -> PyResult<Vec<(String, Data)>> {
    ferrosql_core::helper::maybe_grow(|| {
        let _nesting = Nesting::enter()?;
        tables
            .iter()
            .map(|(name, table)| {
                let value = if let Ok(nested) = table.cast::<PyDict>() {
                    Data::Nested(data(nested)?)
                } else if let Ok(table) = table.cast::<PyTable>() {
                    Data::Table(table.get().core(table.py())?)
                } else {
                    let records = table.try_iter()?.map(|row| {
                        let row = row?.cast_into::<PyDict>()?;
                        row.iter()
                            .map(|(column, value)| Ok((column.extract()?, to_value(&value)?)))
                            .collect::<PyResult<Vec<_>>>()
                    });
                    Data::Records(records.collect::<PyResult<_>>()?)
                };
                Ok((name.extract()?, value))
            })
            .collect()
    })
}

/// The `schema=` dict; a data type node is written as its SQL.
fn schema(
    entries: &Bound<'_, PyDict>,
    dialect: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<(String, Mapping)>> {
    ferrosql_core::helper::maybe_grow(|| {
        let _nesting = Nesting::enter()?;
        entries
            .iter()
            .map(|(key, value)| {
                let value = if let Ok(nested) = value.cast::<PyDict>() {
                    Mapping::Dict(schema(nested, dialect)?)
                } else if let Ok(node) = value.cast::<Node>() {
                    let dialect = resolve(dialect)?;
                    let sql = handle(node)?.with(&[], |tree, id, _| {
                        dialect.generate(tree.ast, id, Default::default())
                    });
                    Mapping::Type(sql.map_err(|error| to_py(value.py(), &error))?)
                } else if let Ok(sql) = value.cast::<PyString>() {
                    Mapping::Type(sql.to_cow()?.into_owned())
                } else {
                    Mapping::Other
                };
                Ok((key.str()?.to_string(), value))
            })
            .collect()
    })
}

/// A tree of its own holding a copy of the node.
fn copied(node: &Bound<'_, Node>) -> PyResult<(Ast, NodeId)> {
    Ok(handle(node)?.with(&[], |tree, id, _| {
        let mut ast = Ast::new();
        let root = ast.copy_from(tree.ast, id);
        (ast, root)
    }))
}

#[pyfunction]
#[pyo3(signature = (sql, mapping, dialect, tables, env))]
fn _execute<'py>(
    py: Python<'py>,
    sql: &Bound<'py, PyAny>,
    mapping: Option<&Bound<'py, PyDict>>,
    dialect: Option<&Bound<'py, PyAny>>,
    tables: Option<&Bound<'py, PyDict>>,
    env: &Bound<'py, PyDict>,
) -> PyResult<PyTable> {
    let dialect_named = dialect.map(named).transpose()?;
    let spec = match dialect_named.as_ref().filter(|dialect| !dialect.is_none()) {
        None => String::new(),
        Some(found) => match found.cast::<PyString>() {
            Ok(name) => name.to_cow()?.into_owned(),
            Err(_) => found.getattr("_spec")?.extract()?,
        },
    };
    // The core's executor takes a name, so what a subclass changes would be lost
    if resolve(dialect)?.is_custom() {
        let message = "not ported: execute with a custom dialect's overrides";
        return Err(PyNotImplementedError::new_err(message));
    }
    let mut options = ExecuteOptions::default();
    options.schema = mapping
        .map(|mapping| schema(mapping, dialect))
        .transpose()?
        .unwrap_or_default();
    options.dialect = spec;
    options.tables = tables.map(data).transpose()?.unwrap_or_default();
    options.functions = functions(env)?;
    let _raised = RaisedGuard::enter();
    let result = match sql.cast::<Node>() {
        Ok(node) => {
            let (mut ast, root) = copied(node)?;
            execute_expression(&mut ast, root, options)
        }
        Err(_) => execute(&sql.extract::<String>()?, options),
    };
    emit_logs(py)?;
    match result {
        Ok(table) => PyTable::from_core(py, &table),
        Err(Failure::Sqlglot(error)) => Err(to_py(py, &error)),
        Err(Failure::Step(error)) => Err(step_error(py, error)),
        Err(error) => Err(ExecuteError::new_err(error.to_string())),
    }
}

/// `executor.table.Tables`.
///
/// It keeps the Python objects, as `Table` does, so that it can change threads.
// ponytail: each use converts the rows again; make the core's values `Send` if that shows up
#[pyclass(name = "Tables", module = "ferrosql.executor.table", frozen)]
struct PyTables {
    tables: Py<PyDict>,
    dialect: Option<Py<PyAny>>,
}

impl PyTables {
    fn core(&self, py: Python<'_>) -> PyResult<Tables> {
        let dialect = resolve(self.dialect.as_ref().map(|found| found.bind(py)))?;
        Tables::new(data(self.tables.bind(py))?, &dialect).map_err(|error| to_py(py, &error))
    }
}

/// A copy of the dicts of `tables=`, with iterators read into lists so they can be read again.
fn kept<'py>(tables: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyDict>> {
    ferrosql_core::helper::maybe_grow(|| {
        let _nesting = Nesting::enter()?;
        let py = tables.py();
        let found = PyDict::new(py);
        for (name, table) in tables.iter() {
            let table = if let Ok(nested) = table.cast::<PyDict>() {
                kept(nested)?.into_any()
            } else if table.cast::<PyTable>().is_ok() {
                table
            } else {
                let rows = table.try_iter()?.collect::<PyResult<Vec<_>>>()?;
                PyList::new(py, rows)?.into_any()
            };
            found.set_item(name, table)?;
        }
        Ok(found)
    })
}

#[pymethods]
impl PyTables {
    #[new]
    #[pyo3(signature = (tables, dialect=None))]
    fn new(tables: &Bound<'_, PyDict>, dialect: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let found = Self {
            tables: kept(tables)?.unbind(),
            dialect: dialect.map(|found| found.clone().unbind()),
        };
        found.core(tables.py())?;
        Ok(found)
    }

    fn find(&self, table: &Bound<'_, Node>) -> PyResult<Option<PyTable>> {
        let parts = handle(table)?.with(&[], |tree, id, _| {
            ["this", "db", "catalog"]
                .map(|key| tree.ast.text(id, key).to_owned())
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
        });
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        let py = table.py();
        let found = self.core(py)?.find(&parts);
        let found = found.map_err(|error| to_py(py, &error))?;
        found
            .map(|found| PyTable::from_core(py, &found))
            .transpose()
    }
}

/// `planner.Plan`: the steps and the tree they point into.
#[pyclass(name = "_Plan", subclass, frozen)]
struct PyPlan {
    ast: Mutex<Ast>,
    plan: Plan,
}

impl PyPlan {
    /// No Python code may run while this is locked.
    fn ast(&self, py: Python<'_>) -> MutexGuard<'_, Ast> {
        let found = self.ast.lock_py_attached(py);
        found.unwrap_or_else(PoisonError::into_inner)
    }

    fn copy<'py>(&self, py: Python<'py>, id: NodeId) -> PyResult<Bound<'py, Node>> {
        let mut ast = Ast::new();
        let root = ast.copy_from(&self.ast(py), id);
        wrap(py, &ferrosql_core::ast::Handle::new(ast, root))
    }
}

#[pymethods]
impl PyPlan {
    #[new]
    fn new(expression: &Bound<'_, Node>) -> PyResult<Self> {
        let (mut ast, root) = copied(expression)?;
        let plan = Plan::new(&mut ast, root).map_err(|error| to_py(expression.py(), &error))?;
        Ok(Self {
            ast: Mutex::new(ast),
            plan,
        })
    }

    /// A copy of the planned expression.
    #[getter]
    fn expression<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, Node>> {
        self.copy(py, self.plan.expression)
    }

    /// The root's index, and every step with copies of its expressions.
    fn _steps<'py>(&self, py: Python<'py>) -> PyResult<(usize, Vec<Bound<'py, PyDict>>)> {
        let copy = |id: NodeId| self.copy(py, id);
        let copies = |ids: &[NodeId]| ids.iter().map(|&id| copy(id)).collect::<PyResult<Vec<_>>>();
        let steps = self
            .plan
            .steps
            .iter()
            .map(|step| {
                let found = PyDict::new(py);
                found.set_item("name", &step.name)?;
                found.set_item("type_name", step.type_name())?;
                found.set_item("projections", copies(&step.projections)?)?;
                found.set_item("condition", step.condition.map(copy).transpose()?)?;
                found.set_item("limit", step.limit)?;
                found.set_item("offset", step.offset)?;
                found.set_item("dependencies", &step.dependencies)?;
                found.set_item("dependents", &step.dependents)?;
                match &step.kind {
                    StepKind::Scan { source } => {
                        found.set_item("source", source.map(copy).transpose()?)?;
                    }
                    StepKind::Join { source_name, joins } => {
                        found.set_item("source_name", source_name)?;
                        let named = PyDict::new(py);
                        for (name, join) in joins {
                            let entry = PyDict::new(py);
                            entry.set_item("side", &join.side)?;
                            entry.set_item("join_key", copies(&join.join_key)?)?;
                            entry.set_item("source_key", copies(&join.source_key)?)?;
                            entry.set_item("condition", copy(join.condition)?)?;
                            named.set_item(name, entry)?;
                        }
                        found.set_item("joins", named)?;
                    }
                    StepKind::Aggregate {
                        aggregations,
                        operands,
                        group,
                        source,
                    } => {
                        found.set_item("aggregations", copies(aggregations)?)?;
                        found.set_item("operands", PyTuple::new(py, copies(operands)?)?)?;
                        let named = PyDict::new(py);
                        for (name, id) in group {
                            named.set_item(name, copy(*id)?)?;
                        }
                        found.set_item("group", named)?;
                        found.set_item("source", source)?;
                    }
                    StepKind::Sort { key } => found.set_item("key", copies(key)?)?,
                    StepKind::SetOperation {
                        left,
                        right,
                        distinct,
                        ..
                    } => {
                        found.set_item("left", left)?;
                        found.set_item("right", right)?;
                        found.set_item("distinct", distinct)?;
                    }
                }
                Ok(found)
            })
            .collect::<PyResult<_>>()?;
        Ok((self.plan.root, steps))
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let found = self.plan.to_s(&mut self.ast(py));
        found.map_err(|error| to_py(py, &error))
    }
}

/// `executor.python.PythonExecutor`.
#[pyclass(name = "_PythonExecutor", subclass, frozen)]
struct PyExecutor {
    env: Py<PyDict>,
    tables: Option<Py<PyTables>>,
    subquery_runs: Mutex<Vec<usize>>,
}

impl PyExecutor {
    fn tables(&self, py: Python<'_>) -> PyResult<Tables> {
        match &self.tables {
            Some(tables) => tables.get().core(py),
            None => Ok(Tables::default()),
        }
    }

    fn runs(&self, py: Python<'_>) -> MutexGuard<'_, Vec<usize>> {
        let found = self.subquery_runs.lock_py_attached(py);
        found.unwrap_or_else(PoisonError::into_inner)
    }
}

#[pymethods]
impl PyExecutor {
    #[new]
    #[pyo3(signature = (env, tables=None))]
    fn new(env: Py<PyDict>, tables: Option<&Bound<'_, PyTables>>) -> Self {
        Self {
            env,
            tables: tables.map(|tables| tables.clone().unbind()),
            subquery_runs: Mutex::default(),
        }
    }

    fn execute(&self, py: Python<'_>, plan: &Bound<'_, PyPlan>) -> PyResult<PyTable> {
        let functions = functions(self.env.bind(py))?;
        let plan = plan.get();
        // A copy, so that the plan stays usable while custom functions run
        let mut ast = plan.ast(py).clone();
        let mut executor = PythonExecutor::new(&mut ast, self.tables(py)?);
        for (name, function) in functions {
            executor.set_function(name, function);
        }
        let _raised = RaisedGuard::enter();
        let result = executor.execute(&plan.plan);
        *self.runs(py) = executor.subquery_runs();
        emit_logs(py)?;
        match result {
            Ok(table) => PyTable::from_core(py, &table),
            Err(error) => Err(step_error(py, error)),
        }
    }

    /// `context({}).eval(generate(expression))`.
    fn _eval<'py>(&self, expression: &Bound<'py, Node>) -> PyResult<Bound<'py, PyAny>> {
        let py = expression.py();
        let functions = functions(self.env.bind(py))?;
        let (mut ast, root) = copied(expression)?;
        let mut executor = PythonExecutor::new(&mut ast, self.tables(py)?);
        for (name, function) in functions {
            executor.set_function(name, function);
        }
        let _raised = RaisedGuard::enter();
        let value = executor.evaluate(root).map_err(cause_of)?;
        to_object(py, &value)
    }

    /// By subquery: its plan, and a cache with one entry per run.
    #[getter]
    fn _subquery_plans<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let plans = PyDict::new(py);
        let found = self.runs(py).clone();
        for (i, runs) in found.into_iter().enumerate() {
            plans.set_item(
                i,
                (py.None(), (0..runs).map(|_| py.None()).collect::<Vec<_>>()),
            )?;
        }
        Ok(plans)
    }
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    // `Table` is taken by the expression class
    module.add("Table_", module.py().get_type::<PyTable>())?;
    module.add_class::<PyTables>()?;
    module.add_class::<PyPlan>()?;
    module.add_class::<PyExecutor>()?;
    module.add_function(wrap_pyfunction!(_execute, module)?)
}
