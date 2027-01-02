//! The nodes of `ferrosql-core` as Python objects, one per node.
//! No Python code runs while a tree is locked: values are converted before and after
//! [`Handle::with`].

use std::any::Any;
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use ferrosql_core::ast::{
    self, Ast, ChildCursor, DTYPES, Handle, Host, Key, Kind, NodeId, Session, Signature, Slot,
    Subclass, UnexpectedKeyword, Value, arg_key,
};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::{ErrorLevel, SqlglotError};
use ferrosql_core::expressions::{ExprError, PyScalar};
use ferrosql_core::generator::{Generator, GeneratorOptions};
use ferrosql_core::helper;
use ferrosql_core::parser::Parser;
use ferrosql_core::trie::FastMap;
use pyo3::exceptions::{
    PyAssertionError, PyKeyError, PyNotImplementedError, PyRecursionError, PyRuntimeError,
    PyTypeError, PyValueError,
};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{
    PyBool, PyDict, PyInt, PyIterator, PyList, PyString, PyTuple, PyType, PyWeakrefMethods,
    PyWeakrefReference,
};
use pyo3::{PyTraverseError, PyVisit};

use crate::api::{emit_logs, generator_options, parser_options, resolve, to_py_attached};
use crate::code;

#[path = "builders.rs"]
mod builders;
#[path = "executor.rs"]
mod executor;
#[path = "lineage.rs"]
pub(crate) mod lineage;
#[path = "modules.rs"]
mod modules;
#[path = "optimizer.rs"]
mod optimizer;
pub(crate) use optimizer::with_schema;
#[path = "overrides.rs"]
pub mod overrides;
#[path = "redact.rs"]
pub(crate) mod redact;
#[path = "schema_ingest.rs"]
pub(crate) mod schema_ingest;
#[path = "template.rs"]
mod template;
#[path = "transforms.rs"]
mod transforms;
use crate::errors::to_py;

/// The Python classes and objects of nodes. Never locked while Python code runs.
#[derive(Default)]
struct Registry {
    /// By address of the type object. The registry keeps the types alive.
    classes: HashMap<usize, (Kind, Option<&'static Subclass>)>,
    kinds: HashMap<Kind, Py<PyType>>,
    /// By `Subclass::id`.
    subclasses: HashMap<usize, Py<PyType>>,
    /// The object of each node that has one, weakly, and its address.
    objects: FastMap<Handle, (Py<PyWeakrefReference>, usize)>,
    /// Arg names of expression classes, which a [`Subclass`] borrows for ever.
    keys: HashSet<&'static str>,
}

fn registry() -> MutexGuard<'static, Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    let registry = REGISTRY.get_or_init(Mutex::default);
    registry.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `ferrosql.expressions.DType`'s members, in `DTYPES` order.
static DTYPE_MEMBERS: PyOnceLock<Vec<Py<PyAny>>> = PyOnceLock::new();
/// What `_lookup` returns for a list arg, which Python reads through a live view.
static LIST: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// For class declarations only: keys that come with data are owned by their nodes ([`arg_key`]).
fn intern(key: &str) -> &'static str {
    let mut registry = registry();
    if let Some(found) = registry.keys.get(key) {
        return found;
    }
    let key: &'static str = String::leak(key.to_owned());
    registry.keys.insert(key);
    key
}

/// The kind of a class, registering a user's subclass under its first known base.
fn class_of(cls: &Bound<'_, PyType>) -> PyResult<(Kind, Option<&'static Subclass>)> {
    let address = |cls: &Bound<'_, PyAny>| cls.as_ptr() as usize;
    if let Some(found) = registry().classes.get(&address(cls)) {
        return Ok(*found);
    }
    let name = cls.name()?.to_string();
    let key: String = cls.getattr("key")?.extract()?;
    let path = format!("{}.{}", cls.module()?, cls.qualname()?);
    let arg_types = cls.getattr("arg_types")?.cast_into::<PyDict>()?;
    let arg_types: PyResult<Vec<_>> = arg_types
        .iter()
        .map(|(key, required)| Ok((intern(key.extract()?), required.is_truthy()?)))
        .collect();
    let arg_types = arg_types?;
    let is_var_len = cls.getattr("is_var_len_args")?.is_truthy()?;
    let var_len_key = cls.getattr("var_len_arg_key")?;
    let var_len_arg_key = is_var_len.then(|| var_len_key.extract().map(intern));
    let var_len_arg_key = var_len_arg_key.transpose()?;
    // Prefer the most specific known base over the generic `Expression`
    let bases: Vec<Kind> = {
        let registry = registry();
        let mro = cls.mro();
        let found = mro
            .iter()
            .filter_map(|base| registry.classes.get(&address(&base)));
        found.map(|&(kind, _)| kind).collect()
    };
    let generic = |kind: &&Kind| !matches!(kind, Kind::Expr | Kind::Expression);
    if let Some(&kind) = bases.iter().find(generic).or(bases.first()) {
        let mut class = Subclass::new(kind, &path);
        class.name = name;
        class.key = key;
        class.arg_types = arg_types;
        class.var_len_arg_key = var_len_arg_key;
        // Only functions have one
        if cls.hasattr("sql_name")? {
            class.sql_name = Some(cls.call_method0("sql_name")?.extract()?);
        }
        let subclass = class.register();
        let mut registry = registry();
        registry
            .subclasses
            .insert(subclass.id(), cls.clone().unbind());
        let entry = (kind, Some(subclass));
        registry.classes.insert(address(cls), entry);
        return Ok(entry);
    }
    Err(PyRuntimeError::new_err(format!(
        "{name} is not an expression class"
    )))
}

/// The one Python object of a node.
///
/// sqlglot keeps a node while its tree lives, so the objects of one tree hold each other in a
/// ring: any reference to one of them keeps all, and the garbage collector frees the whole ring.
// ponytail: rings are only ever joined, so a popped or replaced node (and a tree that was
// given a node of another) lives as long as the tree; splitting needs reachability tracking.
#[pyclass(frozen, subclass, weakref, module = "ferrosql.expressions")]
pub(crate) struct Node {
    handle: OnceLock<Handle>,
    compact: Mutex<Option<Box<ferrosql_core::compact::CompactTree>>>,
    /// The next object of the ring; `None` if this one is alone.
    next: Mutex<Option<Py<Node>>>,
    set: Mutex<Option<Arc<Set>>>,
}

/// Names a ring (union-find): joining the same ring twice would split it.
#[derive(Default)]
struct Set(OnceLock<Arc<Set>>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Makes the rings of two objects one.
fn join(a: &Bound<'_, Node>, b: &Bound<'_, Node>) {
    static JOINING: Mutex<()> = Mutex::new(());
    let _joining = lock(&JOINING);
    let find = |node: &Bound<'_, Node>| {
        let mut set = lock(&node.get().set).clone()?;
        while let Some(above) = set.0.get() {
            set = Arc::clone(above);
        }
        Some(set)
    };
    let (first, second) = (find(a), find(b));
    let is_joined = match (&first, &second) {
        (Some(first), Some(second)) => Arc::ptr_eq(first, second),
        _ => false,
    };
    if a.is(b) || is_joined {
        *lock(&a.get().set) = first;
        *lock(&b.get().set) = second;
        return;
    }
    if let (Some(first), Some(second)) = (&first, &second) {
        // Roots of different rings, so unset
        let _ = second.0.set(Arc::clone(first));
    }
    let set = first.or(second).unwrap_or_default();
    *lock(&a.get().set) = Some(Arc::clone(&set));
    *lock(&b.get().set) = Some(set);
    let after = |node: &Bound<'_, Node>| {
        let next = lock(&node.get().next).take();
        next.unwrap_or_else(|| node.clone().unbind())
    };
    let (after_a, after_b) = (after(a), after(b));
    *lock(&a.get().next) = Some(after_b);
    *lock(&b.get().next) = Some(after_a);
}

/// Whose ring a node belongs to, for the tree it is in: the nearest ancestor with an object,
/// else the root.
fn holder(tree: &mut Session, mut id: NodeId) -> Option<Handle> {
    // `node.parent = x` can tie a loop, hence the bound
    for _ in 0..tree.ast.node_count() {
        let parent = tree.ast[id].parent?;
        if tree.ast[parent].parent.is_none() {
            return Some(tree.handle(parent));
        }
        if let Some(found) = tree.live_handle(parent)
            && registry().objects.contains_key(&found)
        {
            return Some(found);
        }
        id = parent;
    }
    None
}

/// Joins the node to the ring of the tree it is in. Call it on every node that an operation may
/// have put under another.
fn link(node: &Bound<'_, Node>) -> PyResult<()> {
    let above = handle(node)?.with(&[], |tree, id, _| holder(tree, id));
    if let Some(above) = above {
        join(node, &wrap(node.py(), &above)?);
    }
    Ok(())
}

impl Drop for Node {
    fn drop(&mut self) {
        let this: *const Node = self;
        if let Some(handle) = self.handle.get() {
            let mut registry = registry();
            // The node may have a new object already, while this one waited to be freed
            let is_own = |entry: &(_, usize)| entry.1 == this as usize;
            let entry = match registry.objects.get(handle).is_some_and(is_own) {
                true => registry.objects.remove(handle),
                false => None,
            };
            drop(registry);
            drop(entry);
        }
    }
}

/// Makes `node` the object of the handle's node, unless it has one already, which is returned.
fn remember<'py>(node: &Bound<'py, Node>, handle: Handle) -> PyResult<Bound<'py, Node>> {
    let py = node.py();
    let weak = PyWeakrefReference::new(node)?.unbind();
    let entry = (weak, std::ptr::from_ref(node.get()) as usize);
    let mut registry = registry();
    let found = registry.objects.get(&handle);
    if let Some(found) = found.and_then(|(weak, _)| weak.bind(py).upgrade()) {
        drop(registry);
        return Ok(found.cast_into()?);
    }
    let old = registry.objects.insert(handle, entry);
    drop(registry);
    drop(old);
    Ok(node.clone())
}

