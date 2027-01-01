//! `serde`, `jsonpath`, `diff` and `helper` of `ferrosql-core`: Python values in and out.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ferrosql_core::ast::{Ast, Handle, Meta, NodeId, Value};
use ferrosql_core::diff::{DiffError, DiffOptions, Edit, diff};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::helper;
use ferrosql_core::jsonpath::{self, JsonPathError};
use ferrosql_core::serde::{self, Content, DATA_TYPE, Payload, SerdeError};
use pyo3::exceptions::{PyIndexError, PyKeyError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyInt, PyIterator, PyList, PySet, PyString};

use super::{Input, Nesting, Node, Output, Space, class_of, handle, host, input, object, wrap};
use crate::api::{resolve, to_py_attached};
use crate::code::{self, python_file};
use crate::errors::{TokenError, to_py};

type Object<'py> = Bound<'py, PyAny>;

fn serde_error(error: SerdeError) -> PyErr {
    PyValueError::new_err(error.to_string())
}

/// The handles of the nodes stored in `meta`, such as `query_type`.
type Stored = BTreeMap<NodeId, Handle>;

/// A value of `meta` or `v`. A node stored as a value is the expression itself.
fn plain<'py>(py: Python<'py>, value: &Value, stored: &Stored) -> PyResult<Object<'py>> {
    ferrosql_core::helper::maybe_grow(|| {
        Ok(match value {
            Value::Node(id) if stored.contains_key(id) => wrap(py, &stored[id])?.into_any(),
            Value::List(values) => {
                let values: PyResult<Vec<_>> =
                    values.iter().map(|v| plain(py, v, stored)).collect();
                PyList::new(py, values?)?.into_any()
            }
            value => object(py, Output::Value(value.clone()))?,
        })
    })
}

fn payload_dicts<'py>(
    py: Python<'py>,
    payloads: &[Payload],
    stored: &Stored,
) -> PyResult<Bound<'py, PyList>> {
    ferrosql_core::helper::maybe_grow(|| {
        let list = PyList::empty(py);
        for payload in payloads {
            let dict = PyDict::new(py);
            if let Some(index) = payload.index {
                dict.set_item("i", index)?;
            }
            if let Some(arg_key) = &payload.arg_key {
                dict.set_item("k", arg_key)?;
            }
            if payload.is_array {
                dict.set_item("a", true)?;
            }
            match &payload.content {
                Content::Expr {
                    kind,
                    subclass,
                    dtype,
                    comments,
                    meta,
                } => {
                    dict.set_item("c", serde::class_name(*kind, *subclass))?;
                    if !dtype.is_empty() {
                        dict.set_item("t", payload_dicts(py, dtype, stored)?)?;
                    }
                    if !comments.is_empty() {
                        dict.set_item("o", comments)?;
                    }
                    if let Some(meta) = meta {
                        let entries = PyDict::new(py);
                        for (key, value) in meta.iter() {
                            entries.set_item(key, plain(py, value, stored)?)?;
                        }
                        dict.set_item("m", entries)?;
                    }
                }
                Content::Value(Value::DType(dtype)) => {
                    dict.set_item("c", DATA_TYPE)?;
                    dict.set_item("v", dtype.value())?;
                }
                Content::Value(value) => dict.set_item("v", plain(py, value, stored)?)?,
            }
            list.append(dict)?;
        }
        Ok(list)
    })
}

#[pyfunction]
fn _dump<'py>(expression: &Bound<'py, Node>) -> PyResult<Bound<'py, PyList>> {
    let (payloads, stored) = handle(expression)?.with(&[], |tree, id, _| {
        let payloads = serde::dump(tree.ast, id);
        let mut stored = Stored::new();
        for payload in &payloads {
            let Content::Expr {
                meta: Some(meta), ..
            } = &payload.content
            else {
                continue;
            };
            for (_, value) in meta.iter() {
                if let Value::Node(node) = value {
                    stored.insert(*node, tree.handle(*node));
                }
            }
        }
        (payloads, stored)
    });
    payload_dicts(expression.py(), &payloads, &stored)
}

