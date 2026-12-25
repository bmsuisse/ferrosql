//! What Python subclasses of `Dialect`, `Parser` and `Generator` override, as the core's
//! [`Overrides`]. Nodes cross to Python as copies.

use std::cell::RefCell;
use std::fmt;
use std::mem;
use std::sync::Arc;

use ferrosql_core::ast::{Ast, Handle, Kind, NodeId, Value};
use ferrosql_core::dialects::{Attribute, Dialect, class_attribute};
use ferrosql_core::errors::{SqlglotError, TokenError as CoreTokenError};
use ferrosql_core::generator::{Expressions, Generator, GeneratorOptions, Sql};
use ferrosql_core::overrides::Overrides;
use ferrosql_core::parser::{Parser, Res};
use ferrosql_core::tokenizer_core::TokenizerCore;
use ferrosql_core::tokens::Token;
use pyo3::exceptions::{PyRecursionError, PyRuntimeError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyString, PyTuple};

use super::{Node, class_of, handle, wrap};
use crate::errors::{TokenError, to_py};
use crate::tokens::{Token as PyToken, Tokenizer};

thread_local! {
    /// The exception an override raised during the call into the core that is running.
    static PENDING: RefCell<Option<PyErr>> = const { RefCell::new(None) };
}

pub fn take_pending() -> Option<PyErr> {
    PENDING.with_borrow_mut(Option::take)
}

/// Keeps the Python exception for the caller of the core, which gets a stand in.
fn stash(error: PyErr) -> SqlglotError {
    let message = error.to_string();
    PENDING.with_borrow_mut(|pending| {
        pending.get_or_insert(error);
    });
    SqlglotError::Value(message)
}

/// Hooks what the dialect's class overrides into the core's dialect. A name, or nothing, stands for
/// the registered class, as in `Dialect.get_or_raise`.
pub fn attach(dialect: &mut Dialect, object: Option<&Bound<'_, PyAny>>) -> PyResult<()> {
    take_pending();
    let object = object.filter(|object| !object.is_none() && object.cast::<PyString>().is_err());
    Python::attach(|py| {
        let target = match object {
            Some(object) => Ok(object.clone()),
            None => registered(py, dialect.data.name),
        };
        if let Ok(target) = &target {
            set_flags(dialect, target)?;
        }
        let found = target.and_then(|target| target.getattr(intern!(py, "_overrides")));
        match found {
            Ok(found) => install(dialect, &found.call0()?),
            Err(_) => Ok(()),
        }
    })
}