/// The node of an object; `__init__` or the first use makes an empty one.
fn handle(node: &Bound<'_, Node>) -> PyResult<Handle> {
    if let Some(handle) = node.get().handle.get() {
        // A Python callback that runs with its own tree locked would wait for itself
        if handle.is_held() {
            return Err(PyValueError::new_err(
                "the expression is in use by the running callback",
            ));
        }
        // Such a callback on another thread needs the GIL to return, so wait without it
        while handle.is_busy() {
            node.py().detach(|| handle.with(&[], |_, _, _| ()));
        }
        return Ok(handle.clone());
    }
    {
        let mut compact = lock(&node.get().compact);
        if let Some(handle) = node.get().handle.get() {
            return Ok(handle.clone());
        }
        if let Some(tree) = compact.as_ref() {
            let (ast, root) = Dialect::get_or_raise(tree.read_dialect())
                .and_then(|d| {
                    d.parse_one(
                        tree.sql_source(),
                        ferrosql_core::parser::ParserOptions::default(),
                    )
                })
                .map_err(|error| to_py(node.py(), &error))?;
            let handle = node
                .get()
                .handle
                .get_or_init(|| Handle::new(ast, root))
                .clone();
            *compact = None;
            drop(compact);
            remember(node, handle.clone())?;
            return Ok(handle);
        }
    }
    let (kind, subclass) = class_of(&node.get_type())?;
    let mut ast = Ast::new();
    let id = ast.push(kind);
    ast[id].subclass = subclass;
    let handle = node
        .get()
        .handle
        .get_or_init(|| Handle::new(ast, id))
        .clone();
    remember(node, handle.clone())?;
    Ok(handle)
}

/// Lock-free `Kind -> PyType` table frozen once all built-in classes are registered.
static KIND_CLASSES: PyOnceLock<Vec<Option<Py<PyType>>>> = PyOnceLock::new();

/// The class that new objects of such nodes get.
fn registered(py: Python<'_>, kind: Kind, subclass: Option<&Subclass>) -> PyResult<Py<PyType>> {
    if subclass.is_none()
        && let Some(cache) = KIND_CLASSES.get(py)
        && let Some(Some(cls)) = cache.get(kind as usize)
    {
        return Ok(cls.clone_ref(py));
    }
    let registry = registry();
    let cls = match subclass {
        Some(subclass) => registry.subclasses.get(&subclass.id()),
        None => registry.kinds.get(&kind),
    };
    cls.map(|cls| cls.clone_ref(py))
        .ok_or_else(|| PyRuntimeError::new_err("unregistered expression class"))
}

/// Whether `isinstance` against these runs no Python code and depends on the class alone, so it
/// can be answered without making the node's object. Not so for `ABCMeta` and other metaclasses.
fn are_plain(types: &Bound<'_, PyTuple>) -> bool {
    types.iter().all(|cls| cls.is_exact_instance_of::<PyType>())
}

/// `isinstance(node, types)` for [`are_plain`] types.
fn is_any(types: &Bound<'_, PyTuple>, ast: &Ast, id: NodeId) -> PyResult<bool> {
    let cls = registered(types.py(), ast[id].kind, ast[id].subclass)?;
    for base in types {
        if cls.bind(types.py()).is_subclass(&base)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn live_object<'py>(py: Python<'py>, handle: &Handle) -> PyResult<Option<Bound<'py, Node>>> {
    let weak = registry()
        .objects
        .get(handle)
        .map(|(weak, _)| weak.clone_ref(py));
    weak.and_then(|weak| weak.bind(py).upgrade())
        .map(|found| found.cast_into().map_err(Into::into))
        .transpose()
}

fn new_node<'py>(
    py: Python<'py>,
    kind: Kind,
    subclass: Option<&'static Subclass>,
) -> PyResult<Bound<'py, Node>> {
    static NODE_NEW: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let cls = registered(py, kind, subclass)?;
    let node_new = NODE_NEW.get_or_try_init(py, || {
        Ok::<_, PyErr>(
            py.get_type::<Node>()
                .getattr(intern!(py, "__new__"))?
                .unbind(),
        )
    })?;
    node_new
        .bind(py)
        .call1((cls,))?
        .cast_into()
        .map_err(Into::into)
}

fn wrap_new<'py>(
    py: Python<'py>,
    handle: &Handle,
    kind: Kind,
    subclass: Option<&'static Subclass>,
    above: Option<Bound<'py, Node>>,
) -> PyResult<Bound<'py, Node>> {
    let node = new_node(py, kind, subclass)?;
    node.get().handle.get_or_init(|| handle.clone());
    let node = remember(&node, handle.clone())?;
    if let Some(above) = above {
        join(&node, &above);
    }
    Ok(node)
}

/// Wraps a lazily parsed [`ferrosql_core::compact::CompactTree`] without building a full `Ast`.
pub(crate) fn wrap_compact_root<'py>(
    py: Python<'py>,
    tree: ferrosql_core::compact::CompactTree,
) -> PyResult<Bound<'py, Node>> {
    let node = new_node(py, tree.root_kind(), None)?;
    *lock(&node.get().compact) = Some(Box::new(tree));
    Ok(node)
}

/// The object of a child node: the live one, else a new instance joined to `parent`'s ring.
fn wrap_child<'py>(
    py: Python<'py>,
    handle: &Handle,
    kind: Kind,
    subclass: Option<&'static Subclass>,
    parent: &Bound<'py, Node>,
) -> PyResult<Bound<'py, Node>> {
    if let Some(found) = live_object(py, handle)? {
        return Ok(found);
    }
    wrap_new(py, handle, kind, subclass, Some(parent.clone()))
}

/// The object of a node: the live one, else a new instance of its class.
pub(crate) fn wrap<'py>(py: Python<'py>, handle: &Handle) -> PyResult<Bound<'py, Node>> {
    if let Some(found) = live_object(py, handle)? {
        return Ok(found);
    }
    let (kind, subclass, above) = handle.with(&[], |tree, id, _| {
        (tree.ast[id].kind, tree.ast[id].subclass, holder(tree, id))
    });
    let above = above.map(|above| wrap(py, &above)).transpose()?;
    wrap_new(py, handle, kind, subclass, above)
}

/// Wraps a newly created detached root without registry/lock lookups or `holder()`.
pub(crate) fn wrap_fresh_root<'py>(
    py: Python<'py>,
    ast: Ast,
    root: NodeId,
) -> PyResult<Bound<'py, Node>> {
    let (kind, subclass) = (ast[root].kind, ast[root].subclass);
    let handle = Handle::new(ast, root);
    wrap_new(py, &handle, kind, subclass, None)
}

/// The objects of the statements of one parse, which share its arena.
pub fn wrap_roots<'py>(
    py: Python<'py>,
    ast: Ast,
    roots: &[Option<NodeId>],
) -> PyResult<Vec<Option<Bound<'py, PyAny>>>> {
    if let [Some(root)] = roots {
        return Ok(vec![Some(wrap_fresh_root(py, ast, *root)?.into_any())]);
    }
    let Some(first) = roots.iter().flatten().next().copied() else {
        return Ok(roots.iter().map(|_| None).collect());
    };
    // All handles are taken at once, so that no collection moves the ids in between
    let found = Handle::new(ast, first).with(&[], |tree, _, _| {
        let roots = roots.iter().map(|root| root.map(|root| tree.handle(root)));
        roots.collect::<Vec<_>>()
    });
    found
        .into_iter()
        .map(|handle| {
            let node = handle.map(|handle| wrap(py, &handle)).transpose()?;
            Ok(node.map(Bound::into_any))
        })
        .collect()
}

fn wrap_all<'py>(py: Python<'py>, handles: &[Handle]) -> PyResult<Vec<Bound<'py, Node>>> {
    handles.iter().map(|handle| wrap(py, handle)).collect()
}

/// How deep Python data may nest. Values drop and clone recursively, and containers may hold
/// themselves.
const MAX_NESTING: usize = 500;

thread_local!(static NESTING: Cell<usize> = const { Cell::new(0) });

/// One level of a conversion of nested Python data, until it is dropped.
pub(crate) struct Nesting(());

impl Nesting {
    pub(crate) fn enter() -> PyResult<Self> {
        Self::check(NESTING.get() + 1)?;
        NESTING.set(NESTING.get() + 1);
        Ok(Self(()))
    }

    pub(crate) fn check(depth: usize) -> PyResult<()> {
        match depth > MAX_NESTING {
            true => Err(PyRecursionError::new_err(
                "maximum recursion depth exceeded",
            )),
            false => Ok(()),
        }
    }
}

impl Drop for Nesting {
    fn drop(&mut self) {
        NESTING.set(NESTING.get() - 1);
    }
}

/// A Python value on its way into a tree: nodes are still handles.
enum Input {
    Value(Value),
    Node(usize),
    List(Vec<Input>),
    Tuple(Vec<Input>),
}

impl Input {
    /// `ids` are the ids of the collected handles, in the arena the value goes into.
    fn resolve(self, ids: &[NodeId]) -> Value {
        ferrosql_core::helper::maybe_grow(|| match self {
            Input::Value(value) => value,
            Input::Node(at) => Value::Node(ids[at]),
            Input::List(items) => {
                Value::List(items.into_iter().map(|item| item.resolve(ids)).collect())
            }
            Input::Tuple(items) => {
                Value::Tuple(items.into_iter().map(|item| item.resolve(ids)).collect())
            }
        })
    }
}

/// The member name of a `DType`, which is not always the Rust variant's.
fn dtype_name(dtype: ast::DType) -> &'static str {
    let found = DTYPES.iter().find(|(member, ..)| *member == dtype);
    found.map_or("UNKNOWN", |(_, name, _)| name)
}

