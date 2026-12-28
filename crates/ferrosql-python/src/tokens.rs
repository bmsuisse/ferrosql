//! `Tokenizer`, `Token` and `TokenType` of `ferrosql-core`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ferrosql_core::athena::athena_tokenize;
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::tokenizer_core::TokenizerCore;
use ferrosql_core::tokens::{self, TokenizerConfig};

use pyo3::exceptions::{PyIndexError, PyNotImplementedError, PyTypeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList, PySet, PySlice, PyString};

use crate::api::{dialects, either, has_custom_dialects, resolve, to_py_attached};
use crate::errors::{TokenError, to_py};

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
    mixed: Option<Vec<TokenEntry>>,
}

impl TokenStore {
    fn from_raw(raw: Vec<tokens::Token>) -> Self {
        Self { raw, mixed: None }
    }

    fn from_mixed(items: Vec<TokenEntry>) -> Self {
        Self {
            raw: Vec::new(),
            mixed: Some(items),
        }
    }

    fn len(&self) -> usize {
        match &self.mixed {
            Some(items) => items.len(),
            None => self.raw.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn as_mixed(&mut self) -> &mut Vec<TokenEntry> {
        if self.mixed.is_none() {
            let raw = std::mem::take(&mut self.raw);
            return self
                .mixed
                .insert(raw.into_iter().map(TokenEntry::Raw).collect());
        }
        self.mixed.get_or_insert_with(Vec::new)
    }

    fn clear(&mut self) {
        self.raw.clear();
        if let Some(items) = &mut self.mixed {
            items.clear();
        }
    }

    fn reverse(&mut self) {
        match &mut self.mixed {
            Some(items) => items.reverse(),
            None => self.raw.reverse(),
        }
    }

    fn clone_store(&self, py: Python<'_>) -> Self {
        match &self.mixed {
            Some(items) => Self::from_mixed(items.iter().map(|e| e.clone_entry(py)).collect()),
            None => Self::from_raw(self.raw.clone()),
        }
    }
}

/// Lazy `collections.abc.MutableSequence` of [`Token`]s returned by `tokenize()`.
/// Holds `Vec<tokens::Token>` directly in O(1) until an element is first accessed from Python.
#[pyclass(sequence, module = "ferrosql.tokens")]
pub struct TokenList {
    items: Mutex<TokenStore>,
}

impl TokenList {
    fn from_raw(tokens: Vec<tokens::Token>) -> Self {
        Self {
            items: Mutex::new(TokenStore::from_raw(tokens)),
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
        match &guard.mixed {
            None => Ok(fun(&guard.raw)),
            Some(items) => {
                let mut raw = Vec::with_capacity(items.len());
                for entry in items {
                    match entry {
                        TokenEntry::Raw(tok) => raw.push(tok.clone()),
                        TokenEntry::Py(obj) => raw.push(obj.borrow(py).0.clone()),
                        TokenEntry::Any(obj) => {
                            raw.push(obj.bind(py).cast::<Token>()?.get().0.clone())
                        }
                    }
                }
                Ok(fun(&raw))
            }
        }
    }

    pub(crate) fn replace_tokens<R>(
        &self,
        py: Python<'_>,
        fun: impl FnOnce(&mut Vec<tokens::Token>) -> R,
    ) -> PyResult<R> {
        let mut guard = self.lock();
        match &mut guard.mixed {
            None => Ok(fun(&mut guard.raw)),
            Some(items) => {
                let mut raw = Vec::with_capacity(items.len());
                for entry in items.iter() {
                    match entry {
                        TokenEntry::Raw(tok) => raw.push(tok.clone()),
                        TokenEntry::Py(obj) => raw.push(obj.borrow(py).0.clone()),
                        TokenEntry::Any(obj) => {
                            raw.push(obj.bind(py).cast::<Token>()?.get().0.clone())
                        }
                    }
                }
                let result = fun(&mut raw);
                *items = raw.into_iter().map(TokenEntry::Raw).collect();
                Ok(result)
            }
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

    fn slice_len(len: usize) -> isize {
        len.min(isize::MAX as usize) as isize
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
            let borrowed = list.borrow();
            let mut guard = borrowed.lock();
            return Ok(Some(Self::materialize_all(py, guard.as_mixed())?));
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
        let items = guard.as_mixed();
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
            return Ok(Self {
                items: Mutex::new(TokenStore::from_raw(Vec::new())),
            });
        };
        let mut items = Vec::new();
        for item in iterable.try_iter()? {
            items.push(TokenEntry::from_py(&item?));
        }
        Ok(Self {
            items: Mutex::new(TokenStore::from_mixed(items)),
        })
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
            let items = guard.as_mixed();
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
        let items = guard.as_mixed();
        let idx = Self::resolve_index(items.len(), index)?;
        Ok(items[idx].materialize(py)?.into_bound(py))
    }

    fn __setitem__(&self, key: &Bound<'_, PyAny>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        if let Ok(slice) = key.cast::<PySlice>() {
            let new_items: Vec<TokenEntry> = value
                .try_iter()?
                .map(|item| Ok(TokenEntry::from_py(&item?)))
                .collect::<PyResult<_>>()?;
            let mut guard = self.lock();
            let items = guard.as_mixed();
            let indices = slice.indices(Self::slice_len(items.len()))?;
            if indices.step == 1 {
                let start = indices.start.max(0) as usize;
                let stop = indices.stop.max(start as isize) as usize;
                let stop = stop.min(items.len());
                items.splice(start..stop, new_items);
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
        let items = guard.as_mixed();
        let idx = Self::resolve_index(items.len(), index)?;
        items[idx] = TokenEntry::from_py(value);
        Ok(())
    }

    fn __delitem__(&self, key: &Bound<'_, PyAny>) -> PyResult<()> {
        if let Ok(slice) = key.cast::<PySlice>() {
            let mut guard = self.lock();
            let items = guard.as_mixed();
            let indices = slice.indices(Self::slice_len(items.len()))?;
            if indices.step == 1 {
                let start = indices.start.max(0) as usize;
                let stop = indices.stop.max(start as isize) as usize;
                let stop = stop.min(items.len());
                items.drain(start..stop);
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
        let items = guard.as_mixed();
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
        for entry in guard.as_mixed().iter_mut().rev() {
            out.append(entry.materialize(py)?)?;
        }
        out.call_method0(intern!(py, "__iter__"))
    }

    fn __contains__(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<bool> {
        let mut guard = self.lock();
        for entry in guard.as_mixed().iter_mut() {
            if entry.materialize(py)?.bind(py).eq(value)? {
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
        if let Ok(other_list) = other.cast::<TokenList>() {
            let borrowed = other_list.borrow();
            let mut left = slf.lock();
            let mut right = borrowed.lock();
            let left = left.as_mixed();
            let right = right.as_mixed();
            if left.len() != right.len() {
                return Ok(false);
            }
            for (a, b) in left.iter_mut().zip(right.iter_mut()) {
                if !a
                    .materialize(py)?
                    .bind(py)
                    .eq(b.materialize(py)?.bind(py))?
                {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if let Ok(other_list) = other.cast::<PyList>() {
            let mut left = slf.lock();
            let left = left.as_mixed();
            if left.len() != other_list.len() {
                return Ok(false);
            }
            for (a, b) in left.iter_mut().zip(other_list.iter()) {
                if !a.materialize(py)?.bind(py).eq(b)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        Ok(false)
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
        let left = guard.as_mixed();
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

    fn __iadd__(&self, other: &Bound<'_, PyAny>) -> PyResult<()> {
        self.extend(other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let mut guard = self.lock();
        let elems = Self::materialize_all(py, guard.as_mixed())?;
        Ok(PyList::new(py, elems)?.repr()?.to_string())
    }

    fn append(&self, value: &Bound<'_, PyAny>) {
        self.lock().as_mixed().push(TokenEntry::from_py(value));
    }

    fn extend(&self, iterable: &Bound<'_, PyAny>) -> PyResult<()> {
        let mut added = Vec::new();
        for item in iterable.try_iter()? {
            added.push(TokenEntry::from_py(&item?));
        }
        self.lock().as_mixed().extend(added);
        Ok(())
    }

    fn insert(&self, index: isize, value: &Bound<'_, PyAny>) {
        let mut guard = self.lock();
        let items = guard.as_mixed();
        let len = items.len();
        let pos = if index < 0 {
            index.checked_add(len as isize).unwrap_or(0).max(0) as usize
        } else {
            (index as usize).min(len)
        };
        items.insert(pos, TokenEntry::from_py(value));
    }

    #[pyo3(signature = (index=-1))]
    fn pop(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        let mut guard = self.lock();
        let items = guard.as_mixed();
        let idx = Self::resolve_index(items.len(), index)?;
        let mut entry = items.remove(idx);
        entry.materialize(py)
    }

    fn remove(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let mut guard = self.lock();
        let items = guard.as_mixed();
        for i in 0..items.len() {
            if items[i].materialize(py)?.bind(py).eq(value)? {
                items.remove(i);
                return Ok(());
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
        let mut guard = self.lock();
        let items = guard.as_mixed();
        let len = items.len() as isize;
        let s = if start < 0 {
            (start + len).max(0) as usize
        } else {
            start.min(len) as usize
        };
        let e = match stop {
            None => items.len(),
            Some(stop) if stop < 0 => (stop + len).max(0) as usize,
            Some(stop) => stop.min(len) as usize,
        };
        for (i, entry) in items[s..e.max(s)].iter_mut().enumerate() {
            if entry.materialize(py)?.bind(py).eq(value)? {
                return Ok(s + i);
            }
        }
        Err(PyValueError::new_err("value is not in list"))
    }

    fn count(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<usize> {
        let mut guard = self.lock();
        let mut count = 0;
        for entry in guard.as_mixed().iter_mut() {
            if entry.materialize(py)?.bind(py).eq(value)? {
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
        // Skip GIL detach/reattach on short SQL where the bounce dominates runtime.
        let run = || {
            let mut core = self.core();
            match self.athena {
                true => athena_tokenize(&mut core, sql, None),
                false => core.tokenize(sql).map_err(SqlglotError::from),
            }
        };
        let found = if sql.len() >= DETACH_THRESHOLD {
            py.detach(run)
        } else {
            run()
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
    match found {
        Ok(found) => Ok(TokenList::from_raw(found)),
        Err(SqlglotError::Token(error)) => {
            let raised = TokenError::new_err(error.message);
            raised.value(py).setattr("start", error.start)?;
            raised.value(py).setattr("end", error.end)?;
            Err(raised)
        }
        Err(error) => Err(to_py(py, &error)),
    }
}

struct CachedTokenizer {
    spec: &'static str,
    core: TokenizerCore,
}

thread_local! {
    static FAST_TOKENIZER: RefCell<Option<CachedTokenizer>> = const { RefCell::new(None) };
}

fn tokenize_cached(py: Python<'_>, sql: &str, spec: &str) -> PyResult<Option<TokenList>> {
    if spec.contains(',') || spec == "athena" {
        return Ok(None);
    }
    if sql.len() < DETACH_THRESHOLD {
        let hit = FAST_TOKENIZER.with(|cell| {
            let mut slot = cell.borrow_mut();
            let cached = slot.as_mut()?;
            if cached.spec == spec {
                Some(cached.core.tokenize_once(sql).map_err(SqlglotError::from))
            } else {
                None
            }
        });
        if let Some(found) = hit {
            return Ok(Some(wrap_tokens_list(py, found)?));
        }
        let Ok(dialect) = Dialect::get_or_raise(spec) else {
            return Ok(None);
        };
        if dialect.user.is_some() || !(dialect.data.name == spec || spec.is_empty()) {
            return Ok(None);
        }
        let mut core = dialect.tokenizer_of(&dialect).map_err(|e| to_py(py, &e))?;
        let found = core.tokenize_once(sql).map_err(SqlglotError::from);
        FAST_TOKENIZER.with(|cell| {
            *cell.borrow_mut() = Some(CachedTokenizer {
                spec: dialect.data.name,
                core,
            });
        });
        return Ok(Some(wrap_tokens_list(py, found)?));
    }
    let taken = FAST_TOKENIZER.with(|cell| cell.borrow_mut().take());
    let mut cached = match taken {
        Some(cached) if cached.spec == spec => cached,
        _ => {
            let Ok(dialect) = Dialect::get_or_raise(spec) else {
                return Ok(None);
            };
            if dialect.user.is_some() || !(dialect.data.name == spec || spec.is_empty()) {
                return Ok(None);
            }
            let core = dialect.tokenizer_of(&dialect).map_err(|e| to_py(py, &e))?;
            CachedTokenizer {
                spec: dialect.data.name,
                core,
            }
        }
    };
    let found = py.detach(|| cached.core.tokenize_once(sql).map_err(SqlglotError::from));
    FAST_TOKENIZER.with(|cell| {
        *cell.borrow_mut() = Some(cached);
    });
    Ok(Some(wrap_tokens_list(py, found)?))
}

/// Fast path used by `Dialect.tokenize` for unmodified built-in dialects.
#[pyfunction]
pub(crate) fn _fast_tokenize(py: Python<'_>, sql: &str, spec: &str) -> PyResult<Option<TokenList>> {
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
    sql: &str,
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
    "SINGLE_TOKENS" single_tokens Singles,
    "KEYWORDS" keywords Keywords,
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
    "HINT_START" hint_start Text,
    "NESTED_COMMENTS" nested_comments Flag,
    "VAR_SINGLE_TOKENS" var_single_tokens Chars,
    "COMMANDS" commands Kinds,
    "COMMAND_PREFIX_TOKENS" command_prefix_tokens Kinds,
    "TOKENS_PRECEDING_HINT" tokens_preceding_hint Kinds,
    "NUMERIC_LITERALS" numeric_literals Literals,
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

struct Singles;
impl Singles {
    fn show<'py>(
        py: Python<'py>,
        found: &BTreeMap<char, tokens::TokenType>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let shown = PyDict::new(py);
        for (&char, &kind) in found {
            shown.set_item(char, token_type_obj(py, kind)?)?;
        }
        Ok(shown.into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<BTreeMap<char, tokens::TokenType>> {
        let items = value.cast::<PyDict>()?.iter();
        items
            .map(|(key, kind)| Ok((key.extract()?, kind_of(&kind)?)))
            .collect()
    }
}

struct Keywords;
impl Keywords {
    fn show<'py>(
        py: Python<'py>,
        found: &BTreeMap<String, tokens::TokenType>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let shown = PyDict::new(py);
        for (word, &kind) in found {
            shown.set_item(word, token_type_obj(py, kind)?)?;
        }
        Ok(shown.into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<BTreeMap<String, tokens::TokenType>> {
        let items = value.cast::<PyDict>()?.iter();
        items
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

struct Literals;
impl Literals {
    fn show<'py>(py: Python<'py>, found: &BTreeMap<String, String>) -> PyResult<Bound<'py, PyAny>> {
        Ok(found.into_pyobject(py)?.into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<BTreeMap<String, String>> {
        value.extract()
    }
}

struct Text;
impl Text {
    fn show<'py>(py: Python<'py>, found: &str) -> PyResult<Bound<'py, PyAny>> {
        Ok(found.into_pyobject(py)?.into_any())
    }
    fn read(value: &Bound<'_, PyAny>) -> PyResult<String> {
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