fn scalar(value: &Object<'_>) -> PyResult<Value> {
    // An expression in `meta` belongs to its own tree: the caller's object is kept
    if value.cast::<Node>().is_ok() {
        return Ok(Value::Host(Arc::new(host(value)?)));
    }
    // Lists in `meta` stay the caller's objects, so `Space::Meta` keeps them as they are
    match input(value, Space::Meta, &mut Vec::new())? {
        Input::Value(value) => Ok(value),
        _ => Err(PyTypeError::new_err("expected a plain value")),
    }
}

/// Registers the user class a `c` names, so that `class_kind` knows it.
fn import_class(py: Python<'_>, name: &str) -> PyResult<()> {
    let Some((module, class)) = name.rsplit_once('.') else {
        return Ok(());
    };
    if serde::class_kind(name).is_err() {
        class_of(&py.import(module)?.getattr(class)?.cast_into()?)?;
    }
    Ok(())
}

fn read_payload(dict: &Bound<'_, PyDict>) -> PyResult<Payload> {
    ferrosql_core::helper::maybe_grow(|| {
        let _nesting = Nesting::enter()?;
        let py = dict.py();
        let index = dict.get_item("i")?.map(|i| i.extract()).transpose()?;
        let arg_key = dict.get_item("k")?.map(|k| k.extract()).transpose()?;
        let is_array = match dict.get_item("a")? {
            Some(value) => value.is_truthy()?,
            None => false,
        };
        let class: Option<String> = dict.get_item("c")?.map(|c| c.extract()).transpose()?;
        let content = match class {
            None => {
                let value = dict.get_item("v")?;
                let value = value.ok_or_else(|| PyKeyError::new_err("v"))?;
                Content::Value(scalar(&value)?)
            }
            Some(class) if class == DATA_TYPE => {
                let value = dict.get_item("v")?;
                let value: String = value.ok_or_else(|| PyKeyError::new_err("v"))?.extract()?;
                Content::Value(serde::dtype_value(&value).map_err(serde_error)?)
            }
            Some(class) => {
                import_class(py, &class)?;
                let (kind, subclass) = serde::class_kind(&class).map_err(serde_error)?;
                let comments = match dict.get_item("o")?.filter(|o| !o.is_none()) {
                    Some(comments) => comments.extract()?,
                    None => Vec::new(),
                };
                let meta = match dict.get_item("m")?.filter(|m| !m.is_none()) {
                    None => None,
                    Some(entries) => {
                        let mut meta = Meta::default();
                        for (key, value) in entries.cast::<PyDict>()? {
                            meta.insert(key.extract::<String>()?.into(), scalar(&value)?);
                        }
                        Some(meta)
                    }
                };
                Content::Expr {
                    kind,
                    subclass,
                    dtype: match dict.get_item("t")?.filter(|t| !t.is_none()) {
                        Some(payloads) => read_payloads(&payloads)?,
                        None => Vec::new(),
                    },
                    comments,
                    meta,
                }
            }
        };
        Ok(Payload {
            index,
            arg_key,
            is_array,
            content,
        })
    })
}

fn read_payloads(payloads: &Object<'_>) -> PyResult<Vec<Payload>> {
    ferrosql_core::helper::maybe_grow(|| {
        let payloads = payloads.try_iter()?;
        payloads
            .map(|payload| read_payload(payload?.cast::<PyDict>()?))
            .collect()
    })
}

#[pyfunction]
#[pyo3(signature = (payloads))]
fn _load<'py>(py: Python<'py>, payloads: Option<&Object<'py>>) -> PyResult<Object<'py>> {
    let Some(payloads) = payloads.filter(|payloads| !payloads.is_none()) else {
        return Ok(py.None().into_bound(py));
    };
    let mut ast = Ast::new();
    let root = serde::load(&mut ast, read_payloads(payloads)?).map_err(serde_error)?;
    match root {
        Value::Node(id) => Ok(wrap(py, &Handle::new(ast, id))?.into_any()),
        value => plain(py, &value, &Stored::new()),
    }
}