/// The `DType` of a member of Python's `DType`.
fn dtype_of(value: &Bound<'_, PyAny>) -> Option<ast::DType> {
    let members = DTYPE_MEMBERS.get(value.py())?;
    let at = members.iter().position(|member| value.is(member))?;
    Some(DTYPES[at].0)
}

/// Converts exactly the types the core distinguishes; anything else is kept as it is.
/// Lists in `meta` are not converted: they must stay the caller's objects.
fn input(value: &Bound<'_, PyAny>, space: Space, handles: &mut Vec<Handle>) -> PyResult<Input> {
    ferrosql_core::helper::maybe_grow(|| {
        let _nesting = Nesting::enter()?;
        let py = value.py();
        let scalar = |value| Ok(Input::Value(value));
        if value.is_none() {
            return scalar(Value::None);
        }
        if let Ok(node) = value.cast::<Node>() {
            handles.push(handle(node)?);
            return Ok(Input::Node(handles.len() - 1));
        }
        if value.is_exact_instance_of::<PyBool>() {
            return scalar(Value::Bool(value.extract()?));
        }
        if value.is_exact_instance_of::<PyInt>() {
            return scalar(match value.extract() {
                Ok(number) => Value::Int(number),
                Err(_) => Value::BigInt(value.str()?.to_string()),
            });
        }
        if value.is_exact_instance_of::<PyString>()
            && let Ok(text) = value.extract::<String>()
        {
            return scalar(Value::from(text));
        }
        if let Some(dtype) = dtype_of(value) {
            return scalar(Value::DType(dtype));
        }
        if space == Space::Args {
            let mut items = || {
                let items = value.try_iter()?;
                items
                    .map(|item| input(&item?, space, handles))
                    .collect::<PyResult<Vec<_>>>()
            };
            // sqlglot keeps an iterator as it is until it is read; reading it here could not end
            if value.cast::<PyIterator>().is_ok() {
                let message = "an iterator as an arg is not ported: pass list(..) of it";
                return Err(PyTypeError::new_err(message));
            }
            // A live view of a list passes `isinstance` but not `cast`
            if value.cast::<PyList>().is_ok()
                || value.getattr("__class__")?.is(py.get_type::<PyList>())
            {
                return Ok(Input::List(items()?));
            }
            // sqlglot keeps these as they are and only iterates them: they read as a tuple
            if value.cast::<PyTuple>().is_ok() || is_iterated(value)? {
                return Ok(Input::Tuple(items()?));
            }
            // Subclasses, `str` enums too, as their value: a node holds no Python object for text
            if let Ok(text) = value.cast::<PyString>() {
                return scalar(Value::from(text.to_cow()?.as_ref()));
            }
            if value.cast::<PyInt>().is_ok() {
                return scalar(match value.extract() {
                    Ok(number) => Value::Int(number),
                    Err(_) => Value::BigInt(value.str()?.to_string()),
                });
            }
        }
        scalar(Value::Host(Arc::new(host(value)?)))
    })
}

/// A set or a view of a dict.
fn is_iterated(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    static VIEWS: PyOnceLock<Py<PyTuple>> = PyOnceLock::new();
    let py = value.py();
    let views = VIEWS.get_or_try_init(py, || {
        let abc = py.import("collections.abc")?;
        let names = ["Set", "MappingView"];
        let found: PyResult<Vec<_>> = names.iter().map(|name| abc.getattr(*name)).collect();
        Ok::<_, PyErr>(PyTuple::new(py, found?)?.unbind())
    })?;
    value.is_instance(views.bind(py))
}

/// A Python object the tree only carries.
fn host(value: &Bound<'_, PyAny>) -> PyResult<Host> {
    Ok(Host {
        hash: value.hash().map_or(0, |hash| hash as u64),
        text: value.str()?.to_string(),
        truthy: value.is_truthy()?,
        object: Box::new(value.clone().unbind()),
    })
}

/// A value on its way out of a tree.
enum Output {
    Value(Value),
    Node(Handle),
    List(Vec<Output>),
    Tuple(Vec<Output>),
}

fn output(tree: &mut Session, value: &Value) -> Output {
    ferrosql_core::helper::maybe_grow(|| match value {
        Value::Node(id) => Output::Node(tree.handle(*id)),
        Value::List(values) => Output::List(values.iter().map(|v| output(tree, v)).collect()),
        Value::Tuple(values) => Output::Tuple(values.iter().map(|v| output(tree, v)).collect()),
        value => Output::Value(value.clone()),
    })
}

fn host_object(host: &Host) -> Option<&Py<PyAny>> {
    let object: &dyn Any = &*host.object;
    object.downcast_ref()
}

fn object<'py>(py: Python<'py>, value: Output) -> PyResult<Bound<'py, PyAny>> {
    ferrosql_core::helper::maybe_grow(|| {
        Ok(match value {
            Output::Node(handle) => wrap(py, &handle)?.into_any(),
            Output::List(values) => {
                let values: PyResult<Vec<_>> = values.into_iter().map(|v| object(py, v)).collect();
                PyList::new(py, values?)?.into_any()
            }
            Output::Tuple(values) => {
                let values: PyResult<Vec<_>> = values.into_iter().map(|v| object(py, v)).collect();
                PyTuple::new(py, values?)?.into_any()
            }
            Output::Value(value) => match value {
                Value::Bool(value) => value.into_pyobject(py)?.to_owned().into_any(),
                Value::Int(value) => value.into_pyobject(py)?.into_any(),
                Value::Str(value) => PyString::new(py, &value).into_any(),
                Value::BigInt(digits) => py.get_type::<PyInt>().call1((digits,))?,
                Value::DType(value) => DTYPE_MEMBERS
                    .get(py)
                    .and_then(|members| members.get(value as usize))
                    .map_or_else(|| py.None(), |member| member.clone_ref(py))
                    .into_bound(py),
                Value::Host(host) => host_object(&host)
                    .map_or_else(|| py.None(), |object| object.clone_ref(py))
                    .into_bound(py),
                Value::None | Value::Node(_) | Value::List(_) | Value::Tuple(_) => {
                    py.None().into_bound(py)
                }
            },
        })
    })
}

/// Which dict of a node: `args` or `meta`.
#[derive(Clone, Copy, PartialEq)]
enum Space {
    Args,
    Meta,
}

impl<'py> FromPyObject<'_, 'py> for Space {
    type Error = PyErr;

    fn extract(value: Borrowed<'_, 'py, PyAny>) -> PyResult<Self> {
        match value.extract::<&str>()? {
            "args" => Ok(Space::Args),
            "meta" => Ok(Space::Meta),
            space => Err(PyValueError::new_err(format!("unknown space {space}"))),
        }
    }
}

impl Space {
    fn get<'a>(self, ast: &'a Ast, id: NodeId, key: &str) -> Option<&'a Value> {
        let node = &ast[id];
        match self {
            Space::Args => node.args.contains_key(key).then(|| node.args.get(key)),
            Space::Meta => node.meta.contains_key(key).then(|| node.meta.get(key)),
        }
    }
}

/// Reads one node of the object's tree.
fn read<R>(node: &Bound<'_, Node>, fun: impl FnOnce(&Ast, NodeId) -> R) -> PyResult<R> {
    Ok(handle(node)?.with(&[], |tree, id, _| fun(tree.ast, id)))
}

/// The objects of the nodes that `fun` picks.
fn related<'py>(
    node: &Bound<'py, Node>,
    fun: impl FnOnce(&Ast, NodeId) -> Vec<NodeId>,
) -> PyResult<Vec<Bound<'py, Node>>> {
    let found = handle(node)?.with(&[], |tree, id, _| {
        let ids = fun(tree.ast, id);
        ids.into_iter()
            .map(|id| tree.handle(id))
            .collect::<Vec<_>>()
    });
    wrap_all(node.py(), &found)
}

fn one<'py>(
    node: &Bound<'py, Node>,
    fun: impl FnOnce(&Ast, NodeId) -> Option<NodeId>,
) -> PyResult<Option<Bound<'py, Node>>> {
    Ok(related(node, |ast, id| fun(ast, id).into_iter().collect())?.pop())
}

fn parent<'py>(node: &Bound<'py, Node>) -> PyResult<Option<Bound<'py, Node>>> {
    one(node, |ast, id| ast[id].parent)
}

/// Where [`write`] puts its value, relative to the node.
#[derive(Clone, Copy)]
enum Place {
    Under,
    Instead,
}

fn write(
    node: &Bound<'_, Node>,
    value: &Bound<'_, PyAny>,
    space: Space,
    place: Place,
    fun: impl FnOnce(&mut Ast, NodeId, Value),
) -> PyResult<()> {
    let mut handles = Vec::new();
    let value = input(value, space, &mut handles)?;
    let written = handle(node)?.with(&handles, |tree, id, ids| {
        let value = value.resolve(ids);
        tree.ast.mark_tupled(&value);
        // `replace` puts the value next to `id`, `set` and `append` under it.
        let parent = match place {
            Place::Under => Some(id),
            // replacing a node by its own parent does nothing
            Place::Instead => tree.ast[id]
                .parent
                .filter(|&parent| value != Value::Node(parent)),
        };
        if matches!(space, Space::Args)
            && parent.is_some_and(|parent| tree.ast.closes_cycle(parent, &value))
        {
            return Err(PyRecursionError::new_err("a node cannot contain itself"));
        }
        fun(tree.ast, id, value);
        Ok(parented_or_free(tree.ast, ids, &handles))
    })?;
    hold(node, &written)
}

