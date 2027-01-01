//! Python subclass overrides of `Dialect`, `Parser` and `Generator`, as the core's [`Overrides`].

use std::cell::{Cell, RefCell};
use std::mem;
use std::sync::Arc;

use ferrosql_core::ast::{Ast, Handle, Key, Kind, NodeId, Value};
use ferrosql_core::dialects::{Attribute, Dialect, FlagValue, Setting, class_attribute};
use ferrosql_core::errors::{SqlglotError, TokenError as CoreTokenError};
use ferrosql_core::generator::{Expressions, Generator, GeneratorOptions, Sql};
use ferrosql_core::overrides::Overrides;
use ferrosql_core::parser::{Parser, Res};
use ferrosql_core::tokenizer_core::TokenizerCore;
use ferrosql_core::tokens::Token;
use pyo3::exceptions::{
    PyAttributeError, PyNotImplementedError, PyRecursionError, PyRuntimeError, PyTypeError,
    PyValueError,
};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{
    IntoPyDict, PyBool, PyDict, PyFrozenSet, PyInt, PyList, PySet, PyString, PyTuple,
};

use super::{Node, class_of, dtype_name, dtype_of, handle, wrap};
use crate::errors::{TokenError, to_py};
use crate::tokens::{Token as PyToken, Tokenizer, customised};

// ponytail: a fixed bound that a 2 MiB thread survives; measure the stack if real overrides nest deeper.
const MAX_NESTED_OVERRIDES: usize = 128;

thread_local! {
    static NESTED_OVERRIDES: Cell<usize> = const { Cell::new(0) };
    /// The exception an override raised during the call into the core that is running.
    static PENDING: RefCell<Option<PyErr>> = const { RefCell::new(None) };
}

pub fn take_pending() -> Option<PyErr> {
    PENDING.with_borrow_mut(Option::take)
}

/// Clears any unconsumed override exception when leaving a core call boundary.
pub struct PendingGuard;

impl PendingGuard {
    pub fn enter() -> Self {
        take_pending();
        Self
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        take_pending();
    }
}

/// Keeps the Python exception for the caller of the core, which gets a stand in.
fn stash(error: PyErr) -> SqlglotError {
    let message = error.to_string();
    PENDING.with_borrow_mut(|pending| {
        pending.get_or_insert(error);
    });
    SqlglotError::Value(message)
}

/// Hooks the Python class's overrides into the core's dialect; no class means the registered one.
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
            set_generator_flags(dialect, target)?;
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
    let dialects = crate::api::dialects(py)?;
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
            name => {
                let value = setting(&value)?;
                dialect
                    .set_class_flag(name, value.as_ref())
                    .map_err(|error| to_py(py, &error))?;
            }
        }
    }
    Ok(())
}

/// The attributes that user code set on the dialect's `Generator` class or its bases.
fn set_generator_flags(dialect: &mut Dialect, target: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = target.py();
    let dialects = crate::api::dialects(py)?;
    let found = dialects
        .getattr(intern!(py, "_generator_flags"))?
        .call1((target,))?;
    let found = found.cast::<PyDict>()?.iter().map(|(name, value)| {
        let name: String = name.extract()?;
        let value = flag_value(&name, &value)?;
        Ok((name, value))
    });
    let found = found.collect::<PyResult<Vec<_>>>()?;
    dialect
        .set_generator_flags(found)
        .map_err(|error| to_py(py, &error))
}