#[pyfunction]
#[pyo3(signature = (path, dialect=None))]
fn _jsonpath<'py>(
    py: Python<'py>,
    path: &str,
    dialect: Option<&Object<'py>>,
) -> PyResult<Bound<'py, Node>> {
    let dialect = resolve(dialect)?;
    let (ast, root) = jsonpath::parse(path, dialect.data.name).map_err(|error| {
        let message = error.to_string();
        match error {
            JsonPathError::Parse(_) => to_py_attached(&SqlglotError::parse(message)),
            JsonPathError::Token(_) => TokenError::new_err(message),
            JsonPathError::UnknownDialect(_) => PyValueError::new_err(message),
            JsonPathError::Index => PyIndexError::new_err(message),
            _ => PyValueError::new_err(message),
        }
    })?;
    wrap(py, &Handle::new(ast, root))
}

/// One edit: its class name and its one or two nodes.
type Row<'py> = (&'static str, Bound<'py, Node>, Option<Bound<'py, Node>>);

#[pyfunction]
fn _diff<'py>(
    source: &Bound<'py, Node>,
    target: &Bound<'py, Node>,
    matchings: Vec<(Bound<'py, Node>, Bound<'py, Node>)>,
    delta_only: bool,
    f: Option<f64>,
    t: Option<f64>,
    dialect: Option<&Object<'py>>,
) -> PyResult<Vec<Row<'py>>> {
    let py = source.py();
    let dialect = resolve(dialect)?;
    let mut options = DiffOptions::default();
    options.f = f.unwrap_or(options.f);
    options.t = t.unwrap_or(options.t);
    options.dialect = dialect.data.name;
    let mut others = vec![handle(target)?];
    for (source, target) in &matchings {
        others.push(handle(source)?);
        others.push(handle(target)?);
    }
    let edits = handle(source)?.with(&others, |tree, source, ids| {
        let (pairs, _) = ids[1..].as_chunks::<2>();
        let pairs: Vec<(NodeId, NodeId)> = pairs.iter().map(|&[a, b]| (a, b)).collect();
        let edits = diff(tree.ast, source, ids[0], &pairs, delta_only, options)?;
        let mut row =
            |name, a, b: Option<NodeId>| (name, tree.handle(a), b.map(|b| tree.handle(b)));
        Ok(edits
            .into_iter()
            .map(|edit| match edit {
                Edit::Insert(node) => row("Insert", node, None),
                Edit::Remove(node) => row("Remove", node, None),
                Edit::Move { source, target } => row("Move", source, Some(target)),
                Edit::Update { source, target } => row("Update", source, Some(target)),
                Edit::Keep { source, target } => row("Keep", source, Some(target)),
            })
            .collect::<Vec<_>>())
    });
    let edits = edits.map_err(|error| match error {
        DiffError::Sql(error) => to_py(py, &error),
        DiffError::UnknownNode => PyKeyError::new_err(error.to_string()),
        other => PyValueError::new_err(other.to_string()),
    })?;
    edits
        .into_iter()
        .map(|(name, a, b)| Ok((name, wrap(py, &a)?, b.map(|b| wrap(py, &b)).transpose()?)))
        .collect()
}

#[pyfunction]
fn tsort<'py>(dag: &Bound<'py, PyDict>) -> PyResult<Vec<String>> {
    let mut graph = BTreeMap::new();
    for (node, deps) in dag {
        let deps = deps.cast::<PySet>()?.iter().map(|dep| dep.extract());
        graph.insert(
            node.extract()?,
            deps.collect::<PyResult<BTreeSet<String>>>()?,
        );
    }
    let sorted = helper::tsort(&mut graph).map_err(|e| PyValueError::new_err(e.to_string()))?;
    // The caller's dict is drained, as the Python API expects
    dag.clear();
    Ok(sorted)
}

#[pyclass]
struct NameSequence(Box<dyn FnMut() -> String + Send + Sync>);

#[pymethods]
impl NameSequence {
    fn __call__(&mut self) -> String {
        (self.0)()
    }
}

#[pyfunction]
fn name_sequence(prefix: &str) -> NameSequence {
    NameSequence(Box::new(helper::name_sequence(prefix)))
}