/// The inputs which a tree holds: all but the nodes which only a tuple has, which get no parent
/// and so keep no tree alive, as in sqlglot.
fn parented_or_free(ast: &Ast, ids: &[NodeId], inputs: &[Handle]) -> Vec<Handle> {
    let inputs = ids.iter().zip(inputs);
    let held = inputs.filter(|&(&id, _)| !ast[id].in_tuple || ast[id].parent.is_some());
    held.map(|(_, input)| input.clone()).collect()
}

/// The nodes of `inputs` are now part of the tree of `node`.
fn hold(node: &Bound<'_, Node>, inputs: &[Handle]) -> PyResult<()> {
    for input in inputs {
        join(node, &wrap(node.py(), input)?);
    }
    Ok(())
}

/// `Ast::repr` recurses, so a deeper tree would overflow the stack and end the process.
const MAX_REPR_DEPTH: usize = 4000;

fn is_deeper(ast: &Ast, id: NodeId, limit: usize) -> bool {
    let mut level = vec![id];
    for _ in 0..limit {
        level = level
            .iter()
            .flat_map(|id| ast.iter_expressions(*id))
            .collect();
        if level.is_empty() {
            return false;
        }
    }
    true
}

#[pymethods]
impl Node {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self {
            handle: OnceLock::new(),
            compact: Mutex::default(),
            next: Mutex::default(),
            set: Mutex::default(),
        }
    }

    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        // Only `join` holds the lock, which runs no Python code and so no collection
        match self.next.try_lock() {
            Ok(next) => visit.call(&*next),
            Err(_) => Ok(()),
        }
    }

    fn __clear__(&self) {
        *lock(&self.compact) = None;
        // The whole ring is garbage: undone here one by one, as dropping one link would
        // free the objects recursively and overflow the stack
        let mut next = lock(&self.next).take();
        while let Some(node) = next {
            next = lock(&node.get().next).take();
        }
    }

    #[staticmethod]
    fn _register(cls: &Bound<'_, PyType>, name: &str) -> PyResult<()> {
        let kind = Kind::from_name(name)
            .ok_or_else(|| PyRuntimeError::new_err(format!("unknown expression class {name}")))?;
        let mut registry = registry();
        registry.classes.insert(cls.as_ptr() as usize, (kind, None));
        registry.kinds.insert(kind, cls.clone().unbind());
        registry
            .keys
            .extend(kind.info().arg_types.iter().map(|(key, _)| *key));
        Ok(())
    }

    #[staticmethod]
    fn _freeze_registry(py: Python<'_>) {
        let _ = KIND_CLASSES.get_or_init(py, || {
            let registry = registry();
            let len = registry
                .kinds
                .keys()
                .map(|k| *k as usize)
                .max()
                .map_or(0, |m| m + 1);
            let mut vec: Vec<Option<Py<PyType>>> = (0..len).map(|_| None).collect();
            for (&kind, cls) in &registry.kinds {
                if let Some(slot) = vec.get_mut(kind as usize) {
                    *slot = Some(cls.clone_ref(py));
                }
            }
            vec
        });
    }

    // py: expressions/core.py::Expression.__init__
    fn _init(slf: &Bound<'_, Self>, args: &Bound<'_, PyDict>) -> PyResult<()> {
        let mut handles = Vec::new();
        let mut found = Vec::new();
        for (key, value) in args {
            let key = arg_key(key.extract()?);
            found.push((key, input(&value, Space::Args, &mut handles)?));
        }
        let held = handle(slf)?.with(&handles, |tree, id, ids| {
            let args: Vec<_> = found
                .into_iter()
                .map(|(key, value)| (key, value.resolve(ids)))
                .collect();
            args.iter()
                .for_each(|(_, value)| tree.ast.mark_tupled(value));
            tree.ast.init(id, args);
            parented_or_free(tree.ast, ids, &handles)
        });
        hold(slf, &held)
    }

    fn _keys(slf: &Bound<'_, Self>, space: Space) -> PyResult<Vec<String>> {
        read(slf, |ast, id| {
            let owned = |(key, _): (&str, &Value)| key.to_owned();
            match space {
                Space::Args => ast[id].args.iter().map(owned).collect(),
                Space::Meta => ast[id].meta.iter().map(owned).collect(),
            }
        })
    }

    /// `(found, value)`; a list arg reads as the `_LIST` marker.
    fn _lookup<'py>(
        slf: &Bound<'py, Self>,
        space: Space,
        key: &str,
    ) -> PyResult<(bool, Bound<'py, PyAny>)> {
        let py = slf.py();
        let found = handle(slf)?.with(&[], |tree, id, _| {
            let value = space.get(tree.ast, id, key)?;
            // A list is not copied out: Python views it live
            let value = (!matches!(value, Value::List(_))).then(|| value.clone());
            Some(value.map(|value| output(tree, &value)))
        });
        Ok(match found {
            None => (false, py.None().into_bound(py)),
            Some(Some(value)) => {
                let value = object(py, value)?;
                if let Ok(found) = value.cast::<Node>() {
                    join(slf, found);
                }
                (true, value)
            }
            Some(None) => {
                let marker = LIST.get(py).map(|marker| marker.clone_ref(py));
                (true, marker.unwrap_or_else(|| py.None()).into_bound(py))
            }
        })
    }

    /// `node.args[key] = value`: no parent links, no hash invalidation.
    fn _put(
        slf: &Bound<'_, Self>,
        space: Space,
        key: &str,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let arg = (space == Space::Args).then(|| arg_key(key));
        write(
            slf,
            value,
            space,
            Place::Under,
            |ast, id, value| match arg {
                Some(key) => ast[id].args.insert(key, value),
                None => ast[id].meta.insert(Cow::Owned(key.to_owned()), value),
            },
        )
    }

    fn _del(slf: &Bound<'_, Self>, space: Space, key: &str) -> PyResult<bool> {
        handle(slf)?.with(&[], |tree, id, _| {
            let found = space.get(tree.ast, id, key).is_some();
            match space {
                Space::Args => tree.ast[id].args.remove(key),
                Space::Meta => tree.ast[id].meta.remove(key),
            };
            Ok(found)
        })
    }

    /// The items of the list arg `key`, or of the comments when `key` is None.
    fn _read<'py>(slf: &Bound<'py, Self>, key: Option<&str>) -> PyResult<Bound<'py, PyList>> {
        let py = slf.py();
        let Some(key) = key else {
            let comments = read(slf, |ast, id| ast[id].comments.clone())?;
            return PyList::new(py, comments);
        };
        let items = handle(slf)?.with(&[], |tree, id, _| {
            let items = tree.ast.get(id, key).items().to_vec();
            items
                .iter()
                .map(|item| output(tree, item))
                .collect::<Vec<_>>()
        });
        let items: PyResult<Vec<_>> = items.into_iter().map(|item| object(py, item)).collect();
        PyList::new(py, items?)
    }

    fn _len(slf: &Bound<'_, Self>, key: Option<&str>) -> PyResult<usize> {
        read(slf, |ast, id| match key {
            Some(key) => ast.get(id, key).items().len(),
            None => ast[id].comments.len(),
        })
    }

    fn _item<'py>(
        slf: &Bound<'py, Self>,
        key: Option<&str>,
        index: isize,
    ) -> PyResult<Bound<'py, PyAny>> {
        let Some(key) = key else {
            return Self::_read(slf, None)?.as_any().get_item(index);
        };
        let item = handle(slf)?.with(&[], |tree, id, _| {
            let items = tree.ast.get(id, key).items();
            let at = if index < 0 {
                index.checked_add_unsigned(items.len())?
            } else {
                index
            };
            let item = items.get(usize::try_from(at).ok()?)?.clone();
            Some(output(tree, &item))
        });
        match item {
            Some(item) => object(slf.py(), item),
            None => Err(pyo3::exceptions::PyIndexError::new_err(
                "list index out of range",
            )),
        }
    }

    /// Stores a mutated list (or the comments) as Python's in-place mutation leaves it.
    fn _write(slf: &Bound<'_, Self>, key: Option<&str>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let Some(key) = key else {
            let comments: Option<Vec<String>> = value.extract()?;
            return handle(slf)?.with(&[], |tree, id, _| {
                tree.ast[id].empty_comments = comments.is_some();
                tree.ast[id].comments = comments.unwrap_or_default();
                Ok(())
            });
        };
        Self::_put(slf, Space::Args, key, value)
    }

    fn _has_comments(slf: &Bound<'_, Self>) -> PyResult<bool> {
        read(slf, |ast, id| {
            ast[id].empty_comments || !ast[id].comments.is_empty()
        })
    }

    /// Sets (`Some`) or reads whether `_meta` is a dict, possibly empty.
    #[pyo3(signature = (value=None))]
    fn _has_meta(slf: &Bound<'_, Self>, value: Option<bool>) -> PyResult<bool> {
        handle(slf)?.with(&[], |tree, id, _| {
            let node = &mut tree.ast[id];
            node.empty_meta = value.unwrap_or(node.empty_meta);
            Ok(node.empty_meta || node.meta.iter().next().is_some())
        })
    }

    #[getter]
    fn get_parent<'py>(slf: &Bound<'py, Self>) -> PyResult<Option<Bound<'py, Node>>> {
        parent(slf)
    }

    #[setter]
    fn set_parent(slf: &Bound<'_, Self>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        write(slf, value, Space::Meta, Place::Under, |ast, id, value| {
            ast[id].parent = value.as_node()
        })
    }

    #[getter]
    fn get_arg_key(slf: &Bound<'_, Self>) -> PyResult<Option<Key>> {
        read(slf, |ast, id| ast[id].arg_key.clone())
    }

    #[setter]
    fn set_arg_key(slf: &Bound<'_, Self>, value: Option<&str>) -> PyResult<()> {
        let value = value.map(arg_key);
        handle(slf)?.with(&[], |tree, id, _| tree.ast[id].arg_key = value);
        Ok(())
    }

    #[getter]
    fn get_index(slf: &Bound<'_, Self>) -> PyResult<Option<usize>> {
        read(slf, |ast, id| ast[id].index)
    }

    #[setter]
    fn set_index(slf: &Bound<'_, Self>, value: Option<usize>) -> PyResult<()> {
        handle(slf)?.with(&[], |tree, id, _| tree.ast[id].index = value);
        Ok(())
    }

    #[getter(_type)]
    fn dtype<'py>(slf: &Bound<'py, Self>) -> PyResult<Option<Bound<'py, Node>>> {
        let found = one(slf, |ast, id| ast[id].dtype)?;
        if let Some(found) = &found {
            join(slf, found);
        }
        Ok(found)
    }

    #[setter(_type)]
    fn set_dtype(slf: &Bound<'_, Self>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        write(slf, value, Space::Meta, Place::Under, |ast, id, value| {
            ast[id].dtype = value.as_node()
        })
    }

    #[getter]
    fn _hash(slf: &Bound<'_, Self>) -> PyResult<Option<isize>> {
        read(slf, |ast, id| ast.cached_hash(id).map(|hash| hash as isize))
    }

    // py: expressions/core.py::Expression.__hash__
    fn __hash__(slf: &Bound<'_, Self>) -> PyResult<isize> {
        read(slf, |ast, id| ast.hash(id) as isize)
    }

    // py: expressions/core.py::Expression.__eq__
    fn __eq__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        if slf.is(other) {
            return Ok(true);
        }
        match other.cast::<Node>() {
            // Hashed one after the other: comparing must not merge the trees
            Ok(node) if slf.get_type().is(other.get_type()) => {
                Ok(Self::__hash__(slf)? == Self::__hash__(node)?)
            }
            _ => Ok(false),
        }
    }

    fn __ne__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(!Self::__eq__(slf, other)?)
    }

    // py: expressions/core.py::Expression.sql
    #[pyo3(signature = (dialect=None, copy=true, **opts))]
    fn sql(
        slf: &Bound<'_, Self>,
        dialect: Option<&Bound<'_, PyAny>>,
        copy: bool,
        opts: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let dialect = resolve(dialect)?;
        let options = generator_options(slf.py(), opts)?;
        if slf.get().handle.get().is_none()
            && dialect.user.is_none()
            && let Some(out) = lock(&slf.get().compact)
                .as_ref()
                .and_then(|tree| tree.write(&dialect, &options))
        {
            emit_logs(slf.py())?;
            return Ok(out);
        }
        // An override runs Python, so then the generator gets a copy outside the lock, whatever
        // `copy` says
        let sql = match dialect.user.is_some() {
            true => {
                let mut ast = Ast::new();
                let root = handle(slf)?.with(&[], |tree, id, _| ast.copy_from(tree.ast, id));
                dialect.generate(&mut ast, root, options)
            }
            false => {
                let handle = handle(slf)?;
                let run = |tree: &mut Session<'_>, id: NodeId, opts: GeneratorOptions| match copy {
                    true => dialect.generate(tree.ast, id, opts),
                    false => dialect.generate_in_place(tree.ast, id, opts),
                };
                // Avoid GIL detach/reattach on small uncontended trees; fall back when busy/large.
                match handle.try_with_small(4096, |tree, id| run(tree, id, options.clone())) {
                    Some(sql) => sql,
                    None => slf
                        .py()
                        .detach(|| handle.with(&[], |tree, id, _| run(tree, id, options))),
                }
            }
        };
        emit_logs(slf.py())?;
        sql.map_err(|error| to_py(slf.py(), &error))
    }

    // py: expressions/core.py::Expression.__str__
    fn __str__(slf: &Bound<'_, Self>) -> PyResult<String> {
        Self::sql(slf, None, true, None)
    }

    // py: expressions/core.py::Expression.__repr__
    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        Self::_text(slf, false)
    }

    /// `repr(self)`, or `to_s()` if `verbose`.
    fn _text(slf: &Bound<'_, Self>, verbose: bool) -> PyResult<String> {
        let sys = slf.py().import("sys")?;
        let limit: usize = sys.call_method0("getrecursionlimit")?.extract()?;
        let limit = limit.min(MAX_REPR_DEPTH);
        let text = read(slf, |ast, id| {
            (!is_deeper(ast, id, limit)).then(|| match verbose {
                true => ast.repr_verbose(id),
                false => ast.repr(id),
            })
        })?;
        text.ok_or_else(|| PyRecursionError::new_err("maximum recursion depth exceeded"))
    }

    fn text(slf: &Bound<'_, Self>, key: &str) -> PyResult<String> {
        read(slf, |ast, id| ast.text(id, key).to_owned())
    }

    #[getter]
    fn name(slf: &Bound<'_, Self>) -> PyResult<String> {
        read(slf, |ast, id| ast.name(id).to_owned())
    }

    #[getter]
    fn alias(slf: &Bound<'_, Self>) -> PyResult<String> {
        read(slf, |ast, id| ast.alias(id).to_owned())
    }

    #[getter]
    fn alias_or_name(slf: &Bound<'_, Self>) -> PyResult<String> {
        read(slf, |ast, id| ast.alias_or_name(id).to_owned())
    }

    /// Name of the output column if this expression is a selection.
    ///
    /// If the Expr has no output name, an empty string is returned.
    ///
    /// Example:
    ///     >>> from sqlglot import parse_one
    ///     >>> parse_one("SELECT a").expressions[0].output_name
    ///     'a'
    ///     >>> parse_one("SELECT b AS c").expressions[0].output_name
    ///     'c'
    ///     >>> parse_one("SELECT 1 + 2").expressions[0].output_name
    ///     ''
    #[getter]
    fn output_name(slf: &Bound<'_, Self>) -> PyResult<String> {
        read(slf, |ast, id| ast.output_name(id).to_owned())
    }

    #[getter]
    fn alias_column_names(slf: &Bound<'_, Self>) -> PyResult<Vec<String>> {
        read(slf, |ast, id| {
            ast.alias_column_names(id)
                .into_iter()
                .map(str::to_owned)
                .collect()
        })
    }

    #[getter]
    fn is_star(slf: &Bound<'_, Self>) -> PyResult<bool> {
        read(slf, |ast, id| ast.is_star(id))
    }

    #[getter]
    fn is_string(slf: &Bound<'_, Self>) -> PyResult<bool> {
        read(slf, |ast, id| ast.is_string(id))
    }

    #[getter]
    fn is_number(slf: &Bound<'_, Self>) -> PyResult<bool> {
        read(slf, |ast, id| ast.is_number(id))
    }

    #[getter]
    fn is_int(slf: &Bound<'_, Self>) -> PyResult<bool> {
        read(slf, |ast, id| ast.is_int(id))
    }

    fn is_leaf(slf: &Bound<'_, Self>) -> PyResult<bool> {
        read(slf, |ast, id| ast.is_leaf(id))
    }

    #[getter]
    fn depth(slf: &Bound<'_, Self>) -> PyResult<usize> {
        read(slf, |ast, id| ast.depth(id))
    }

    fn root<'py>(slf: &Bound<'py, Self>) -> PyResult<Option<Bound<'py, Node>>> {
        one(slf, |ast, id| Some(ast.root(id)))
    }

    // py: expressions/core.py::Expression.find_ancestor
    #[pyo3(signature = (*expression_types))]
    fn find_ancestor<'py>(
        slf: &Bound<'py, Self>,
        expression_types: &Bound<'py, PyTuple>,
    ) -> PyResult<Option<Bound<'py, Node>>> {
        if are_plain(expression_types) {
            let found = handle(slf)?.with(&[], |tree, id, _| {
                let mut above = tree.ast[id].parent;
                while let Some(id) = above {
                    if is_any(expression_types, tree.ast, id)? {
                        return Ok::<_, PyErr>(Some(tree.handle(id)));
                    }
                    above = tree.ast[id].parent;
                }
                Ok(None)
            })?;
            return found.map(|found| wrap(slf.py(), &found)).transpose();
        }
        let mut ancestor = parent(slf)?;
        while let Some(node) = &ancestor {
            if node.is_instance(expression_types)? {
                break;
            }
            ancestor = parent(node)?;
        }
        Ok(ancestor)
    }

    #[getter]
    fn parent_select<'py>(slf: &Bound<'py, Self>) -> PyResult<Option<Bound<'py, Node>>> {
        one(slf, |ast, id| ast.parent_select(id))
    }

    #[getter]
    fn same_parent(slf: &Bound<'_, Self>) -> PyResult<bool> {
        Ok(parent(slf)?.is_some_and(|parent| parent.get_type().is(slf.get_type())))
    }

    // py: expressions/core.py::Expression.unnest
    // py: expressions/query.py::Subquery.unnest
    fn unnest<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let kind = |node: &Bound<'_, Node>| read(node, |ast, id| (ast[id].kind, ast[id].subclass));
        let is_subquery = kind(slf)?.0.is_subclass(Kind::Subquery);
        let mut found = slf.clone().into_any();
        while let Ok(node) = found.cast::<Node>() {
            let (kind, subclass) = kind(node)?;
            // A subquery unwraps any subquery kind; a Paren only if it has no subclass
            let is_wrapper = match is_subquery {
                true => kind.is_subclass(Kind::Subquery),
                false => kind == Kind::Paren && subclass.is_none(),
            };
            if !is_wrapper {
                break;
            }
            found = node.getattr("this")?;
        }
        Ok(found)
    }

    // py: expressions/core.py::Expression.unalias
    fn unalias<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        match read(slf, |ast, id| ast.is(id, Kind::Alias))? {
            true => slf.getattr("this"),
            false => Ok(slf.clone().into_any()),
        }
    }

    // py: expressions/core.py::Expression.unnest_operands
    /// The query whose `selects` a set operation has: the leftmost. A loop, as a long chain of
    /// unions is nested in `this`.
    // py: expressions/query.py::SetOperation.selects
    fn _leftmost<'py>(slf: &Bound<'py, Self>) -> PyResult<Option<Bound<'py, Node>>> {
        one(slf, |ast, id| {
            let mut side = ast.unnest(ast.child(id, "this")?);
            while ast.is(side, Kind::SetOperation) {
                side = ast.unnest(ast.child(side, "this")?);
            }
            Some(side)
        })
    }

    fn unnest_operands<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyTuple>> {
        let children = related(slf, |ast, id| ast.iter_expressions(id).collect())?;
        let found: PyResult<Vec<_>> = children.iter().map(Node::unnest).collect();
        PyTuple::new(slf.py(), found?)
    }

    // py: expressions/core.py::Expression.walk
    #[pyo3(signature = (bfs=true, prune=None))]
    fn walk(slf: &Bound<'_, Self>, bfs: bool, prune: Option<Py<PyAny>>) -> Walker {
        Walker::new(slf, bfs, Filter::Prune(prune))
    }

    #[pyo3(signature = (prune=None))]
    fn bfs(slf: &Bound<'_, Self>, prune: Option<Py<PyAny>>) -> Walker {
        Walker::new(slf, true, Filter::Prune(prune))
    }

    #[pyo3(signature = (prune=None))]
    fn dfs(slf: &Bound<'_, Self>, prune: Option<Py<PyAny>>) -> Walker {
        Walker::new(slf, false, Filter::Prune(prune))
    }

    // py: expressions/core.py::Expression.find_all
    #[pyo3(signature = (*expression_types, bfs=true))]
    fn find_all<'py>(
        slf: &Bound<'py, Self>,
        expression_types: &Bound<'py, PyTuple>,
        bfs: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let types = expression_types.clone().unbind();
        Ok(match are_plain(expression_types) {
            true => Bound::new(py, Finder::new(slf, bfs, types)?)?.into_any(),
            false => Bound::new(py, Walker::new(slf, bfs, Filter::Types(types)))?.into_any(),
        })
    }

    // py: expressions/core.py::Expression.find
    #[pyo3(signature = (*expression_types, bfs=true))]
    fn find<'py>(
        slf: &Bound<'py, Self>,
        expression_types: &Bound<'py, PyTuple>,
        bfs: bool,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let py = slf.py();
        let types = expression_types.clone().unbind();
        if are_plain(expression_types) {
            let found = Finder::new(slf, bfs, types)?.search(py, false)?;
            return Ok(found.map(Bound::into_any));
        }
        Walker::new(slf, bfs, Filter::Types(types)).__next__(py)
    }

    // py: expressions/core.py::Expression.flatten
    #[pyo3(signature = (unnest=true))]
    fn flatten(slf: &Bound<'_, Self>, unnest: bool) -> Walker {
        let class = slf.get_type().unbind();
        Walker::new(slf, false, Filter::Flatten { class, unnest })
    }

    // py: expressions/core.py::Expression.__deepcopy__
    fn copy<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, Node>> {
        let py = slf.py();
        let (copy, meta) = handle(slf)?.with(&[], |tree, id, _| {
            let root = tree.ast.copy(id);
            let mut meta = Vec::new();
            let nodes: Vec<_> = tree.ast.dfs(root).collect();
            for node in nodes {
                let found: Vec<_> = tree.ast[node]
                    .meta
                    .iter()
                    .filter_map(|(key, value)| match value {
                        Value::Host(host) => Some((key.to_owned(), Arc::clone(host))),
                        _ => None,
                    })
                    .collect();
                for (key, host) in found {
                    meta.push((tree.handle(node), key, host));
                }
            }
            (tree.handle(root), meta)
        });
        if !meta.is_empty() {
            let deepcopy = py.import("copy")?.getattr("deepcopy")?;
            for (node, key, host) in meta {
                let Some(value) = host_object(&host) else {
                    continue;
                };
                let value = deepcopy.call1((value,))?;
                Self::_put(&wrap(py, &node)?, Space::Meta, &key, &value)?;
            }
        }
        wrap(py, &copy)
    }

    // py: expressions/core.py::Expression.set
    fn _set(
        slf: &Bound<'_, Self>,
        arg_key: &str,
        value: &Bound<'_, PyAny>,
        index: Option<isize>,
        overwrite: bool,
    ) -> PyResult<()> {
        let key = ast::arg_key(arg_key);
        write(
            slf,
            value,
            Space::Args,
            Place::Under,
            |ast, id, value| match index {
                Some(index) => ast.set_at(id, key, value, index, overwrite),
                None => ast.set(id, key, value),
            },
        )
    }

    // py: expressions/core.py::Expression.append
    fn append(slf: &Bound<'_, Self>, arg_key: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let key = ast::arg_key(arg_key);
        write(slf, value, Space::Args, Place::Under, |ast, id, value| {
            ast.append(id, key, value)
        })
    }

    // py: expressions/core.py::Expression.replace
    /// Swap out this expression with a new expression.
    ///
    /// For example::
    ///
    ///     >>> import sqlglot
    ///     >>> tree = sqlglot.parse_one("SELECT x FROM tbl")
    ///     >>> tree.find(sqlglot.exp.Column).replace(sqlglot.exp.column("y"))
    ///     Column(
    ///       this=Identifier(this=y, quoted=False))
    ///     >>> tree.sql()
    ///     'SELECT y FROM tbl'
    ///
    /// Args:
    ///     expression (T): new node
    ///
    /// Returns:
    ///     T: The new expression or expressions.
    fn replace<'py>(
        slf: &Bound<'py, Self>,
        expression: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        write(
            slf,
            &expression,
            Space::Args,
            Place::Instead,
            |ast, id, value| {
                ast.replace(id, value);
            },
        )?;
        Ok(expression)
    }

    // py: expressions/core.py::Expression.pop
    fn pop<'a, 'py>(slf: &'a Bound<'py, Self>) -> PyResult<&'a Bound<'py, Self>> {
        handle(slf)?.with(&[], |tree, id, _| tree.ast.pop(id));
        Ok(slf)
    }

    // py: expressions/core.py::Expression.add_comments
    #[pyo3(signature = (comments=None, prepend=false))]
    fn add_comments(
        slf: &Bound<'_, Self>,
        comments: Option<Vec<String>>,
        prepend: bool,
    ) -> PyResult<()> {
        handle(slf)?.with(&[], |tree, id, _| {
            tree.ast[id].empty_comments = true;
            tree.ast
                .add_comments(id, &comments.unwrap_or_default(), prepend);
        });
        Ok(())
    }

    // py: expressions/core.py::Expression.pop_comments
    fn pop_comments(slf: &Bound<'_, Self>) -> PyResult<Vec<String>> {
        handle(slf)?.with(&[], |tree, id, _| {
            tree.ast[id].empty_comments = false;
            Ok(tree.ast.pop_comments(id))
        })
    }

    // py: expressions/core.py::Expression.iter_expressions
    fn _iter_expressions(slf: &Bound<'_, Self>, reverse: bool) -> Children {
        Children {
            node: slf.clone().unbind(),
            cursor: ChildCursor::new(reverse),
        }
    }

    // py: expressions/core.py::Expression.update_positions
    fn _update_positions(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        positions: [Bound<'_, PyAny>; 4],
    ) -> PyResult<()> {
        if let Ok(other) = other.cast::<Node>() {
            let other = [handle(other)?];
            handle(slf)?.with(&other, |tree, id, others| {
                for &other in others {
                    tree.ast.copy_positions(id, other);
                }
            });
            return Ok(());
        }
        // A token gives its own positions
        let mut handles = Vec::new();
        let mut found = Vec::new();
        for (name, value) in ["line", "col", "start", "end"].into_iter().zip(positions) {
            let value = match other.is_none() {
                true => value,
                false => other.getattr(name)?,
            };
            found.push(input(&value, Space::Meta, &mut handles)?);
        }
        let found: Result<[Input; 4], _> = found.try_into();
        if let Ok(found) = found {
            handle(slf)?.with(&handles, |tree, id, ids| {
                let positions = found.map(|position| position.resolve(ids));
                tree.ast.update_positions(id, positions);
            });
        }
        Ok(())
    }

    // py: expressions/core.py::Expression.to_py
    fn _to_py<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        // An arg that only Python can read: `None`, or an object such as a float
        let (kind, is_plain, is_number) = read(slf, |ast, id| {
            let is_plain = matches!(
                ast.this(id),
                Value::Str(_) | Value::Int(_) | Value::BigInt(_)
            );
            (ast[id].kind, is_plain, ast.is_number(id))
        })?;
        match kind {
            Kind::Boolean if !is_plain => return slf.getattr("this"),
            Kind::Literal if !is_plain => {
                let this = slf.getattr("this")?;
                if !is_number {
                    return Ok(this);
                }
                let int = py.get_type::<PyInt>().call1((&this,));
                return int.or_else(|error| match error.is_instance_of::<PyValueError>(py) {
                    true => decimal(py)?.call1((&this,)),
                    false => Err(error),
                });
            }
            _ => {}
        }
        match read(slf, |ast, id| ast.to_py(id))? {
            Ok(PyScalar::None) => Ok(py.None().into_bound(py)),
            Ok(PyScalar::Bool(value)) => Ok(PyBool::new(py, value).to_owned().into_any()),
            Ok(PyScalar::Int(digits)) => py.get_type::<PyInt>().call1((digits,)),
            Ok(PyScalar::Decimal(digits)) => decimal(py)?.call1((digits,)),
            Ok(PyScalar::Str(text)) => Ok(PyString::new(py, &text).into_any()),
            Err(ExprError::Invalid(message)) if message.starts_with("Invalid numeric") => {
                Err(PyValueError::new_err(message))
            }
            Err(_) => Err(not_convertible(slf)?),
        }
    }

    // py: expressions/datatypes.py::DataType.is_type
    fn _is_type(
        slf: &Bound<'_, Self>,
        dtypes: &Bound<'_, PyTuple>,
        check_nullable: bool,
    ) -> PyResult<bool> {
        let mut handles = Vec::new();
        let found: PyResult<Vec<_>> = dtypes
            .iter()
            .map(|dtype| {
                let parsed = builders::parse_type(&dtype, None, true)?;
                let dtype = parsed.map_or(dtype, Bound::into_any);
                input(&dtype, Space::Args, &mut handles)
            })
            .collect();
        let found = found?;
        let outcome = handle(slf)?.with(&handles, |tree, id, ids| {
            let values: Vec<_> = found.into_iter().map(|dtype| dtype.resolve(ids)).collect();
            tree.ast.expr_is_type(id, &values, check_nullable)
        });
        outcome.map_err(expr_error)
    }

    // py: expressions/core.py::Expression.error_messages
    #[pyo3(signature = (args=None))]
    fn error_messages(
        slf: &Bound<'_, Self>,
        args: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Vec<String>> {
        // Unknown args are checked only when the package's UNITTEST flag is set
        let module = slf.py().import("ferrosql.expressions")?;
        let is_testing = module.getattr("UNITTEST")?.is_truthy()?;
        let args_len = args.map(|args| args.len()).transpose()?;
        read(slf, |ast, id| {
            if is_testing {
                ast.check_args(id)?;
            }
            Ok(ast.error_messages(id, args_len))
        })?
        .map_err(|error: UnexpectedKeyword| PyTypeError::new_err(error.to_string()))
    }

    // py: expressions/core.py::Expression.transform
    #[pyo3(signature = (fun, *args, copy=true, **kwargs))]
    fn transform<'py>(
        slf: &Bound<'py, Self>,
        fun: &Bound<'py, PyAny>,
        args: &Bound<'py, PyTuple>,
        copy: bool,
        kwargs: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let start = if copy { Self::copy(slf)? } else { slf.clone() };
        let mut root: Option<Bound<'py, PyAny>> = None;
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            let parent = parent(&node)?;
            let (arg_key, index) = read(&node, |ast, id| (ast[id].arg_key.clone(), ast[id].index))?;
            let mut call = vec![node.clone().into_any()];
            call.extend(args);
            let new = fun.call(PyTuple::new(py, call)?, kwargs)?;
            let is_same = new.is(&node);
            match (&root, parent, arg_key) {
                (Some(found), Some(parent), Some(key)) if found.is_truthy()? && !is_same => {
                    let index = index.map(|index| index as isize);
                    parent.call_method1("set", (key, &new, index))?;
                }
                (Some(found), ..) if found.is_truthy()? => {}
                _ => root = Some(new),
            }
            if is_same {
                let mut children = related(&node, |ast, id| ast.iter_expressions(id).collect())?;
                children.reverse();
                stack.append(&mut children);
            }
        }
        root.filter(|root| root.is_truthy().unwrap_or(false))
            .ok_or_else(|| PyAssertionError::new_err(""))
    }
}

