//! `Tokenizer`, `Token` and `TokenType` of `ferrosql-core`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ferrosql_core::athena::athena_tokenize;
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::spans::SpanTokens;
use ferrosql_core::tokenizer_core::TokenizerCore;
use ferrosql_core::tokens::{self, TokenizerConfig};

use pyo3::IntoPyObjectExt;
use pyo3::exceptions::{PyIndexError, PyNotImplementedError, PyTypeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList, PySet, PySlice, PyString};

use crate::api::{dialects, either, has_custom_dialects, resolve, to_py_attached};
use crate::errors::to_py;

const DETACH_THRESHOLD: usize = 4096;

#[pyclass(frozen, eq, hash)]
#[derive(PartialEq, Hash)]
pub(crate) struct TokenType(tokens::TokenType);

#[pymethods]
impl TokenType {
    #[getter]
    fn name(&self) -> String {
        format!("{:?}", self.0)
    }
}

/// Cached singleton `Py<TokenType>` per variant indexed by discriminant (`repr(u16)`).
fn token_type_obj(py: Python<'_>, kind: tokens::TokenType) -> PyResult<Py<TokenType>> {
    static CACHE: PyOnceLock<Vec<Py<TokenType>>> = PyOnceLock::new();
    let cache = CACHE.get_or_try_init(py, || {
        let mut vec = Vec::with_capacity(tokens::TokenType::VARIANTS.len());
        for &variant in tokens::TokenType::VARIANTS {
            vec.push(Py::new(py, TokenType(variant))?);
        }
        Ok::<_, PyErr>(vec)
    })?;
    match cache.get(kind as usize) {
        Some(obj) => Ok(obj.clone_ref(py)),
        None => Py::new(py, TokenType(kind)),
    }
}

/// The `TokenType` namespace: one attribute per variant.
pub fn token_types(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let members = PyDict::new(py);
    for &kind in tokens::TokenType::VARIANTS {
        members.set_item(format!("{kind:?}"), token_type_obj(py, kind)?)?;
    }
    py.import("types")?
        .getattr("SimpleNamespace")?
        .call((), Some(&members))
}

#[pyclass(frozen)]
pub struct Token(pub tokens::Token);

#[pymethods]
impl Token {
    #[getter]
    fn token_type(&self, py: Python<'_>) -> PyResult<Py<TokenType>> {
        token_type_obj(py, self.0.token_type)
    }

    #[getter]
    fn text(&self) -> &str {
        &self.0.text
    }

    #[getter]
    fn line(&self) -> usize {
        self.0.line
    }

    #[getter]
    fn col(&self) -> usize {
        self.0.col
    }

    #[getter]
    fn start(&self) -> usize {
        self.0.start
    }

    #[getter]
    fn end(&self) -> usize {
        self.0.end
    }

    #[getter]
    fn comments(&self) -> Vec<String> {
        self.0.comments.clone()
    }

    fn __bool__(&self) -> bool {
        self.0.token_type != tokens::TokenType::SENTINEL
    }

    // py: sqlglot/tokenizer_core.py::Token.__repr__
    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let t = &self.0;
        let comments = PyList::new(py, &t.comments)?.repr()?;
        Ok(format!(
            "<Token token_type: TokenType.{:?}, text: {}, line: {}, col: {}, start: {}, end: {}, comments: {comments}>",
            t.token_type, t.text, t.line, t.col, t.start, t.end
        ))
    }
}

enum TokenEntry {
    Raw(tokens::Token),
    Py(Py<Token>),
    Any(Py<PyAny>),
}

impl TokenEntry {
    fn materialize(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self {
            Self::Py(obj) => Ok(obj.clone_ref(py).into_any()),
            Self::Any(obj) => Ok(obj.clone_ref(py)),
            Self::Raw(_) => {
                let placeholder = Self::Any(py.None());
                let Self::Raw(raw) = std::mem::replace(self, placeholder) else {
                    return Ok(py.None());
                };
                let obj = Py::new(py, Token(raw))?;
                let out = obj.clone_ref(py).into_any();
                *self = Self::Py(obj);
                Ok(out)
            }
        }
    }

    fn clone_entry(&self, py: Python<'_>) -> Self {
        match self {
            Self::Raw(raw) => Self::Raw(raw.clone()),
            Self::Py(obj) => Self::Py(obj.clone_ref(py)),
            Self::Any(obj) => Self::Any(obj.clone_ref(py)),
        }
    }

    fn to_raw(&self, py: Python<'_>) -> PyResult<tokens::Token> {
        match self {
            Self::Raw(tok) => Ok(tok.clone()),
            Self::Py(obj) => Ok(obj.borrow(py).0.clone()),
            Self::Any(obj) => Ok(obj.bind(py).cast::<Token>()?.get().0.clone()),
        }
    }

    fn from_py(obj: &Bound<'_, PyAny>) -> Self {
        if let Ok(tok) = obj.cast::<Token>() {
            Self::Py(tok.clone().unbind())
        } else {
            Self::Any(obj.clone().unbind())
        }
    }
}