fn flag_value(name: &str, value: &Bound<'_, PyAny>) -> PyResult<FlagValue> {
    let refused = || {
        let message = format!("not ported: a generator's own {name}");
        PyNotImplementedError::new_err(message)
    };
    Ok(if value.is_none() {
        FlagValue::None
    } else if let Ok(value) = value.cast::<PyBool>() {
        FlagValue::Bool(value.is_true())
    } else if let Ok(value) = value.cast::<PyString>() {
        FlagValue::Str(value.to_cow()?.into_owned())
    } else if value.cast::<PySet>().is_ok() || value.cast::<PyFrozenSet>().is_ok() {
        let mut kinds = Vec::new();
        for item in value.try_iter()? {
            let item = item?;
            let class_name: String = item
                .cast::<pyo3::types::PyType>()
                .map_err(|_| refused())?
                .name()?
                .to_string();
            let kind = Kind::from_name(&class_name).ok_or_else(refused)?;
            kinds.push(kind);
        }
        kinds.sort_by_key(|k| *k as usize);
        kinds.dedup();
        FlagValue::Kinds(kinds)
    } else if value.cast::<PyTuple>().is_ok() || value.cast::<PyList>().is_ok() {
        FlagValue::Strs(value.extract().map_err(|_| refused())?)
    } else if let Ok(value) = value.cast::<PyDict>() {
        let entries = value.iter().map(|(key, text)| {
            let dtype = dtype_of(&key).ok_or_else(refused)?;
            Ok((dtype, text.extract().map_err(|_| refused())?))
        });
        FlagValue::DTypes(entries.collect::<PyResult<_>>()?)
    } else {
        return Err(refused());
    })
}

/// A [`FlagValue`] as `_value` of `dialects.py` reads it.
fn flag_object<'py>(
    py: Python<'py>,
    value: FlagValue,
) -> PyResult<(&'static str, Bound<'py, PyAny>)> {
    Ok(match value {
        FlagValue::None => ("none", py.None().into_bound(py)),
        FlagValue::Bool(value) => ("bool", value.into_pyobject(py)?.to_owned().into_any()),
        FlagValue::Str(value) => ("str", value.into_pyobject(py)?.into_any()),
        FlagValue::Strs(value) => ("tuple", PyTuple::new(py, value)?.into_any()),
        FlagValue::DTypes(value) => {
            let found = value
                .into_iter()
                .map(|(dtype, text)| (dtype_name(dtype), text))
                .into_py_dict(py)?;
            ("dtypes", found.into_any())
        }
        FlagValue::Kinds(value) => {
            let names: Vec<&str> = value.into_iter().map(|kind| kind.info().name).collect();
            ("kind_set", PyTuple::new(py, names)?.into_any())
        }
    })
}

/// `getattr(cls.Generator, name)` for the attributes a subclass may set; `None` for any other.
#[pyfunction]
fn _generator_flag<'py>(
    py: Python<'py>,
    dialect: &str,
    name: &str,
) -> PyResult<Option<(&'static str, Bound<'py, PyAny>)>> {
    let dialect = Dialect::get_or_raise(dialect).map_err(|error| to_py(py, &error))?;
    let found = dialect.generator_flag(name);
    found.map(|value| flag_object(py, value)).transpose()
}

/// A scalar class attribute; `None` for any other value.
fn setting(value: &Bound<'_, PyAny>) -> PyResult<Option<Setting>> {
    Ok(if value.is_none() {
        Some(Setting::None)
    } else if let Ok(value) = value.cast::<PyBool>() {
        Some(Setting::Bool(value.is_true()))
    } else if let Ok(value) = value.cast::<PyString>() {
        Some(Setting::Str(value.to_cow()?.into_owned()))
    } else if value.cast::<PyInt>().is_ok() {
        Some(Setting::Str(value.str()?.to_cow()?.into_owned()))
    } else {
        None
    })
}

/// The class that `ferrosql.dialects` holds for a dialect name.
fn registered<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    let dialects = crate::api::dialects(py)?;
    dialects.getattr(intern!(py, "Dialect"))?.get_item(name)
}

