//! What Python subclasses of `Dialect`, `Parser` and `Generator` override, as the core's
//! [`Overrides`].

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::mem;
use std::rc::Rc;

use ferrosql_core::ast::{Ast, Kind, NodeId, Value};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::generator::{Expressions, Generator, GeneratorOptions, Sql};
use ferrosql_core::overrides::Overrides;
use ferrosql_core::parser::{Parser, Res};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple, PyType};

use crate::errors::to_py;
use crate::expression::Expression;

/// A dialect argument: a name, or a `ferrosql_core.Dialect` subclass.
#[derive(FromPyObject)]
pub enum Target<'py> {
    Name(String),
    Class(Bound<'py, PyType>),
}

/// A dialect, and the Python side of its overrides.
#[derive(Clone)]
pub struct Resolved {
    pub dialect: Dialect,
    user: Option<Rc<PyOverrides>>,
}

impl Resolved {
    /// The exception an override raised during the last call into the core, if any.
    pub fn raise_pending(&self) -> PyResult<()> {
        match self.user.as_ref().and_then(|user| user.error.take()) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

pub fn resolve(py: Python<'_>, target: Option<&Target<'_>>) -> PyResult<Resolved> {
    let get = |name: &str| Dialect::get_or_raise(name).map_err(|error| to_py(py, &error));
    let class = match target {
        None => {
            return Ok(Resolved {
                dialect: get("")?,
                user: None,
            });
        }
        Some(Target::Name(name)) => {
            return Ok(Resolved {
                dialect: get(name)?,
                user: None,
            });
        }
        Some(Target::Class(class)) => class,
    };

    // py: the glue `ferrosql_core.Dialect._overrides` collects the dicts
    let (name, functions, generator, transforms, methods): (
        String,
        Bound<'_, PyDict>,
        Bound<'_, PyType>,
        Bound<'_, PyDict>,
        Bound<'_, PyDict>,
    ) = class.call_method0("_overrides")?.extract()?;

    let kind = |name: &str| {
        Kind::from_name(name)
            .ok_or_else(|| PyValueError::new_err(format!("Unknown expression '{name}'")))
    };
    let mut user = PyOverrides {
        functions: BTreeMap::new(),
        transforms: Vec::new(),
        methods: Vec::new(),
        generator: generator.unbind(),
        error: RefCell::new(None),
    };
    for (key, value) in functions.iter() {
        user.functions.insert(key.extract()?, value.unbind());
    }
    for (key, value) in transforms.iter() {
        let key: String = key.extract()?;
        user.transforms.push((kind(&key)?, value.unbind()));
    }
    for (key, value) in methods.iter() {
        // the key is `cls.key` of the node class
        user.methods.push((key.extract()?, value.unbind()));
    }

    let user = Rc::new(user);
    let mut dialect = get(&name)?;
    dialect.user = Some(Rc::clone(&user) as Rc<dyn Overrides>);
    Ok(Resolved {
        dialect,
        user: Some(user),
    })
}

struct PyOverrides {
    functions: BTreeMap<String, Py<PyAny>>,
    transforms: Vec<(Kind, Py<PyAny>)>,
    /// By `cls.key`.
    methods: Vec<(String, Py<PyAny>)>,
    /// The `Generator` subclass instantiated to call an override.
    generator: Py<PyType>,
    error: RefCell<Option<PyErr>>,
}

impl fmt::Debug for PyOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PyOverrides").finish_non_exhaustive()
    }
}

impl PyOverrides {
    /// Keeps the Python exception for the caller of the core, which gets a stand in.
    fn stash(&self, error: PyErr) -> SqlglotError {
        let message = error.to_string();
        self.error.borrow_mut().get_or_insert(error);
        SqlglotError::Value(message)
    }