/// Class and instance overrides of the flags the core reads from the dialect.
fn set_flags(dialect: &mut Dialect, target: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = target.py();
    let dialects = py.import(intern!(py, "ferrosql.dialects"))?;
    let found = dialects.getattr(intern!(py, "_flags"))?.call1((target,))?;
    for (name, value) in found.cast::<PyDict>()? {
        match name.extract::<&str>()? {
            "DATE_PART_MAPPING" => {
                let pairs: PyResult<Vec<_>> = value
                    .cast::<PyDict>()?
                    .iter()
                    .map(|(key, part)| Ok((key.extract()?, part.extract()?)))
                    .collect();
                dialect.date_parts = Some(pairs?.into());
            }
            "SUPPORTS_FORWARD_ALIAS_REFS" => {
                dialect.supports_forward_alias_refs = value.is_truthy()?;
            }
            "PREFER_PROJECTION_ALIASES_IN_DOT_PATHS" => {
                dialect.prefer_projection_aliases_in_dot_paths = value.is_truthy()?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The class that `ferrosql.dialects` holds for a dialect name.
fn registered<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    let dialects = py.import(intern!(py, "ferrosql.dialects"))?;
    dialects.getattr(intern!(py, "Dialect"))?.get_item(name)
}

/// `functions`, `generator`, `transforms`, `methods` and `tokenizer`, as `_overrides` returns them.
type Found<'py> = (
    Bound<'py, PyDict>,
    Bound<'py, PyAny>,
    Bound<'py, PyDict>,
    Bound<'py, PyDict>,
    Option<Bound<'py, PyAny>>,
);

/// Makes what `_overrides` returned the dialect's [`Overrides`].
fn install(dialect: &mut Dialect, found: &Bound<'_, PyAny>) -> PyResult<()> {
    if found.is_none() {
        return Ok(());
    }
    let (functions, generator, transforms, methods, tokenizer): Found = found.extract()?;
    let mut user = PyOverrides {
        functions: Vec::new(),
        transforms: Vec::new(),
        methods: Vec::new(),
        generator: generator.unbind(),
        tokenizer: tokenizer.map(Bound::unbind),
    };
    for (name, builder) in functions {
        user.functions.push((name.extract()?, builder.unbind()));
    }
    for (class, transform) in transforms {
        let (kind, _) = class_of(&class.cast_into()?)?;
        user.transforms.push((kind, transform.unbind()));
    }
    // By `cls.key` of the node class
    for (key, method) in methods {
        user.methods.push((key.extract()?, method.unbind()));
    }
    dialect.user = Some(Arc::new(user));
    Ok(())
}

/// `getattr(cls, name)` for the class attributes the core knows; `None` for any other.
#[pyfunction]
fn _class_attribute<'py>(
    py: Python<'py>,
    dialect: &str,
    name: &str,
) -> PyResult<Option<(&'static str, Bound<'py, PyAny>)>> {
    let dialect = Dialect::get_or_raise(dialect).map_err(|error| to_py(py, &error))?;
    let names = |items: Vec<String>| items.into_pyobject(py);
    Ok(match class_attribute(dialect.data, name) {
        None => None,
        Some(Attribute::Str(text)) => Some(("str", text.into_pyobject(py)?.into_any())),
        Some(Attribute::DTypes(keys)) => {
            let keys = keys.iter().map(|key| format!("{key:?}")).collect();
            Some(("dtypes", names(keys)?))
        }
        Some(Attribute::Names(found)) => {
            let found = found.iter().map(|&name| name.to_owned()).collect();
            Some(("names", names(found)?))
        }
        Some(Attribute::Tokens(tokens)) => {
            let tokens = tokens.iter().map(|token| format!("{token:?}")).collect();
            Some(("tokens", names(tokens)?))
        }
        Some(Attribute::Pairs(pairs)) => {
            let found = PyDict::new(py);
            for &(key, value) in pairs {
                found.set_item(key, value)?;
            }
            Some(("dict", found.into_any()))
        }
        Some(Attribute::Bool(value)) => {
            Some(("bool", value.into_pyobject(py)?.to_owned().into_any()))
        }
        Some(Attribute::Kinds(kinds)) => {
            let kinds = kinds.iter().map(|kind| format!("{kind:?}")).collect();
            Some(("kinds", names(kinds)?))
        }
        Some(Attribute::Chars(chars)) => {
            let found = PyDict::new(py);
            for &(char, code) in chars {
                found.set_item(char, code)?;
            }
            Some(("dict", found.into_any()))
        }
    })
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(_class_attribute, module)?)
}

/// A copy of a node of the core's tree, as a Python object.
fn copied<'py>(py: Python<'py>, from: &Ast, id: NodeId) -> PyResult<Bound<'py, Node>> {
    let mut ast = Ast::new();
    let root = ast.copy_from(from, id);
    wrap(py, &Handle::new(ast, root))
}

/// Copies the tree of a Python node into `into`.
fn adopt(node: &Bound<'_, Node>, into: &mut Ast) -> PyResult<NodeId> {
    Ok(handle(node)?.with(&[], |tree, id, _| into.copy_from(tree.ast, id)))
}

struct PyOverrides {
    functions: Vec<(String, Py<PyAny>)>,
    transforms: Vec<(Kind, Py<PyAny>)>,
    methods: Vec<(String, Py<PyAny>)>,
    /// The `Generator` subclass instantiated to call an override.
    generator: Py<PyAny>,
    /// The tokenizer class whose replaced `tokenize` Athena calls.
    tokenizer: Option<Py<PyAny>>,
}

impl fmt::Debug for PyOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PyOverrides").finish_non_exhaustive()
    }
}

impl PyOverrides {
    /// Runs `fun(self, expression)` with the generator moved into a Python object.
    fn call(&self, fun: &Py<PyAny>, generator: &mut Generator, id: NodeId) -> Sql {
        Python::attach(|py| {
            let expression = copied(py, &generator.ast, id).map_err(stash)?;
            let instance = self.generator.bind(py).call0().map_err(stash)?;
            let instance = instance
                .cast_into::<PyGenerator>()
                .map_err(|error| stash(error.into()))?;
            let placeholder = Generator::new(
                generator.dialect.clone(),
                GeneratorOptions::default(),
                Ast::new(),
            )?;
            instance.borrow_mut().0 = Some(mem::replace(generator, placeholder));
            let result = fun
                .bind(py)
                .call1((&instance, expression))
                .and_then(|sql| sql.extract::<String>());
            // Python cannot keep the borrow past the call, so the generator is still there
            let returned = instance
                .try_borrow_mut()
                .ok()
                .and_then(|mut instance| instance.0.take());
            match returned {
                Some(returned) => *generator = returned,
                None => {
                    let message = "the generator was not returned by the override";
                    return Err(SqlglotError::Value(message.to_owned()));
                }
            }
            result.map_err(stash)
        })
    }
}