/// `tokenizer tables`, `functions`, `generator`, `transforms`, `methods` and `tokenizer`, as `_overrides` returns them.
type Found<'py> = (
    Bound<'py, PyDict>,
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
    let (tables, functions, generator, transforms, methods, tokenizer): Found = found.extract()?;
    if !tables.is_empty() {
        *dialect = customised(dialect.clone(), &tables)?;
    }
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
        Some(Attribute::DTypes(pairs)) => {
            let found = pairs
                .iter()
                .map(|&(key, value)| (dtype_name(key), value))
                .into_py_dict(py)?;
            Some(("dtypes", found.into_any()))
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
            Some(("dict", pairs.iter().copied().into_py_dict(py)?.into_any()))
        }
        Some(Attribute::Int(value)) => Some(("int", value.into_pyobject(py)?.into_any())),
        Some(Attribute::Null) => Some(("none", py.None().into_bound(py))),
        Some(Attribute::Bool(value)) => {
            Some(("bool", value.into_pyobject(py)?.to_owned().into_any()))
        }
        Some(Attribute::Kinds(kinds)) => {
            let kinds = kinds.iter().map(|kind| format!("{kind:?}")).collect();
            Some(("kinds", names(kinds)?))
        }
        Some(Attribute::Chars(chars)) => {
            Some(("dict", chars.iter().copied().into_py_dict(py)?.into_any()))
        }
    })
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(_class_attribute, module)?)?;
    module.add_function(wrap_pyfunction!(_generator_flag, module)?)
}

/// The steps from the top of a node's tree down to it, as `(arg_key, index)`, and that top.
fn path(ast: &Ast, id: NodeId) -> (NodeId, Vec<Step>) {
    let (mut at, mut steps) = (id, Vec::new());
    while let (Some(parent), Some(key)) = (ast[at].parent, &ast[at].arg_key) {
        steps.push((key.clone(), ast[at].index));
        at = parent;
    }
    steps.reverse();
    (at, steps)
}

type Step = (Key, Option<usize>);

fn follow(ast: &Ast, top: NodeId, steps: &[Step]) -> Option<NodeId> {
    steps.iter().try_fold(top, |at, (key, index)| {
        let value = ast.get(at, key);
        match *index {
            Some(index) => value.items().get(index)?.as_node(),
            None => value.as_node(),
        }
    })
}

/// A copy of a node in `into`, with copies of its ancestors, which callbacks walk up.
fn mirror(from: &Ast, id: NodeId, into: &mut Ast) -> (NodeId, NodeId) {
    let (top, steps) = path(from, id);
    let top = into.copy_from(from, top);
    match follow(into, top, &steps) {
        Some(found) => (top, found),
        // The node names a parent that no longer holds it: only the parent is kept
        None => {
            let found = into.copy_from(from, id);
            into[found].parent = from[id].parent.map(|parent| mirror(from, parent, into).1);
            (top, found)
        }
    }
}

/// The copy of one tree of the generator's that its callbacks are shown. It is made once for as
/// long as neither side edits it: a copy per callback is quadratic in the size of the query.
struct Shown {
    /// The tree copied, and the generator's arena as it was then.
    origin: (NodeId, u64),
    top: Handle,
    /// The copy's arena as it was made.
    revision: u64,
}

/// `id` in a copy of its tree, as a node, and the copy's top with the node it stands for.
fn show(generator: &mut Generator, id: NodeId) -> (Handle, (Handle, NodeId)) {
    let (above, steps) = path(&generator.ast, id);
    let origin = (above, generator.ast.revision());
    let kept = generator
        .shown
        .as_ref()
        .and_then(|kept| kept.downcast_ref::<Shown>());
    if let Some(kept) = kept.filter(|kept| kept.origin == origin) {
        let found = kept.top.with(&[], |tree, top, _| {
            let unedited = tree.ast.revision() == kept.revision;
            let found = follow(tree.ast, top, &steps).filter(|_| unedited)?;
            Some(tree.handle(found))
        });
        if let Some(found) = found {
            return (found, (kept.top.clone(), above));
        }
    }
    let mut ast = Ast::new();
    let (top, found) = mirror(&generator.ast, id, &mut ast);
    let node = Handle::new(ast, found);
    let (top, revision) = node.with(&[], |tree, _, _| (tree.handle(top), tree.ast.revision()));
    // Cache only while the generator's tree still holds the node here
    if follow(&generator.ast, above, &steps) == Some(id) {
        let top = top.clone();
        generator.shown = Some(Box::new(Shown {
            origin,
            top,
            revision,
        }));
    }
    (node, (top, above))
}