/// Merges a sequence of ranges, represented as tuples (low, high) whose values
/// belong to some totally-ordered set.
///
/// Example:
///     >>> merge_ranges([(1, 3), (2, 6)])
///     [(1, 6)]
#[pyfunction]
fn merge_ranges<'py>(ranges: &Object<'py>) -> PyResult<Vec<(Object<'py>, Object<'py>)>> {
    let sorted = PyList::empty(ranges.py());
    for range in ranges.try_iter()? {
        sorted.append(range?)?;
    }
    sorted.sort()?;
    let pairs: PyResult<Vec<_>> = sorted.iter().map(|range| range.extract()).collect();
    helper::merge_sorted_ranges(
        pairs?,
        |a: &Object<'py>, b| a.le(b),
        |a: &Object<'py>, b| a.gt(b),
    )
}

#[pyfunction]
#[pyo3(signature = (value, max_digits=4300))]
fn to_int<'py>(value: &Object<'py>, max_digits: usize) -> PyResult<Option<Object<'py>>> {
    let py = value.py();
    let decimal = py.import("decimal")?.getattr("Decimal")?;
    // `Decimal(value)`: a float is read exactly, not as its repr
    let text = match value.cast::<PyString>() {
        Ok(text) => text.to_cow()?.into_owned(),
        Err(_) => decimal.call1((value,))?.str()?.to_cow()?.into_owned(),
    };
    // Via `Decimal`, which has no digit limit, unlike `int(str)`
    let int = |digits: String| py.get_type::<PyInt>().call1((decimal.call1((digits,))?,));
    helper::to_int_digits(&text, max_digits)
        .map(int)
        .transpose()
}

#[pyfunction]
fn find_new_name(taken: &Object<'_>, base: &str) -> PyResult<String> {
    // Non-string names are skipped: they never clash with `base`
    let names = taken
        .try_iter()?
        .map(|name| name.map(|name| name.extract().ok()));
    let names = names.filter_map(Result::transpose);
    let names = names.collect::<PyResult<Vec<String>>>()?;
    Ok(helper::find_new_name(&names, base))
}

#[pyfunction]
fn is_int(text: &str) -> bool {
    helper::is_int(text)
}

#[pyfunction]
fn is_float(text: &str) -> bool {
    helper::is_float(text)
}

#[pyfunction]
fn is_iso_date(text: &str) -> bool {
    helper::is_iso_date(text)
}

#[pyfunction]
fn is_iso_datetime(text: &str) -> bool {
    helper::is_iso_datetime(text)
}

/// The Python wrappers over the functions of `ferrosql.expressions`, one file per owner.
// py: helper.py::dict_depth
/// Get the nesting depth of a dictionary.
///
/// Example:
///     >>> dict_depth(None)
///     0
///     >>> dict_depth({})
///     1
///     >>> dict_depth({"a": "b"})
///     1
///     >>> dict_depth({"a": {}})
///     2
///     >>> dict_depth({"a": {"b": {}}})
///     3
#[pyfunction]
fn dict_depth(d: &Object<'_>) -> PyResult<usize> {
    ferrosql_core::helper::maybe_grow(|| {
        let _nesting = Nesting::enter()?;
        let Ok(values) = d.getattr("values") else {
            return Ok(0);
        };
        match values.call0()?.try_iter()?.next() {
            Some(first) => Ok(1 + dict_depth(&first?)?),
            None => Ok(1),
        }
    })
}

// py: helper.py::is_iterable
/// Checks if the value is an iterable, excluding the types `str` and `bytes`.
///
/// Examples:
///     >>> is_iterable([1,2])
///     True
///     >>> is_iterable("test")
///     False
///
/// Args:
///     value: The value to check if it is an iterable.
///
/// Returns:
///     A `bool` value indicating if it is an iterable.
#[pyfunction]
fn is_iterable(value: &Object<'_>) -> PyResult<bool> {
    let text = value.is_instance_of::<PyString>() || value.is_instance_of::<PyBytes>();
    Ok(value.hasattr("__iter__")? && !text && value.cast::<Node>().is_err())
}