/// What a [`Walker`] yields and where it stops.
enum Filter {
    Prune(Option<Py<PyAny>>),
    Types(Py<PyTuple>),
    Flatten { class: Py<PyType>, unnest: bool },
}

/// `Parser.validate_expression`: the errors it collects, as `ParseError`s.
#[pyfunction]
#[pyo3(signature = (instance, dialect, **opts))]
fn _validate(
    instance: &Bound<'_, Node>,
    dialect: &str,
    opts: Option<&Bound<'_, PyDict>>,
) -> PyResult<Vec<PyErr>> {
    let options = parser_options(opts)?;
    let dialect = Dialect::get_or_raise(dialect).map_err(|error| to_py_attached(&error))?;
    let mut parser = Parser::new(dialect, options).map_err(|error| to_py_attached(&error))?;
    let ignored = options.error_level == ErrorLevel::Ignore;
    let testing = instance
        .py()
        .import("ferrosql.expressions")?
        .getattr("UNITTEST")?
        .is_truthy()?;
    let root = read(instance, |ast, id| {
        if testing && !ignored {
            ast.check_args(id)?;
        }
        Ok(parser.ast.copy_from(ast, id))
    })?
    .map_err(|error: UnexpectedKeyword| PyTypeError::new_err(error.to_string()))?;
    parser
        .validate_expression(root, None)
        .map_err(|error| to_py_attached(&error))?;
    let errors = parser.errors().iter().cloned();
    Ok(errors
        .map(|error| to_py_attached(&SqlglotError::Parse(error)))
        .collect())
}