/// A copy of a node of the core's tree and of what is above it, as a Python object.
fn copied<'py>(py: Python<'py>, from: &Ast, id: NodeId) -> PyResult<Bound<'py, Node>> {
    let mut ast = Ast::new();
    let (_, found) = mirror(from, id, &mut ast);
    wrap(py, &Handle::new(ast, found))
}

/// Whether two subtrees are still the same, comments and annotations included.
fn same(a: &Ast, x: NodeId, b: &Ast, y: NodeId) -> bool {
    ferrosql_core::helper::maybe_grow(|| {
        let (m, n) = (&a[x], &b[y]);
        let dtype = match (m.dtype, n.dtype) {
            (Some(s), Some(t)) => same(a, s, b, t),
            (s, t) => s == t,
        };
        m.kind == n.kind
            && dtype
            && m.comments == n.comments
            && m.args.iter().len() == n.args.iter().len()
            && m.meta.iter().len() == n.meta.iter().len()
            && (m.args.iter().zip(n.args.iter()))
                .chain(m.meta.iter().zip(n.meta.iter()))
                .all(|((k, v), (l, w))| k == l && same_value(a, v, b, w))
    })
}

fn same_value(a: &Ast, v: &Value, b: &Ast, w: &Value) -> bool {
    match (v, w) {
        (Value::Node(x), Value::Node(y)) => same(a, *x, b, *y),
        (Value::List(v), Value::List(w)) | (Value::Tuple(v), Value::Tuple(w)) => {
            v.len() == w.len() && v.iter().zip(w).all(|(v, w)| same_value(a, v, b, w))
        }
        _ => v == w,
    }
}

/// Brings a Python node into the generator's tree. An unchanged node of `shown` stays the
/// generator's own, so nested callbacks see its ancestors; anything else is copied.
fn adopt(
    node: &Bound<'_, Node>,
    into: &mut Ast,
    shown: Option<&(Handle, NodeId)>,
) -> PyResult<NodeId> {
    Ok(handle(node)?.with(&[], |tree, id, _| {
        let (top, steps) = path(tree.ast, id);
        let own = shown.filter(|(shown, _)| *shown == tree.handle(top));
        let Some(&(_, origin)) = own else {
            return mirror(tree.ast, id, into).1;
        };
        let found = follow(into, origin, &steps);
        if let Some(found) = found.filter(|&found| same(tree.ast, id, into, found)) {
            return found;
        }
        let copy = into.copy_from(tree.ast, id);
        into[copy].parent = found.and_then(|found| into[found].parent);
        into[copy].arg_key = tree.ast[id].arg_key.clone();
        into[copy].index = tree.ast[id].index;
        copy
    }))
}

#[derive(Debug)]
struct PyOverrides {
    functions: Vec<(String, Py<PyAny>)>,
    transforms: Vec<(Kind, Py<PyAny>)>,
    methods: Vec<(String, Py<PyAny>)>,
    /// The `Generator` subclass instantiated to call an override.
    generator: Py<PyAny>,
    /// The tokenizer class whose replaced `tokenize` Athena calls.
    tokenizer: Option<Py<PyAny>>,
}