/// Python's is a generator; this one reads `values` whole and returns an iterator over them.
// py: helper.py::flatten
/// Flattens an iterable that can contain both iterable and non-iterable elements. Objects of
/// type `str` and `bytes` are not regarded as iterables.
///
/// Examples:
///     >>> list(flatten([[1, 2], 3, {4}, (5, "bla")]))
///     [1, 2, 3, 4, 5, 'bla']
///     >>> list(flatten([1, 2, 3]))
///     [1, 2, 3]
///
/// Args:
///     values: The value to be flattened.
///
/// Yields:
///     Non-iterable elements in `values`.
#[pyfunction]
fn flatten<'py>(values: &Object<'py>) -> PyResult<Bound<'py, PyIterator>> {
    fn push<'py>(values: &Object<'py>, out: &Bound<'py, PyList>) -> PyResult<()> {
        ferrosql_core::helper::maybe_grow(|| {
            let _nesting = Nesting::enter()?;
            for value in values.try_iter()? {
                let value = value?;
                match is_iterable(&value)? {
                    true => push(&value, out)?,
                    false => out.append(value)?,
                }
            }
            Ok(())
        })
    }
    let out = PyList::empty(values.py());
    push(values, &out)?;
    out.try_iter()
}

// py: helper.py::split_num_words
/// Perform a split on a value and return N words as a result with `None` used for words that don't exist.
///
/// Args:
///     value: The value to be split.
///     sep: The value to use to split on.
///     min_num_words: The minimum number of words that are going to be in the result.
///     fill_from_start: Indicates that if `None` values should be inserted at the start or end of the list.
///
/// Examples:
///     >>> split_num_words("db.table", ".", 3)
///     [None, 'db', 'table']
///     >>> split_num_words("db.table", ".", 3, fill_from_start=False)
///     ['db', 'table', None]
///     >>> split_num_words("db.table", ".", 1)
///     ['db', 'table']
///
/// Returns:
///     The list of words returned by `split`, possibly augmented by a number of `None` values.
#[pyfunction]
#[pyo3(signature = (value, sep, min_num_words, fill_from_start=true))]
fn split_num_words<'py>(
    py: Python<'py>,
    value: &str,
    sep: &str,
    min_num_words: isize,
    fill_from_start: bool,
) -> PyResult<Bound<'py, PyList>> {
    let words = helper::split_num_words(value, sep, min_num_words, fill_from_start)
        .map_err(|error| PyValueError::new_err(error.to_string()))?;
    PyList::new(py, words)
}

// py: helper.py::seq_get
#[pyfunction]
fn seq_get<'py>(seq: &Object<'py>, index: isize) -> PyResult<Option<Object<'py>>> {
    let items: Vec<_> = seq.try_iter()?.collect::<PyResult<_>>()?;
    Ok(helper::seq_get(&items, index).cloned())
}

// py: helper.py::csv
#[pyfunction]
#[pyo3(signature = (*args, sep=", "))]
fn csv(args: Vec<String>, sep: &str) -> String {
    helper::csv(&args, sep)
}

// py: helper.py::camel_to_snake_case
#[pyfunction]
fn camel_to_snake_case(name: &str) -> String {
    helper::camel_to_snake_case(name)
}

// py: schema.py::nested_set
/// In-place set a value for a nested dictionary
///
/// Example:
///     >>> nested_set({}, ["top_key", "second_key"], "value")
///     {'top_key': {'second_key': 'value'}}
///
///     >>> nested_set({"top_key": {"third_key": "third_value"}}, ["top_key", "second_key"], "value")
///     {'top_key': {'third_key': 'third_value', 'second_key': 'value'}}
///
/// Args:
///     d: dictionary to update.
///     keys: the keys that makeup the path to `value`.
///     value: the value to set in the dictionary for the given key path.
///
/// Returns:
///     The (possibly) updated dictionary.
#[pyfunction]
fn nested_set<'py>(
    d: Bound<'py, PyDict>,
    keys: &Object<'py>,
    value: &Object<'py>,
) -> PyResult<Bound<'py, PyDict>> {
    let keys = keys.try_iter()?.collect::<PyResult<Vec<_>>>()?;
    let Some((last, path)) = keys.split_last() else {
        return Ok(d);
    };
    let mut subd = d.clone().into_any();
    for key in path {
        if !subd.contains(key)? {
            subd.set_item(key, PyDict::new(d.py()))?;
        }
        subd = subd.get_item(key)?;
    }
    subd.set_item(last, value)?;
    Ok(d)
}