// py: expressions/builders.py::apply_index_offset
#[pyfunction]
#[pyo3(signature = (this, expressions, offset, dialect=None, positional=false))]
fn apply_index_offset<'py>(
    this: &Bound<'py, Node>,
    expressions: &Bound<'py, PyAny>,
    offset: i64,
    dialect: Option<&Bound<'py, PyAny>>,
    positional: bool,
) -> PyResult<Bound<'py, PyAny>> {
    let py = this.py();
    if offset == 0 && expressions.is_exact_instance_of::<PyList>() {
        return Ok(expressions.clone());
    }
    let items = PyList::new(py, expressions.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
    if offset == 0 || items.len() != 1 {
        return Ok(items.into_any());
    }
    let dialect = resolve(dialect)?;
    let item = items.get_item(0)?;
    let other = handle(item.cast()?)?;
    let adjusted = handle(this)?.with(&[other], |tree, id, ids| {
        let mut generator = Generator::new(
            dialect.clone(),
            GeneratorOptions::default(),
            std::mem::take(tree.ast),
        )?;
        // The caller's index is annotated; only a shifted one is a new node
        let index = ids[0];
        let found =
            generator.apply_index_offset(Some(id), vec![index], offset, positional, dialect);
        *tree.ast = std::mem::take(&mut generator.ast);
        Ok::<_, SqlglotError>(found?.first().copied().filter(|&found| found != index).map(
            |found| {
                let mut ast = Ast::new();
                let root = ast.copy_from(tree.ast, found);
                (ast, root)
            },
        ))
    });
    emit_logs(py)?;
    if let Some((ast, root)) = adjusted.map_err(|error| to_py(py, &error))? {
        items.set_item(0, wrap(py, &Handle::new(ast, root))?)?;
    }
    Ok(items.into_any())
}