impl Overrides for PyOverrides {
    fn has_function(&self, name: &str) -> bool {
        self.functions.iter().any(|(found, _)| found == name)
    }

    fn function(&self, parser: &mut Parser, name: &str, args: &[NodeId]) -> Res<NodeId> {
        let found = self.functions.iter().find(|(found, _)| found == name);
        let Some((_, builder)) = found else {
            return Err(SqlglotError::Value(format!("No builder for {name}")));
        };
        Python::attach(|py| {
            let args: PyResult<Vec<_>> =
                args.iter().map(|&id| copied(py, &parser.ast, id)).collect();
            let built = args
                .and_then(|args| builder.bind(py).call1((args,)))
                .and_then(|built| adopt(built.cast()?, &mut parser.ast));
            built.map_err(|error| match error.is_instance_of::<PyRecursionError>(py) {
                true => parser.recursion_error(),
                false => stash(error),
            })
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

    fn tokenize(
        &self,
        core: &TokenizerCore,
        sql: &str,
    ) -> Option<Result<Vec<Token>, SqlglotError>> {
        let class = self.tokenizer.as_ref()?;
        Some(Python::attach(|py| {
            scan(class.bind(py), core, sql).map_err(|error| token_error(py, error))
        }))
    }
}

/// Runs the `tokenize` method of a `class` instance that holds `core`'s settings.
fn scan(class: &Bound<'_, PyAny>, core: &TokenizerCore, sql: &str) -> PyResult<Vec<Token>> {
    let instance = class.call0()?;
    instance.cast::<Tokenizer>()?.borrow_mut().0 = core.clone();
    let found = instance.call_method1("tokenize", (sql,))?;
    found
        .try_iter()?
        .map(|token| Ok(token?.cast::<PyToken>()?.get().0.clone()))
        .collect()
}

/// A `TokenError` goes back as the core's, which Athena catches; anything else is stashed.
fn token_error(py: Python<'_>, error: PyErr) -> SqlglotError {
    if !error.is_instance_of::<TokenError>(py) {
        return stash(error);
    }
    let value = error.value(py);
    let offset = |name| value.getattr(name).and_then(|found| found.extract()).ok();
    let message = value.to_string();
    SqlglotError::Token(CoreTokenError::new(
        &message,
        offset("start"),
        offset("end"),
    ))
}

/// The base class of Python's `Generator`. It holds the Rust generator while an override runs.
#[pyclass(subclass, unsendable, name = "_Generator")]
#[derive(Default)]
pub struct PyGenerator(Option<Generator>);

impl PyGenerator {
    fn running(&mut self) -> PyResult<&mut Generator> {
        self.0.as_mut().ok_or_else(|| {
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
    #[pyo3(signature = (expression=None, key=None))]
    fn sql(
        &mut self,
        py: Python<'_>,
        expression: Option<&Bound<'_, PyAny>>,
        key: Option<&str>,
    ) -> PyResult<String> {
        if let (Some(expression), Some(key)) = (expression, key) {
            let value = expression.getattr("args")?.call_method1("get", (key,))?;
            let skip = value.is_exact_instance_of::<PyBool>() && !value.is_truthy()?;
            return self.sql(py, (!skip).then_some(&value), None);
        }
        let generator = self.running()?;
        let Some(expression) = expression.filter(|expression| !expression.is_none()) else {
            return Ok(String::new());
        };
        if let Ok(text) = expression.extract::<String>() {
            return Ok(text);
        }
        let id = adopt(expression.cast()?, &mut generator.ast)?;
        generator.sql(id).map_err(|error| to_py(py, &error))
    }

    /// `Generator.func`.
    #[pyo3(signature = (name, *args))]
    fn func(&mut self, py: Python<'_>, name: &str, args: &Bound<'_, PyTuple>) -> PyResult<String> {
        let mut sqls = Vec::new();
        for arg in args.iter().filter(|arg| !arg.is_none()) {
            sqls.push(Value::Str(self.sql(py, Some(&arg), None)?));
        }
        self.running()?
            .func(name, &sqls)
            .map_err(|error| to_py(py, &error))
    }

    /// `Generator.expressions(sqls=..., flat=True)`.
    fn expressions(&mut self, py: Python<'_>, sqls: &Bound<'_, PyAny>) -> PyResult<String> {
        let mut values = Vec::new();
        for item in sqls.try_iter()? {
            values.push(Value::Str(self.sql(py, Some(&item?), None)?));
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