    /// Runs `fun(self, expression)` with the generator moved into a Python object.
    fn call(&self, fun: &Py<PyAny>, generator: &mut Generator, id: NodeId) -> Sql {
        Python::attach(|py| {
            let expression = Expression::copy_of(&generator.ast, id);
            let instance = self
                .generator
                .bind(py)
                .call0()
                .and_then(|instance| Ok(instance.cast_into::<PyGenerator>()?))
                .map_err(|error| self.stash(error))?;
            let placeholder = Generator::new(
                generator.dialect.clone(),
                GeneratorOptions::default(),
                Ast::new(),
            )?;
            instance.borrow_mut().inner = Some(mem::replace(generator, placeholder));
            let result = fun
                .bind(py)
                .call1((&instance, expression))
                .and_then(|sql| sql.extract::<String>());
            // Python cannot keep the borrow past the call, so the generator is still there
            let returned = instance
                .try_borrow_mut()
                .ok()
                .and_then(|mut instance| instance.inner.take());
            match returned {
                Some(returned) => *generator = returned,
                None => {
                    return Err(SqlglotError::Value(
                        "the generator was not returned by the override".to_owned(),
                    ));
                }
            }
            result.map_err(|error| self.stash(error))
        })
    }
}

impl Overrides for PyOverrides {
    fn has_function(&self, name: &str) -> bool {
        self.functions.contains_key(name)
    }

    fn function(&self, parser: &mut Parser, name: &str, args: &[NodeId]) -> Res<NodeId> {
        let Some(fun) = self.functions.get(name) else {
            return Err(SqlglotError::Value(format!("No builder for {name}")));
        };
        Python::attach(|py| {
            let args = args.iter().map(|&id| Expression::copy_of(&parser.ast, id));
            let built = PyList::new(py, args.collect::<Vec<_>>())
                .and_then(|args| fun.bind(py).call1((args,)))
                .and_then(|built| Ok(built.cast_into::<Expression>()?))
                .map_err(|error| self.stash(error))?;
            Ok(built.get().copy_into(&mut parser.ast))
        })
    }

    fn transform(&self, generator: &mut Generator, id: NodeId) -> Option<Sql> {
        let kind = generator.ast[id].kind;
        let (_, fun) = self.transforms.iter().find(|(from, _)| *from == kind)?;
        Some(self.call(fun, generator, id))
    }

    fn method(&self, generator: &mut Generator, id: NodeId) -> Option<Sql> {
        let key = generator.ast[id].kind.info().key;
        let (_, fun) = self.methods.iter().find(|(from, _)| from == key)?;
        Some(self.call(fun, generator, id))
    }
}

/// The base class of Python's `Generator`. It holds the Rust generator while an override runs.
#[pyclass(subclass, unsendable, name = "Generator", module = "ferrosql_core")]
#[derive(Default)]
pub struct PyGenerator {
    inner: Option<Generator>,
}

impl PyGenerator {
    fn running(&mut self) -> PyResult<&mut Generator> {
        self.inner.as_mut().ok_or_else(|| {
            PyRuntimeError::new_err("the generator is only usable inside an override")
        })
    }
}

#[pymethods]
impl PyGenerator {
    #[new]
    fn new() -> Self {
        Self::default()
    }

    /// `Generator.sql`: an expression, a string, or nothing.
    #[pyo3(signature = (expression=None))]
    fn sql(&mut self, py: Python<'_>, expression: Option<&Bound<'_, PyAny>>) -> PyResult<String> {
        let generator = self.running()?;
        let Some(expression) = expression.filter(|expression| !expression.is_none()) else {
            return Ok(String::new());
        };
        if let Ok(text) = expression.extract::<String>() {
            return Ok(text);
        }
        let id = expression
            .cast::<Expression>()?
            .get()
            .copy_into(&mut generator.ast);
        generator.sql(id).map_err(|error| to_py(py, &error))
    }

    /// `Generator.func`.
    #[pyo3(signature = (name, *args))]
    fn func(&mut self, py: Python<'_>, name: &str, args: &Bound<'_, PyTuple>) -> PyResult<String> {
        let mut sqls = Vec::new();
        for arg in args.iter().filter(|arg| !arg.is_none()) {
            sqls.push(Value::Str(self.sql(py, Some(&arg))?));
        }
        self.running()?
            .func(name, &sqls)
            .map_err(|error| to_py(py, &error))
    }

    /// `Generator.expressions(sqls=..., flat=True)`.
    fn expressions(&mut self, py: Python<'_>, sqls: &Bound<'_, PyList>) -> PyResult<String> {
        let mut values = Vec::new();
        for item in sqls.iter() {
            values.push(Value::Str(self.sql(py, Some(&item))?));
        }
        let flat = Expressions {
            flat: true,
            ..Expressions::default()
        };
        self.running()?
            .join_expressions(&values, flat)
            .map_err(|error| to_py(py, &error))
    }
}