/// sqlglot's `bfs` and `dfs` generators: a node's children are read when the next one is asked for.
/// The live generator of `iter_expressions`.
#[pyclass(module = "ferrosql.expressions")]
struct Children {
    node: Py<Node>,
    cursor: ChildCursor,
}

#[pymethods]
impl Children {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__<'py>(&mut self, py: Python<'py>) -> PyResult<Option<Bound<'py, Node>>> {
        let parent = self.node.bind(py);
        let node = handle(parent)?;
        let found = node.with(&[], |tree, id, _| {
            let child = tree.ast.next_expression(id, &mut self.cursor);
            child.map(|child| {
                child.map(|child| {
                    (
                        tree.handle(child),
                        tree.ast[child].kind,
                        tree.ast[child].subclass,
                    )
                })
            })
        });
        let found = found.map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
        found
            .map(|(child, kind, subclass)| wrap_child(py, &child, kind, subclass, parent))
            .transpose()
    }
}

#[pyclass(module = "ferrosql.expressions")]
struct Walker {
    pending: VecDeque<Py<Node>>,
    last: Option<Py<Node>>,
    bfs: bool,
    filter: Filter,
}

impl Walker {
    fn new(root: &Bound<'_, Node>, bfs: bool, filter: Filter) -> Self {
        Self {
            pending: VecDeque::from([root.clone().unbind()]),
            last: None,
            bfs,
            filter,
        }
    }
}

#[pymethods]
impl Walker {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    // py: expressions/core.py::Expression.bfs
    // py: expressions/core.py::Expression.dfs
    fn __next__<'py>(&mut self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        loop {
            if let Some(last) = self.last.take() {
                let last = last.into_bound(py);
                let is_pruned = match &self.filter {
                    Filter::Prune(Some(prune)) => prune.bind(py).call1((&last,))?.is_truthy()?,
                    Filter::Flatten { class, .. } => {
                        parent(&last)?.is_some() && !last.get_type().is(class)
                    }
                    _ => false,
                };
                if !is_pruned {
                    let mut children = handle(&last)?.with(&[], |tree, id, _| {
                        let ids: Vec<_> = tree.ast.iter_expressions(id).collect();
                        ids.into_iter()
                            .map(|child| {
                                (
                                    tree.handle(child),
                                    tree.ast[child].kind,
                                    tree.ast[child].subclass,
                                )
                            })
                            .collect::<Vec<_>>()
                    });
                    if !self.bfs {
                        children.reverse();
                    }
                    for (child, kind, subclass) in children {
                        self.pending
                            .push_back(wrap_child(py, &child, kind, subclass, &last)?.unbind());
                    }
                }
            }
            let next = if self.bfs {
                self.pending.pop_front()
            } else {
                self.pending.pop_back()
            };
            let Some(node) = next else {
                return Ok(None);
            };
            let node = node.into_bound(py);
            self.last = Some(node.clone().unbind());
            match &self.filter {
                Filter::Prune(_) => return Ok(Some(node.into_any())),
                Filter::Types(types) if node.is_instance(types.bind(py))? => {
                    return Ok(Some(node.into_any()));
                }
                Filter::Flatten { class, unnest } if !node.get_type().is(class) => {
                    let is_subquery = node.getattr("is_subquery")?.is_truthy()?;
                    return match *unnest && !is_subquery {
                        true => Node::unnest(&node).map(Some),
                        false => Ok(Some(node.into_any())),
                    };
                }
                _ => {}
            }
        }
    }
}