// py: trie.py::new_trie
// A dict the caller keeps and mutates, so not `ferrosql_core::trie`.
/// Creates a new trie out of a collection of keywords.
///
/// The trie is represented as a sequence of nested dictionaries keyed by either single
/// character strings, or by 0, which is used to designate that a keyword is in the trie.
///
/// Example:
///     >>> new_trie(["bla", "foo", "blab"])
///     {'b': {'l': {'a': {0: True, 'b': {0: True}}}}, 'f': {'o': {'o': {0: True}}}}
///
/// Args:
///     keywords: the keywords to create the trie from.
///     trie: a trie to mutate instead of creating a new one
///
/// Returns:
///     The trie corresponding to `keywords`.
#[pyfunction]
#[pyo3(signature = (keywords, trie=None))]
fn new_trie<'py>(
    keywords: &Object<'py>,
    trie: Option<Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyDict>> {
    let py = keywords.py();
    let trie = trie.unwrap_or_else(|| PyDict::new(py));
    for key in keywords.try_iter()? {
        let key = key?;
        // Each character nests one level, so the key length is bounded here.
        Nesting::check(key.len()?)?;
        let mut current = trie.clone();
        for token in key.try_iter()? {
            let token = token?;
            current = match current.get_item(&token)? {
                Some(next) => next.cast_into::<PyDict>()?,
                None => {
                    let next = PyDict::new(py);
                    current.set_item(token, &next)?;
                    next
                }
            };
        }
        current.set_item(0, true)?;
    }
    Ok(trie)
}

/// `(TrieResult value, sub trie)`.
// py: trie.py::in_trie
#[pyfunction]
fn _in_trie<'py>(trie: Object<'py>, key: &Object<'py>) -> PyResult<(u8, Object<'py>)> {
    const FAILED: u8 = 1;
    const PREFIX: u8 = 2;
    const EXISTS: u8 = 3;
    if !key.is_truthy()? {
        return Ok((FAILED, trie));
    }
    let mut current = trie;
    for token in key.try_iter()? {
        let token = token?;
        if !current.contains(&token)? {
            return Ok((FAILED, current));
        }
        current = current.get_item(&token)?;
    }
    let found = match current.contains(0)? {
        true => EXISTS,
        false => PREFIX,
    };
    Ok((found, current))
}

/// The first wrapper defines `_module`, which the later ones add their modules with.
const WRAPPERS: [(&str, &str); 5] = [
    python_file!("modules"),
    python_file!("optimizer"),
    python_file!("executor"),
    python_file!("lineage"),
    python_file!("transforms"),
];

pub(super) fn install(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let modules = py.import("sys")?.getattr("modules")?;
    let mut define: Option<Bound<'_, PyAny>> = None;
    for (name, text) in WRAPPERS {
        let full = format!("ferrosql._wrappers_{name}");
        let wrappers = PyModule::new(py, &full)?;
        wrappers.add("_parent", parent)?;
        if let Some(define) = &define {
            wrappers.add("_module", define)?;
        }
        modules.set_item(&full, &wrappers)?;
        code::run(py, (name, text), &wrappers.dict())?;
        if define.is_none() {
            define = Some(wrappers.getattr("_module")?);
        }
    }
    Ok(())
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($name:ident),*) => {
            $(module.add_function(wrap_pyfunction!($name, module)?)?;)*
        };
    }
    add!(_dump, _load, _jsonpath, _diff);
    add!(tsort, name_sequence, merge_ranges, to_int, find_new_name);
    add!(is_int, is_float, is_iso_date, is_iso_datetime);
    add!(dict_depth, is_iterable, flatten, split_num_words);
    add!(seq_get, csv, camel_to_snake_case);
    add!(nested_set, new_trie, _in_trie);
    Ok(())
}