struct TokenStore {
    raw: Vec<tokens::Token>,
    spans: Option<(Py<PyString>, SpanTokens)>,
    mixed: Option<Vec<TokenEntry>>,
}

impl TokenStore {
    fn from_raw(raw: Vec<tokens::Token>) -> Self {
        Self {
            raw,
            spans: None,
            mixed: None,
        }
    }

    fn from_spans(py_sql: Py<PyString>, spans: SpanTokens) -> Self {
        Self {
            raw: Vec::new(),
            spans: Some((py_sql, spans)),
            mixed: None,
        }
    }

    fn from_mixed(items: Vec<TokenEntry>) -> Self {
        Self {
            raw: Vec::new(),
            spans: None,
            mixed: Some(items),
        }
    }

    fn len(&self) -> usize {
        if let Some(items) = &self.mixed {
            items.len()
        } else if let Some((_, spans)) = &self.spans {
            spans.len()
        } else {
            self.raw.len()
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn as_mixed(&mut self, py: Python<'_>) -> PyResult<&mut Vec<TokenEntry>> {
        if self.mixed.is_none() {
            let raw = if let Some((py_sql, spans)) = self.spans.take() {
                let sql = py_sql.bind(py).to_cow()?;
                spans.into_tokens(&sql)
            } else {
                std::mem::take(&mut self.raw)
            };
            self.mixed = Some(raw.into_iter().map(TokenEntry::Raw).collect());
        }
        Ok(self.mixed.get_or_insert_with(Vec::new))
    }

    fn clear(&mut self) {
        self.raw.clear();
        self.spans = None;
        if let Some(items) = &mut self.mixed {
            items.clear();
        }
    }

    fn reverse(&mut self) {
        if let Some(items) = &mut self.mixed {
            items.reverse();
        } else if let Some((_, spans)) = &mut self.spans {
            spans.tokens.reverse();
        } else {
            self.raw.reverse();
        }
    }

    fn clone_store(&self, py: Python<'_>) -> Self {
        if let Some(items) = &self.mixed {
            Self::from_mixed(items.iter().map(|e| e.clone_entry(py)).collect())
        } else if let Some((py_sql, spans)) = &self.spans {
            Self::from_spans(py_sql.clone_ref(py), spans.clone())
        } else {
            Self::from_raw(self.raw.clone())
        }
    }
}

/// Lazy `collections.abc.MutableSequence` of [`Token`]s returned by `tokenize()`.
/// Holds `Vec<tokens::Token>` or compact [`SpanTokens`] until an element is accessed from Python.
#[pyclass(sequence, module = "ferrosql.tokens")]
pub struct TokenList {
    items: Mutex<TokenStore>,
}

impl TokenList {
    fn snapshot(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        let mut guard = self.lock();
        Self::materialize_all(py, guard.as_mixed(py)?)
    }

    fn from_raw(tokens: Vec<tokens::Token>) -> Self {
        Self {
            items: Mutex::new(TokenStore::from_raw(tokens)),
        }
    }

    fn from_spans(py_sql: Py<PyString>, spans: SpanTokens) -> Self {
        Self {
            items: Mutex::new(TokenStore::from_spans(py_sql, spans)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, TokenStore> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn with_tokens<R>(
        &self,
        py: Python<'_>,
        fun: impl FnOnce(&[tokens::Token]) -> R,
    ) -> PyResult<R> {
        let guard = self.lock();
        if let Some(items) = &guard.mixed {
            let raw = items
                .iter()
                .map(|entry| entry.to_raw(py))
                .collect::<PyResult<Vec<_>>>()?;
            Ok(fun(&raw))
        } else if let Some((py_sql, spans)) = &guard.spans {
            let sql = py_sql.bind(py).to_cow()?;
            let raw = spans.clone().into_tokens(&sql);
            Ok(fun(&raw))
        } else {
            Ok(fun(&guard.raw))
        }
    }

    pub(crate) fn replace_tokens<R>(
        &self,
        py: Python<'_>,
        fun: impl FnOnce(&mut Vec<tokens::Token>) -> R,
    ) -> PyResult<R> {
        let mut guard = self.lock();
        if let Some(items) = &mut guard.mixed {
            let mut raw = items
                .iter()
                .map(|entry| entry.to_raw(py))
                .collect::<PyResult<Vec<_>>>()?;
            let result = fun(&mut raw);
            *items = raw.into_iter().map(TokenEntry::Raw).collect();
            Ok(result)
        } else if let Some((py_sql, spans)) = guard.spans.take() {
            let sql = py_sql.bind(py).to_cow()?;
            let mut raw = spans.into_tokens(&sql);
            let result = fun(&mut raw);
            guard.raw = raw;
            Ok(result)
        } else {
            Ok(fun(&mut guard.raw))
        }
    }

    fn resolve_index(len: usize, index: isize) -> PyResult<usize> {
        let idx = if index < 0 {
            index.checked_add(len as isize)
        } else {
            Some(index)
        };
        match idx {
            Some(i) if i >= 0 && (i as usize) < len => Ok(i as usize),
            _ => Err(PyIndexError::new_err("list index out of range")),
        }
    }

    fn clamp_index(len: usize, index: isize) -> usize {
        if index < 0 {
            index.checked_add(len as isize).unwrap_or(0).max(0) as usize
        } else {
            (index as usize).min(len)
        }
    }

    fn slice_range(start: isize, stop: isize, len: usize) -> std::ops::Range<usize> {
        let start = start.max(0) as usize;
        let stop = (stop.max(start as isize) as usize).min(len);
        start..stop
    }

    fn slice_len(len: usize) -> isize {
        len.min(isize::MAX as usize) as isize
    }

    fn collect_entries(iterable: &Bound<'_, PyAny>) -> PyResult<Vec<TokenEntry>> {
        iterable
            .try_iter()?
            .map(|item| Ok(TokenEntry::from_py(&item?)))
            .collect()
    }

    fn materialize_all(py: Python<'_>, items: &mut [TokenEntry]) -> PyResult<Vec<Py<PyAny>>> {
        let mut out = Vec::with_capacity(items.len());
        for entry in items {
            out.push(entry.materialize(py)?);
        }
        Ok(out)
    }

    fn read_other(py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Option<Vec<Py<PyAny>>>> {
        if let Ok(list) = other.cast::<TokenList>() {
            return Ok(Some(list.borrow().snapshot(py)?));
        }
        if let Ok(list) = other.cast::<PyList>() {
            return Ok(Some(list.iter().map(Bound::unbind).collect()));
        }
        Ok(None)
    }
}

#[pyclass(module = "ferrosql.tokens")]
struct TokenListIter {
    list: Py<TokenList>,
    index: usize,
}

#[pymethods]
impl TokenListIter {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let bound = self.list.bind(py);
        let list = bound.borrow();
        let mut guard = list.lock();
        let items = guard.as_mixed(py)?;
        if self.index >= items.len() {
            return Ok(None);
        }
        let item = items[self.index].materialize(py)?;
        self.index += 1;
        Ok(Some(item))
    }
}

#[pymethods]
impl TokenList {
    #[new]
    #[pyo3(signature = (iterable=None))]
    fn py_new(iterable: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let Some(iterable) = iterable else {
            return Ok(Self::from_raw(Vec::new()));
        };
        Ok(Self {
            items: Mutex::new(TokenStore::from_mixed(Self::collect_entries(iterable)?)),
        })
    }

    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        if let Ok(guard) = self.items.try_lock()
            && let Some(entries) = &guard.mixed
        {
            for entry in entries {
                match entry {
                    TokenEntry::Py(obj) => visit.call(obj)?,
                    TokenEntry::Any(obj) => visit.call(obj)?,
                    TokenEntry::Raw(_) => {}
                }
            }
        }
        Ok(())
    }

    fn __clear__(&self) {
        if let Ok(mut guard) = self.items.try_lock() {
            guard.clear();
        }
    }

    fn __len__(&self) -> usize {
        self.lock().len()
    }

    fn __bool__(&self) -> bool {
        !self.lock().is_empty()
    }

    fn __getitem__<'py>(
        &self,
        py: Python<'py>,
        key: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        if let Ok(slice) = key.cast::<PySlice>() {
            let mut guard = self.lock();
            let items = guard.as_mixed(py)?;
            let indices = slice.indices(Self::slice_len(items.len()))?;
            let out = PyList::empty(py);
            let mut i = indices.start;
            for _ in 0..indices.slicelength {
                out.append(items[i as usize].materialize(py)?)?;
                i += indices.step;
            }
            return Ok(out.into_any());
        }
        let index: isize = key.extract()?;
        let mut guard = self.lock();
        let items = guard.as_mixed(py)?;
        let idx = Self::resolve_index(items.len(), index)?;
        Ok(items[idx].materialize(py)?.into_bound(py))
    }

    fn __setitem__(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        if let Ok(slice) = key.cast::<PySlice>() {
            let new_items = Self::collect_entries(value)?;
            let mut guard = self.lock();
            let items = guard.as_mixed(py)?;
            let indices = slice.indices(Self::slice_len(items.len()))?;
            if indices.step == 1 {
                let range = Self::slice_range(indices.start, indices.stop, items.len());
                items.splice(range, new_items);
                return Ok(());
            }
            if new_items.len() != indices.slicelength {
                return Err(PyValueError::new_err(format!(
                    "attempt to assign sequence of size {} to extended slice of size {}",
                    new_items.len(),
                    indices.slicelength
                )));
            }
            let mut i = indices.start;
            for item in new_items {
                items[i as usize] = item;
                i += indices.step;
            }
            return Ok(());
        }
        let index: isize = key.extract()?;
        let mut guard = self.lock();
        let items = guard.as_mixed(py)?;
        let idx = Self::resolve_index(items.len(), index)?;
        items[idx] = TokenEntry::from_py(value);
        Ok(())
    }

    fn __delitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<()> {
        if let Ok(slice) = key.cast::<PySlice>() {
            let mut guard = self.lock();
            let items = guard.as_mixed(py)?;
            let indices = slice.indices(Self::slice_len(items.len()))?;
            if indices.step == 1 {
                let range = Self::slice_range(indices.start, indices.stop, items.len());
                items.drain(range);
                return Ok(());
            }
            let mut positions = Vec::with_capacity(indices.slicelength);
            let mut i = indices.start;
            for _ in 0..indices.slicelength {
                positions.push(i as usize);
                i += indices.step;
            }
            positions.sort_unstable_by(|a, b| b.cmp(a));
            for pos in positions {
                items.remove(pos);
            }
            return Ok(());
        }
        let index: isize = key.extract()?;
        let mut guard = self.lock();
        let items = guard.as_mixed(py)?;
        let idx = Self::resolve_index(items.len(), index)?;
        items.remove(idx);
        Ok(())
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyResult<TokenListIter> {
        let py = slf.py();
        Ok(TokenListIter {
            list: slf.into_pyobject(py)?.unbind(),
            index: 0,
        })
    }

    fn __reversed__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let mut guard = self.lock();
        let out = PyList::empty(py);
        for entry in guard.as_mixed(py)?.iter_mut().rev() {
            out.append(entry.materialize(py)?)?;
        }
        out.call_method0(intern!(py, "__iter__"))
    }

    fn __contains__(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<bool> {
        for obj in self.snapshot(py)? {
            if obj.bind(py).eq(value)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn __eq__(slf: PyRef<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let py = slf.py();
        if slf.as_ptr() == other.as_ptr() {
            return Ok(true);
        }
        if !other.is_instance_of::<TokenList>() && !other.is_instance_of::<PyList>() {
            return Ok(false);
        }
        let (left, right) = if (slf.as_ptr() as usize) < (other.as_ptr() as usize) {
            let left = slf.snapshot(py)?;
            let Some(right) = Self::read_other(py, other)? else {
                return Ok(false);
            };
            (left, right)
        } else {
            let Some(right) = Self::read_other(py, other)? else {
                return Ok(false);
            };
            let left = slf.snapshot(py)?;
            (left, right)
        };
        if left.len() != right.len() {
            return Ok(false);
        }
        for (a, b) in left.iter().zip(right.iter()) {
            if !a.bind(py).eq(b.bind(py))? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn __ne__(slf: PyRef<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(!Self::__eq__(slf, other)?)
    }

    fn __add__<'py>(&self, py: Python<'py>, other: &Bound<'py, PyAny>) -> PyResult<TokenList> {
        let Some(right) = Self::read_other(py, other)? else {
            return Err(PyTypeError::new_err(format!(
                "can only concatenate list or TokenList (not \"{}\") to TokenList",
                other.get_type().name()?
            )));
        };
        let mut guard = self.lock();
        let left = guard.as_mixed(py)?;
        let mut combined = Vec::with_capacity(left.len() + right.len());
        for entry in left.iter() {
            combined.push(entry.clone_entry(py));
        }
        for obj in right {
            combined.push(TokenEntry::from_py(obj.bind(py)));
        }
        Ok(TokenList {
            items: Mutex::new(TokenStore::from_mixed(combined)),
        })
    }

    fn __iadd__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<()> {
        self.extend(py, other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let elems = self.snapshot(py)?;
        Ok(PyList::new(py, elems)?.repr()?.to_string())
    }

    fn append(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        self.lock().as_mixed(py)?.push(TokenEntry::from_py(value));
        Ok(())
    }

    fn extend(&self, py: Python<'_>, iterable: &Bound<'_, PyAny>) -> PyResult<()> {
        let added = Self::collect_entries(iterable)?;
        self.lock().as_mixed(py)?.extend(added);
        Ok(())
    }

    fn insert(&self, py: Python<'_>, index: isize, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let mut guard = self.lock();
        let items = guard.as_mixed(py)?;
        let pos = Self::clamp_index(items.len(), index);
        items.insert(pos, TokenEntry::from_py(value));
        Ok(())
    }

    #[pyo3(signature = (index=-1))]
    fn pop(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        let mut guard = self.lock();
        let items = guard.as_mixed(py)?;
        let idx = Self::resolve_index(items.len(), index)?;
        let mut entry = items.remove(idx);
        entry.materialize(py)
    }

    fn remove(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let elems = self.snapshot(py)?;
        for (i, obj) in elems.iter().enumerate() {
            if obj.bind(py).eq(value)? {
                let mut guard = self.lock();
                let items = guard.as_mixed(py)?;
                if i < items.len() {
                    items.remove(i);
                    return Ok(());
                }
                break;
            }
        }
        Err(PyValueError::new_err("TokenList.remove(x): x not in list"))
    }

    fn clear(&self) {
        self.lock().clear();
    }

    fn copy(&self, py: Python<'_>) -> TokenList {
        TokenList {
            items: Mutex::new(self.lock().clone_store(py)),
        }
    }

    #[pyo3(signature = (value, start=0, stop=None))]
    fn index(
        &self,
        py: Python<'_>,
        value: &Bound<'_, PyAny>,
        start: isize,
        stop: Option<isize>,
    ) -> PyResult<usize> {
        let elems = self.snapshot(py)?;
        let len = elems.len();
        let s = Self::clamp_index(len, start);
        let e = stop.map_or(len, |stop| Self::clamp_index(len, stop));
        for (i, obj) in elems[s..e.max(s)].iter().enumerate() {
            if obj.bind(py).eq(value)? {
                return Ok(s + i);
            }
        }
        Err(PyValueError::new_err("value is not in list"))
    }

    fn count(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<usize> {
        let elems = self.snapshot(py)?;
        let mut count = 0;
        for obj in elems {
            if obj.bind(py).eq(value)? {
                count += 1;
            }
        }
        Ok(count)
    }

    fn reverse(&self) {
        self.lock().reverse();
    }
}

/// `sqlglot.tokens.Tokenizer`; `ferrosql.dialects` has a subclass per dialect.
#[pyclass(subclass)]
pub struct Tokenizer {
    core: Arc<Mutex<TokenizerCore>>,
    /// Whether `tokenize` is Athena's, which routes between other tokenizers.
    athena: bool,
    /// The dialect whose settings the core has unchanged, for [`SPARES`].
    spare: Option<&'static str>,
}

/// The last core dropped of each dialect: `Dialect.tokenize` makes a tokenizer for every call, and
/// building its tables takes longer than most queries.
static SPARES: Mutex<BTreeMap<&str, Arc<Mutex<TokenizerCore>>>> = Mutex::new(BTreeMap::new());

fn spares() -> MutexGuard<'static, BTreeMap<&'static str, Arc<Mutex<TokenizerCore>>>> {
    SPARES.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for Tokenizer {
    fn drop(&mut self) {
        if let Some(name) = self.spare {
            // Forgets the last query
            let cleared = self.core().tokenize("").is_ok();
            if cleared {
                spares().insert(name, Arc::clone(&self.core));
            }
        }
    }
}

impl Tokenizer {
    fn core(&self) -> MutexGuard<'_, TokenizerCore> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Holds the settings of one of Athena's runs, for a replaced `tokenize`.
    pub(crate) fn set_run(&mut self, core: &TokenizerCore) {
        self.core = Arc::new(Mutex::new(core.clone()));
        self.spare = None;
        self.athena = false;
    }
}

#[pymethods]
impl Tokenizer {
    /// The tables are those of the class's `spec`; the settings it reads from `self.dialect`
    /// are those of `dialect`.
    #[new]
    #[pyo3(signature = (spec="", dialect=None, tables=None))]
    fn new(
        spec: &str,
        dialect: Option<&Bound<'_, PyAny>>,
        tables: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let dialect = resolve(dialect)?;
        let mut class = Dialect::get_or_raise(spec).map_err(|error| to_py_attached(&error))?;
        if let Some(tables) = tables {
            class = customised(class, tables)?;
        }
        let raise = |error| to_py_attached(&error);
        // One table of a built in dialect for both
        let own = std::ptr::eq(
            class.tokenizer_config().map_err(raise)?,
            dialect.tokenizer_config().map_err(raise)?,
        );
        let spare = own.then_some(class.data.name);
        let core = match spare.and_then(|name| spares().remove(name)) {
            Some(core) => core,
            None => Arc::new(Mutex::new(class.tokenizer_of(&dialect).map_err(raise)?)),
        };
        Ok(Self {
            core,
            athena: spec == "athena",
            spare,
        })
    }

    fn tokenize(&self, py: Python<'_>, sql: &str) -> PyResult<TokenList> {
        let athena = self.athena;
        let run = |core: &mut TokenizerCore| match athena {
            true => athena_tokenize(core, sql, None),
            false => core.tokenize(sql).map_err(SqlglotError::from),
        };
        let found = if sql.len() < DETACH_THRESHOLD
            && let Ok(mut core) = self.core.try_lock()
        {
            run(&mut core)
        } else {
            py.detach(|| run(&mut self.core()))
        };
        wrap_tokens_list(py, found)
    }

    /// The tokens scanned so far, also after an error.
    #[getter]
    fn tokens(&self, py: Python<'_>) -> TokenList {
        let tokens = py.detach(|| self.core().tokens().to_vec());
        TokenList::from_raw(tokens)
    }
}

fn wrap_tokens_list(
    py: Python<'_>,
    found: Result<Vec<tokens::Token>, SqlglotError>,
) -> PyResult<TokenList> {
    found
        .map(TokenList::from_raw)
        .map_err(|error| to_py(py, &error))
}

struct CachedTokenizer {
    spec: &'static str,
    core: TokenizerCore,
}

thread_local! {
    static FAST_TOKENIZER: RefCell<[Option<Box<CachedTokenizer>>; 4]> =
        const { RefCell::new([None, None, None, None]) };
}

fn take_cached(spec: &str) -> Option<Box<CachedTokenizer>> {
    FAST_TOKENIZER.with(|cell| {
        let mut slots = cell.borrow_mut();
        let idx = slots
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|c| c.spec == spec))?;
        slots[idx].take()
    })
}

fn put_cached(cached: Box<CachedTokenizer>) {
    FAST_TOKENIZER.with(|cell| {
        let mut slots = cell.borrow_mut();
        if let Some(empty) = slots.iter().position(Option::is_none) {
            slots[..=empty].rotate_right(1);
            slots[0] = Some(cached);
        } else {
            slots.rotate_right(1);
            slots[0] = Some(cached);
        }
    });
}

fn build_cached(py: Python<'_>, spec: &str) -> PyResult<Option<Box<CachedTokenizer>>> {
    let Ok(dialect) = Dialect::get_or_raise(spec) else {
        return Ok(None);
    };
    if dialect.user.is_some() || !(dialect.data.name == spec || spec.is_empty()) {
        return Ok(None);
    }
    let core = dialect.tokenizer_of(&dialect).map_err(|e| to_py(py, &e))?;
    Ok(Some(Box::new(CachedTokenizer {
        spec: dialect.data.name,
        core,
    })))
}

fn tokenize_cached(
    py: Python<'_>,
    sql: &Bound<'_, PyString>,
    spec: &str,
) -> PyResult<Option<TokenList>> {
    if spec.contains(',') || spec == "athena" {
        return Ok(None);
    }
    let sql_cow = sql.to_cow()?;
    let borrow_spans = matches!(sql_cow, std::borrow::Cow::Borrowed(_));
    let sql_str: &str = &sql_cow;
    if sql_str.len() < DETACH_THRESHOLD {
        if borrow_spans {
            let hit = FAST_TOKENIZER.with(|cell| {
                let mut slots = cell.borrow_mut();
                if let Some(first) = slots[0].as_mut()
                    && first.spec == spec
                {
                    return Some(
                        first
                            .core
                            .tokenize_spans(sql_str)
                            .map_err(SqlglotError::from),
                    );
                }
                let idx = slots.iter().enumerate().skip(1).find_map(|(i, slot)| {
                    slot.as_ref().is_some_and(|c| c.spec == spec).then_some(i)
                })?;
                let res = slots[idx]
                    .as_mut()
                    .map(|c| c.core.tokenize_spans(sql_str).map_err(SqlglotError::from))?;
                slots[..=idx].rotate_right(1);
                Some(res)
            });
            if let Some(found) = hit {
                let spans = found.map_err(|e| to_py(py, &e))?;
                return Ok(Some(TokenList::from_spans(sql.clone().unbind(), spans)));
            }
            let Some(mut cached) = build_cached(py, spec)? else {
                return Ok(None);
            };
            let found = cached
                .core
                .tokenize_spans(sql_str)
                .map_err(SqlglotError::from);
            put_cached(cached);
            let spans = found.map_err(|e| to_py(py, &e))?;
            return Ok(Some(TokenList::from_spans(sql.clone().unbind(), spans)));
        }
        let hit = FAST_TOKENIZER.with(|cell| {
            let mut slots = cell.borrow_mut();
            let idx = slots
                .iter()
                .position(|slot| slot.as_ref().is_some_and(|c| c.spec == spec))?;
            let res = slots[idx]
                .as_mut()
                .map(|c| c.core.tokenize_once(sql_str).map_err(SqlglotError::from))?;
            if idx > 0 {
                slots[..=idx].rotate_right(1);
            }
            Some(res)
        });
        if let Some(found) = hit {
            return Ok(Some(wrap_tokens_list(py, found)?));
        }
        let Some(mut cached) = build_cached(py, spec)? else {
            return Ok(None);
        };
        let found = cached
            .core
            .tokenize_once(sql_str)
            .map_err(SqlglotError::from);
        put_cached(cached);
        return Ok(Some(wrap_tokens_list(py, found)?));
    }
    let mut cached = match take_cached(spec) {
        Some(cached) => cached,
        None => {
            let Some(cached) = build_cached(py, spec)? else {
                return Ok(None);
            };
            cached
        }
    };
    if borrow_spans {
        let found = py.detach(|| {
            cached
                .core
                .tokenize_spans(sql_str)
                .map_err(SqlglotError::from)
        });
        put_cached(cached);
        let spans = found.map_err(|e| to_py(py, &e))?;
        return Ok(Some(TokenList::from_spans(sql.clone().unbind(), spans)));
    }
    let found = py.detach(|| {
        cached
            .core
            .tokenize_once(sql_str)
            .map_err(SqlglotError::from)
    });
    put_cached(cached);
    Ok(Some(wrap_tokens_list(py, found)?))
}

/// Fast path used by `Dialect.tokenize` for unmodified built-in dialects.
#[pyfunction]
pub(crate) fn _fast_tokenize(
    py: Python<'_>,
    sql: &Bound<'_, PyString>,
    spec: &str,
) -> PyResult<Option<TokenList>> {
    if has_custom_dialects() {
        return Ok(None);
    }
    tokenize_cached(py, sql, spec)
}

/// Tokenizes `sql` directly in Rust for stock built-in dialects, avoiding Python `Dialect` and
/// `Tokenizer` allocation and mutex churn.
#[pyfunction]
#[pyo3(signature = (sql, read=None, dialect=None))]
pub fn tokenize<'py>(
    py: Python<'py>,
    sql: &Bound<'py, PyString>,
    read: Option<&Bound<'py, PyAny>>,
    dialect: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let target = either(read, dialect)?;
    if !has_custom_dialects() {
        let spec = match target {
            None => Some(std::borrow::Cow::Borrowed("")),
            Some(obj) => match obj.cast::<PyString>() {
                Ok(s) => s.to_cow().ok(),
                Err(_) if !obj.is_truthy()? => Some(std::borrow::Cow::Borrowed("")),
                Err(_) => None,
            },
        };
        if let Some(spec) = spec
            && let Some(tokens) = tokenize_cached(py, sql, &spec)?
        {
            return Ok(Py::new(py, tokens)?.into_bound(py).into_any());
        }
    }
    let dialect_cls = dialects(py)?.getattr(intern!(py, "Dialect"))?;
    let instance = match target {
        Some(target) => dialect_cls.call_method1(intern!(py, "get_or_raise"), (target,))?,
        None => dialect_cls.call_method1(intern!(py, "get_or_raise"), (py.None(),))?,
    };
    instance.call_method1(intern!(py, "tokenize"), (sql,))
}

/// Declares both directions between the `Tokenizer` class attributes of Python and the fields of
/// [`TokenizerConfig`].
macro_rules! tables {
    ($($name:literal $field:ident $kind:ident,)*) => {
        fn attribute<'py>(
            py: Python<'py>,
            config: &TokenizerConfig,
            name: &str,
        ) -> PyResult<Option<Bound<'py, PyAny>>> {
            Ok(match name {
                $($name => Some($kind::show(py, &config.$field)?),)*
                _ => None,
            })
        }

        /// Replaces the table of the class attribute `name`.
        fn assign(config: &mut TokenizerConfig, name: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
            match name {
                $($name => config.$field = $kind::read(value)?,)*
                _ => {
                    let message = format!("overriding Tokenizer.{name} is not ported");
                    return Err(PyNotImplementedError::new_err(message));
                }
            }
            Ok(())
        }
    };
}

tables! {
    "SINGLE_TOKENS" single_tokens TokenMap,
    "KEYWORDS" keywords TokenMap,
    "QUOTES" quotes Pairs,
    "IDENTIFIERS" identifiers Pairs,
    "BIT_STRINGS" bit_strings Pairs,
    "BYTE_STRINGS" byte_strings Pairs,
    "HEX_STRINGS" hex_strings Pairs,
    "RAW_STRINGS" raw_strings Pairs,
    "HEREDOC_STRINGS" heredoc_strings Pairs,
    "UNICODE_STRINGS" unicode_strings Pairs,
    "STRING_ESCAPES" string_escapes Strings,
    "BYTE_STRING_ESCAPES" byte_string_escapes Strings,
    "IDENTIFIER_ESCAPES" identifier_escapes Strings,
    "COMMENTS" comments Comments,
    "HINT_START" hint_start Direct,
    "NESTED_COMMENTS" nested_comments Flag,
    "VAR_SINGLE_TOKENS" var_single_tokens Chars,
    "COMMANDS" commands Kinds,
    "COMMAND_PREFIX_TOKENS" command_prefix_tokens Kinds,
    "TOKENS_PRECEDING_HINT" tokens_preceding_hint Kinds,
    "NUMERIC_LITERALS" numeric_literals Direct,
}

fn kind_of(value: &Bound<'_, PyAny>) -> PyResult<tokens::TokenType> {
    Ok(value.cast::<TokenType>()?.get().0)
}

/// A delimiter, or a `(start, end)` pair of them.
fn pair(value: &Bound<'_, PyAny>) -> PyResult<(String, String)> {
    match value.extract::<String>() {
        Ok(one) => Ok((one.clone(), one)),
        Err(_) => value.extract(),
    }
}

struct TokenMap;
impl TokenMap {
    fn show<'py, K>(
        py: Python<'py>,
        found: &BTreeMap<K, tokens::TokenType>,
    ) -> PyResult<Bound<'py, PyAny>>
    where
        K: Clone + IntoPyObject<'py>,
    {
        let shown = PyDict::new(py);
        for (key, &kind) in found {
            shown.set_item(key.clone(), token_type_obj(py, kind)?)?;
        }
        Ok(shown.into_any())
    }
    fn read<'py, K>(value: &Bound<'py, PyAny>) -> PyResult<BTreeMap<K, tokens::TokenType>>
    where
        K: Ord + for<'a> FromPyObject<'a, 'py, Error = PyErr>,
    {
        value
            .cast::<PyDict>()?
            .iter()
            .map(|(key, kind)| Ok((key.extract()?, kind_of(&kind)?)))
            .collect()
    }
}

struct Pairs;
impl Pairs {
    fn show<'py>(py: Python<'py>, found: &[(String, String)]) -> PyResult<Bound<'py, PyAny>> {
        let items = found.iter().map(|(start, end)| match start == end {
            true => Ok(start.into_pyobject(py)?.into_any()),
            false => Ok((start, end).into_pyobject(py)?.into_any()),
        });
        Ok(PyList::new(py, items.collect::<PyResult<Vec<_>>>()?)?.into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<Vec<(String, String)>> {
        value.try_iter()?.map(|item| pair(&item?)).collect()
    }
}

struct Comments;
impl Comments {
    fn show<'py>(
        py: Python<'py>,
        found: &[(String, Option<String>)],
    ) -> PyResult<Bound<'py, PyAny>> {
        let items = found.iter().map(|(start, end)| match end {
            None => Ok(start.into_pyobject(py)?.into_any()),
            Some(end) => Ok((start, end).into_pyobject(py)?.into_any()),
        });
        Ok(PyList::new(py, items.collect::<PyResult<Vec<_>>>()?)?.into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<Vec<(String, Option<String>)>> {
        let items = value.try_iter()?.map(|item| {
            let item = item?;
            Ok(match item.extract::<String>() {
                Ok(start) => (start, None),
                Err(_) => {
                    let (start, end) = item.extract::<(String, String)>()?;
                    (start, Some(end))
                }
            })
        });
        items.collect()
    }
}

struct Strings;
impl Strings {
    fn show<'py>(py: Python<'py>, found: &[String]) -> PyResult<Bound<'py, PyAny>> {
        Ok(PyList::new(py, found)?.into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
        value.try_iter()?.map(|item| item?.extract()).collect()
    }
}

struct Chars;
impl Chars {
    fn show<'py>(py: Python<'py>, found: &[char]) -> PyResult<Bound<'py, PyAny>> {
        Ok(PySet::new(py, found)?.into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<Vec<char>> {
        value.try_iter()?.map(|item| item?.extract()).collect()
    }
}

struct Kinds;
impl Kinds {
    fn show<'py>(py: Python<'py>, found: &[tokens::TokenType]) -> PyResult<Bound<'py, PyAny>> {
        let items = found.iter().map(|&kind| TokenType(kind));
        Ok(PySet::new(py, items.collect::<Vec<_>>())?.into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<Vec<tokens::TokenType>> {
        value.try_iter()?.map(|item| kind_of(&item?)).collect()
    }
}

struct Direct;
impl Direct {
    fn show<'py, T: IntoPyObject<'py>>(py: Python<'py>, found: T) -> PyResult<Bound<'py, PyAny>> {
        found.into_bound_py_any(py)
    }
    fn read<'py, T>(value: &Bound<'py, PyAny>) -> PyResult<T>
    where
        T: for<'a> FromPyObject<'a, 'py, Error = PyErr>,
    {
        value.extract()
    }
}

struct Flag;
impl Flag {
    fn show<'py>(py: Python<'py>, found: &bool) -> PyResult<Bound<'py, PyAny>> {
        Ok(found.into_pyobject(py)?.to_owned().into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<bool> {
        value.is_truthy()
    }
}

/// `dialect` with the tables a subclass of its `Tokenizer` replaces, by attribute name.
pub(crate) fn customised(dialect: Dialect, tables: &Bound<'_, PyDict>) -> PyResult<Dialect> {
    let py = tables.py();
    let mut config = dialect
        .tokenizer_config()
        .map_err(|error| to_py(py, &error))?
        .clone();
    for (name, value) in tables {
        assign(&mut config, name.extract()?, &value)?;
    }
    dialect
        .with_tokenizer(config)
        .map_err(|error| to_py(py, &error))
}

/// `getattr(Tokenizer, name)` of the class of `spec`; `None` for any other name.
#[pyfunction]
pub(crate) fn _tokenizer_attribute<'py>(
    py: Python<'py>,
    spec: &str,
    name: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let dialect = Dialect::get_or_raise(spec).map_err(|error| to_py(py, &error))?;
    let config = dialect
        .tokenizer_config()
        .map_err(|error| to_py(py, &error))?;
    attribute(py, config, name)
}