/// A node still to be visited by a [`Finder`]: an id while its tree is locked, else a handle.
enum Pending {
    Id(NodeId),
    Kept(Handle),
}

/// [`Walker`] for [`are_plain`] types: only the matches become Python objects.
#[pyclass(module = "ferrosql.expressions")]
struct Finder {
    /// Keeps the objects of the tree alive; every pending node is in its arena.
    root: Py<Node>,
    pending: VecDeque<Pending>,
    /// The last match, whose children are read when the next one is asked for.
    last: Option<Handle>,
    bfs: bool,
    types: Py<PyTuple>,
}

impl Finder {
    fn new(root: &Bound<'_, Node>, bfs: bool, types: Py<PyTuple>) -> PyResult<Self> {
        Ok(Self {
            root: root.clone().unbind(),
            pending: VecDeque::from([Pending::Kept(handle(root)?)]),
            last: None,
            bfs,
            types,
        })
    }

    // py: expressions/core.py::Expression.find_all
    // py: expressions/core.py::Expression.bfs
    // py: expressions/core.py::Expression.dfs
    fn search<'py>(
        &mut self,
        py: Python<'py>,
        resumable: bool,
    ) -> PyResult<Option<Bound<'py, Node>>> {
        let types = self.types.bind(py);
        let found = handle(self.root.bind(py))?.with(&[], |tree, _, _| {
            let mut last = self.last.take().map(|last| tree.id_of(&last));
            let found = loop {
                if let Some(last) = last.take() {
                    let children = tree.ast.iter_expressions(last).map(Pending::Id);
                    match self.bfs {
                        true => self.pending.extend(children),
                        false => self.pending.extend(children.rev()),
                    }
                }
                let next = match self.bfs {
                    true => self.pending.pop_front(),
                    false => self.pending.pop_back(),
                };
                let id = match next {
                    Some(Pending::Id(id)) => id,
                    Some(Pending::Kept(kept)) => tree.id_of(&kept),
                    None => break None,
                };
                if is_any(types, tree.ast, id)? {
                    break Some(tree.handle(id));
                }
                last = Some(id);
            };
            // Ids are only good while the tree is locked; the new ones are all at the back
            if resumable {
                for entry in self.pending.iter_mut().rev() {
                    let Pending::Id(id) = *entry else { break };
                    *entry = Pending::Kept(tree.handle(id));
                }
            }
            Ok::<_, PyErr>(found)
        })?;
        self.last.clone_from(&found);
        found.map(|found| wrap(py, &found)).transpose()
    }
}

#[pymethods]
impl Finder {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__<'py>(&mut self, py: Python<'py>) -> PyResult<Option<Bound<'py, Node>>> {
        self.search(py, true)
    }
}

fn decimal(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    py.import("decimal")?.getattr("Decimal")
}

fn not_convertible(node: &Bound<'_, Node>) -> PyResult<PyErr> {
    let text = node.str()?;
    let message = format!("{text} cannot be converted to a Python object.");
    Ok(PyValueError::new_err(message))
}

// py: expressions/core.py::Literal.number
#[pyfunction]
fn _literal_number<'py>(
    cls: &Bound<'py, PyType>,
    number: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, Node>> {
    let (_, subclass) = class_of(cls)?;
    let text = number.str()?.to_string();
    let mut ast = Ast::new();
    let root = ast.literal_number(&text);
    // A negative number is a `Neg` around the literal
    let literal = ast.child(root, "this").unwrap_or(root);
    ast[literal].subclass = subclass;
    wrap(cls.py(), &Handle::new(ast, root))
}

fn expr_error(error: ExprError) -> PyErr {
    match error {
        ExprError::NeedsParser => PyNotImplementedError::new_err(error.to_string()),
        ExprError::NoAttribute(key) => PyKeyError::new_err(key),
        ExprError::Invalid(message) => PyValueError::new_err(message),
        other => PyValueError::new_err(other.to_string()),
    }
}

// py: expressions/datatypes.py::DataType.build
#[pyfunction]
#[pyo3(signature = (cls, dtype, dialect=None, udt=false, copy=true, **kwargs))]
fn _build_data_type<'py>(
    cls: &Bound<'py, PyType>,
    dtype: &Bound<'py, PyAny>,
    dialect: Option<&Bound<'py, PyAny>>,
    udt: bool,
    copy: bool,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, Node>> {
    let py = cls.py();
    let invalid = || {
        let found = dtype.get_type().repr()?;
        let message = format!("Invalid data type: {found}. Expected str or DType");
        Ok::<_, PyErr>(PyValueError::new_err(message))
    };
    let (_, subclass) = class_of(cls)?;
    let parsed = builders::parse_type(dtype, dialect, udt)?;
    let mut handles = Vec::new();
    let value = input(
        parsed.as_ref().map_or(dtype, Bound::as_any),
        Space::Args,
        &mut handles,
    )?;
    let given = parsed.is_none() && matches!(value, Input::Node(_));
    let mut found = Vec::new();
    for (key, value) in kwargs.into_iter().flatten() {
        let key = arg_key(key.extract()?);
        found.push((key, input(&value, Space::Args, &mut handles)?));
    }
    // The arena the new node is made in; the placeholder is freed with its handle
    let mut scratch = Ast::new();
    let placeholder = scratch.push(Kind::Null);
    let built = Handle::new(scratch, placeholder).with(&handles, |tree, _, ids| {
        let value = value.resolve(ids);
        let is_data_type = value
            .as_node()
            .is_some_and(|id| tree.ast.is(id, Kind::DataType));
        let id = tree.ast.build_data_type(&value, udt, copy)?;
        // A data type that is returned or copied keeps its class and args
        if !(given && is_data_type) {
            tree.ast[id].subclass = subclass;
            for (key, value) in found {
                let value = value.resolve(ids);
                tree.ast.mark_tupled(&value);
                tree.ast.set(id, key, value);
            }
        }
        Ok(tree.handle(id))
    });
    let built = match built {
        Err(ExprError::Invalid(_)) => return Err(invalid()?),
        built => built.map_err(expr_error)?,
    };
    let node = wrap(py, &built)?;
    for input in &handles {
        link(&wrap(py, input)?)?;
    }
    if given && !node.is_instance(cls)? {
        return Err(invalid()?);
    }
    Ok(node)
}

/// The signature of a class, from a user subclass's own attributes.
fn signature_of(cls: &Bound<'_, PyType>) -> PyResult<Signature<'static>> {
    let (kind, subclass) = class_of(cls)?;
    Ok(match subclass {
        Some(class) => Signature {
            arg_types: &class.arg_types,
            var_len_arg_key: class.var_len_arg_key,
        },
        None => kind.signature(),
    })
}

// py: expressions/core.py::Func.from_arg_list
#[pyfunction]
fn _from_arg_list<'py>(
    cls: &Bound<'py, PyType>,
    args: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = cls.py();
    let args: Vec<_> = args.try_iter()?.collect::<PyResult<_>>()?;
    let kwargs = PyDict::new(py);
    for (key, slot) in signature_of(cls)?.split_arg_list(args) {
        match slot {
            Slot::One(value) => kwargs.set_item(key, value)?,
            Slot::Rest(values) => kwargs.set_item(key, PyList::new(py, values)?)?,
        }
    }
    cls.call((), Some(&kwargs))
}

#[pyfunction]
fn _camel_to_snake_case(name: &str) -> String {
    helper::camel_to_snake_case(name)
}

/// Adds `ferrosql.expressions` to the module.
pub fn install(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let module = PyModule::new(py, "ferrosql.expressions")?;
    module.add_class::<Node>()?;
    module.add_function(wrap_pyfunction!(_validate, &module)?)?;
    module.add_function(wrap_pyfunction!(apply_index_offset, &module)?)?;
    module.add_function(wrap_pyfunction!(_camel_to_snake_case, &module)?)?;
    module.add_function(wrap_pyfunction!(_from_arg_list, &module)?)?;
    module.add_function(wrap_pyfunction!(_literal_number, &module)?)?;
    module.add_function(wrap_pyfunction!(_build_data_type, &module)?)?;
    builders::register(&module)?;
    overrides::register(&module)?;
    module.add_class::<overrides::PyGenerator>()?;
    modules::register(&module)?;
    optimizer::register(&module)?;
    executor::register(&module)?;
    lineage::register(&module)?;
    transforms::register(&module)?;

    let marker = py.import("builtins")?.getattr("object")?.call0()?;
    module.add("_LIST", &marker)?;
    // A second initialisation keeps the first marker
    let _ = LIST.set(py, marker.unbind());
    let dtypes: Vec<_> = DTYPES
        .iter()
        .map(|(_, name, value)| (*name, *value))
        .collect();
    module.add("_DTYPES", dtypes)?;
    let modules = py.import("sys")?.getattr("modules")?;
    let unittest = modules.contains("unittest")? || modules.contains("pytest")?;
    module.add("UNITTEST", unittest)?;

    // One namespace: the generated classes come after what they build on
    code::run(py, code::python_file!("expressions"), &module.dict())?;
    let classes = code::python_file!("expressions_classes");
    code::run(py, classes, &module.dict())?;

    let members = module.getattr("DType")?.try_iter()?;
    let members = members
        .map(|member| member.map(Bound::unbind))
        .collect::<PyResult<_>>()?;
    let _ = DTYPE_MEMBERS.set(py, members);
    modules.set_item("ferrosql.expressions", &module)?;
    parent.add_function(wrap_pyfunction!(template::sql, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::bind, parent)?)?;
    parent.add_class::<template::PyFragment>()?;
    parent.add_function(wrap_pyfunction!(template::where_all, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::where_any, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::and_all, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::or_all, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::set_all, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::order_by, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::comma_all, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::opt, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::asc, parent)?)?;
    parent.add_function(wrap_pyfunction!(template::desc, parent)?)?;
    parent.add("expressions", module)?;

    modules::install(parent)
}