impl PyOverrides {
    /// Runs `fun(self, expression)` with the generator moved into a Python object.
    fn call(&self, fun: &Py<PyAny>, generator: &mut Generator, id: NodeId) -> Sql {
        Python::attach(|py| {
            let (expression, top) = show(generator, id);
            let expression = wrap(py, &expression).map_err(stash)?;
            let instance = self.generator.bind(py).call0().map_err(stash)?;
            let instance = instance
                .cast_into::<PyGenerator>()
                .map_err(|error| stash(error.into()))?;
            let placeholder = Generator::new(
                generator.dialect.clone(),
                GeneratorOptions::default(),
                Ast::new(),
            )?;
            {
                let mut instance = instance.borrow_mut();
                instance.0 = Some(mem::replace(generator, placeholder));
                instance.1 = Some(top);
            }
            struct DepthGuard(usize);
            impl Drop for DepthGuard {
                fn drop(&mut self) {
                    NESTED_OVERRIDES.set(self.0);
                }
            }
            let depth = NESTED_OVERRIDES.get();
            NESTED_OVERRIDES.set(depth + 1);
            let _guard = DepthGuard(depth);
            let result = match depth < MAX_NESTED_OVERRIDES {
                true => fun.bind(py).call1((&instance, expression)),
                false => Err(PyRecursionError::new_err(
                    "maximum recursion depth exceeded",
                )),
            };
            drop(_guard);
            let result = result.and_then(|sql| sql.extract::<String>());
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
                .and_then(|built| adopt(built.cast()?, &mut parser.ast, None));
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
    instance.cast::<Tokenizer>()?.borrow_mut().set_run(core);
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
pub struct PyGenerator(Option<Generator>, Option<(Handle, NodeId)>);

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
    #[pyo3(signature = (expression=None, key=None, comment=true))]
    fn sql(
        &mut self,
        py: Python<'_>,
        expression: Option<&Bound<'_, PyAny>>,
        key: Option<&str>,
        comment: bool,
    ) -> PyResult<String> {
        let shown = self.1.clone();
        let generator = self.running()?;
        let expression = expression.filter(|found| found.is_truthy().unwrap_or(true));
        let Some(expression) = expression else {
            return Ok(String::new());
        };
        if let Ok(text) = expression.extract::<String>() {
            return Ok(text);
        }
        let Ok(node) = expression.cast::<Node>() else {
            let message = format!("Unsupported expression type {}", expression.get_type());
            return Err(PyValueError::new_err(message));
        };
        let id = adopt(node, &mut generator.ast, shown.as_ref())?;
        match key.filter(|key| !key.is_empty()) {
            Some(key) => generator.sql_key(id, key),
            None => generator.sql_comment(id, comment),
        }
        .map_err(|error| to_py(py, &error))
    }

    /// `self.<name>_sql(expression)` of the generator's class, for `super()`.
    fn _method_sql(
        &mut self,
        py: Python<'_>,
        name: &str,
        expression: &Bound<'_, PyAny>,
    ) -> PyResult<String> {
        let (generator, id) = self.adopted(expression)?;
        let sql = Kind::from_name(name).and_then(|kind| generator.class_sql(kind, id));
        let missing = || {
            let key = name.to_lowercase();
            PyAttributeError::new_err(format!("'Generator' object has no attribute '{key}_sql'"))
        };
        sql.ok_or_else(missing)?.map_err(|error| to_py(py, &error))
    }

    /// `Generator.func`.
    #[pyo3(signature = (name, *args, prefix="(", suffix=")", normalize=true))]
    fn func(
        &mut self,
        py: Python<'_>,
        name: &str,
        args: &Bound<'_, PyTuple>,
        prefix: &str,
        suffix: &str,
        normalize: bool,
    ) -> PyResult<String> {
        let name = match normalize {
            true => self.running()?.normalize_func(name),
            false => name.to_owned(),
        };
        let args = self.format_args(py, args, ", ")?;
        Ok(format!("{name}{prefix}{args}{suffix}"))
    }

    /// `Generator.format_args`.
    #[pyo3(signature = (*args, sep=", "))]
    fn format_args(
        &mut self,
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        sep: &str,
    ) -> PyResult<String> {
        let values = self.values(args.as_any())?;
        self.running()?
            .format_args(&values, sep)
            .map_err(|error| to_py(py, &error))
    }

    /// `Generator.expressions`; the layout options are keywords.
    #[pyo3(signature = (expression=None, key=None, sqls=None, flat=false, **layout))]
    fn expressions(
        &mut self,
        py: Python<'_>,
        expression: Option<&Bound<'_, PyAny>>,
        key: Option<&str>,
        sqls: Option<&Bound<'_, PyAny>>,
        flat: bool,
        layout: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let mut args = Expressions {
            flat,
            ..Expressions::default()
        };
        let (mut sep, mut prefix) = (args.sep.to_owned(), String::new());
        for (name, value) in layout.into_iter().flatten() {
            match name.extract::<&str>()? {
                "indent" => args.indent = value.is_truthy()?,
                "skip_first" => args.skip_first = value.is_truthy()?,
                "skip_last" => args.skip_last = value.is_truthy()?,
                "sep" => sep = value.extract()?,
                "prefix" => prefix = value.extract()?,
                "dynamic" => args.dynamic = value.is_truthy()?,
                "new_line" => args.new_line = value.is_truthy()?,
                name => {
                    let message = format!("got an unexpected keyword argument '{name}'");
                    return Err(PyTypeError::new_err(message));
                }
            }
        }
        let items = match expression.filter(|expression| !expression.is_none()) {
            Some(expression) => {
                let (generator, id) = self.adopted(expression)?;
                let key = key.filter(|key| !key.is_empty()).unwrap_or("expressions");
                generator.ast.get(id, key).items().to_vec()
            }
            None => match sqls.filter(|sqls| !sqls.is_none()) {
                Some(sqls) => self.values(sqls)?,
                None => Vec::new(),
            },
        };
        let args = Expressions {
            sep: &sep,
            prefix: &prefix,
            ..args
        };
        self.running()?
            .join_expressions(&items, args)
            .map_err(|error| to_py(py, &error))
    }

    /// `self.<NAME>` of a class attribute that the class itself does not set.
    fn _flag<'py>(
        &mut self,
        py: Python<'py>,
        name: &str,
    ) -> PyResult<Option<(&'static str, Bound<'py, PyAny>)>> {
        let generator = self.0.as_ref();
        let found = generator.and_then(|generator| generator.dialect.generator_flag(name));
        found.map(|value| flag_object(py, value)).transpose()
    }

    /// `self.<NAME> = value`, for the rest of the generation.
    fn _set_flag(&mut self, py: Python<'_>, name: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = flag_value(name, value)?;
        // Set in `__init__`: `_generator_flags` of `dialects.py` reads those from the instance
        let Some(generator) = self.0.as_mut() else {
            return Ok(());
        };
        generator
            .set_class_attribute(name, value)
            .map_err(|error| to_py(py, &error))
    }

    fn unsupported(&mut self, py: Python<'_>, message: &str) -> PyResult<()> {
        self.running()?
            .unsupported(message)
            .map_err(|error| to_py(py, &error))
    }

    fn function_fallback_sql(
        &mut self,
        py: Python<'_>,
        expression: &Bound<'_, PyAny>,
    ) -> PyResult<String> {
        self.on_node(py, expression, Generator::function_fallback_sql)
    }

    fn binary(
        &mut self,
        py: Python<'_>,
        expression: &Bound<'_, PyAny>,
        op: &str,
    ) -> PyResult<String> {
        self.on_node(py, expression, |generator, id| generator.binary(id, op))
    }

    #[pyo3(signature = (op, expression, flat=false))]
    fn op_expressions(
        &mut self,
        py: Python<'_>,
        op: &str,
        expression: &Bound<'_, PyAny>,
        flat: bool,
    ) -> PyResult<String> {
        self.on_node(py, expression, |generator, id| {
            generator.op_expressions(op, id, flat)
        })
    }

    fn naked_property(
        &mut self,
        py: Python<'_>,
        expression: &Bound<'_, PyAny>,
    ) -> PyResult<String> {
        self.on_node(py, expression, Generator::naked_property)
    }

    fn prepend_ctes(
        &mut self,
        py: Python<'_>,
        expression: &Bound<'_, PyAny>,
        sql: String,
    ) -> PyResult<String> {
        self.on_node(py, expression, |generator, id| {
            generator.prepend_ctes(id, sql)
        })
    }

    #[pyo3(signature = (expression, *sqls))]
    fn query_modifiers(
        &mut self,
        py: Python<'_>,
        expression: &Bound<'_, PyAny>,
        sqls: Vec<String>,
    ) -> PyResult<String> {
        self.on_node(py, expression, |generator, id| {
            generator.query_modifiers(id, sqls)
        })
    }

    fn wrap(&mut self, py: Python<'_>, expression: &Bound<'_, PyAny>) -> PyResult<String> {
        if let Ok(text) = expression.extract::<String>() {
            return Ok(self.running()?.wrap_sql(&text));
        }
        self.on_node(py, expression, Generator::wrap)
    }

    #[pyo3(signature = (sep=" "))]
    fn sep(&mut self, sep: &str) -> PyResult<String> {
        Ok(self.running()?.sep(sep))
    }

    #[pyo3(signature = (sql, sep=" "))]
    fn seg(&mut self, sql: &str, sep: &str) -> PyResult<String> {
        Ok(self.running()?.seg(sql, sep))
    }

    #[pyo3(signature = (sql, level=0, pad=None, skip_first=false, skip_last=false))]
    fn indent(
        &mut self,
        sql: &str,
        level: usize,
        pad: Option<usize>,
        skip_first: bool,
        skip_last: bool,
    ) -> PyResult<String> {
        Ok(self
            .running()?
            .indent(sql, level, pad, skip_first, skip_last))
    }

    fn normalize_func(&mut self, name: &str) -> PyResult<String> {
        Ok(self.running()?.normalize_func(name))
    }

    #[pyo3(signature = (sql, expression=None, comments=None, separated=false))]
    fn maybe_comment(
        &mut self,
        sql: String,
        expression: Option<&Bound<'_, PyAny>>,
        comments: Option<Vec<String>>,
        separated: bool,
    ) -> PyResult<String> {
        let id = match expression.filter(|expression| !expression.is_none()) {
            Some(expression) => Some(self.adopted(expression)?.1),
            None => None,
        };
        let generator = self.running()?;
        let comments = match (comments, id) {
            (Some(comments), _) => comments,
            (None, Some(id)) => generator.ast[id].comments.clone(),
            (None, None) => Vec::new(),
        };
        Ok(generator.comment_with(sql, id, &comments, separated))
    }
}

impl PyGenerator {
    /// A copy of `expression` in the running generator's tree.
    fn adopted(&mut self, expression: &Bound<'_, PyAny>) -> PyResult<(&mut Generator, NodeId)> {
        let shown = self.1.clone();
        let generator = self.running()?;
        let id = adopt(expression.cast()?, &mut generator.ast, shown.as_ref())?;
        Ok((generator, id))
    }

    fn on_node(
        &mut self,
        py: Python<'_>,
        expression: &Bound<'_, PyAny>,
        fun: impl FnOnce(&mut Generator, NodeId) -> Sql,
    ) -> PyResult<String> {
        let (generator, id) = self.adopted(expression)?;
        fun(generator, id).map_err(|error| to_py(py, &error))
    }

    /// The `*args` of a generator method: expressions, strings, and what gets skipped.
    fn values(&mut self, items: &Bound<'_, PyAny>) -> PyResult<Vec<Value>> {
        let mut values = Vec::new();
        for item in items.try_iter()? {
            let item = item?;
            values.push(if item.is_none() {
                Value::None
            } else if let Ok(flag) = item.cast::<PyBool>() {
                Value::Bool(flag.is_true())
            } else if let Ok(text) = item.extract::<String>() {
                Value::from(text)
            } else {
                Value::Node(self.adopted(&item)?.1)
            });
        }
        Ok(values)
    }
}
