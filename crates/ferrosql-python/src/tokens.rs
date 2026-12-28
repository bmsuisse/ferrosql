//! `Tokenizer`, `Token` and `TokenType` of `ferrosql-core`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ferrosql_core::athena::athena_tokenize;
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::tokenizer_core::TokenizerCore;
use ferrosql_core::tokens::{self, TokenizerConfig};

use pyo3::exceptions::PyNotImplementedError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList, PySet, PyString};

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

    fn tokenize<'py>(&self, py: Python<'py>, sql: &str) -> PyResult<Bound<'py, PyList>> {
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
    fn tokens<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let tokens = py.detach(|| self.core().tokens().to_vec());
        PyList::new(py, tokens.into_iter().map(Token))
    }
}

fn wrap_tokens_list<'py>(
    py: Python<'py>,
    found: Result<Vec<tokens::Token>, SqlglotError>,
) -> PyResult<Bound<'py, PyList>> {
    match found {
        Ok(found) => PyList::new(py, found.into_iter().map(Token)),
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

fn tokenize_cached<'py>(
    py: Python<'py>,
    sql: &str,
    spec: &str,
) -> PyResult<Option<Bound<'py, PyList>>> {
    if spec.contains(',') || spec == "athena" {
        return Ok(None);
    }
    if sql.len() < DETACH_THRESHOLD {
        let hit = FAST_TOKENIZER.with(|cell| {
            let mut slot = cell.borrow_mut();
            let cached = slot.as_mut()?;
            if cached.spec == spec {
                Some(cached.core.tokenize(sql).map_err(SqlglotError::from))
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
        let found = core.tokenize(sql).map_err(SqlglotError::from);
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
    let found = py.detach(|| cached.core.tokenize(sql).map_err(SqlglotError::from));
    FAST_TOKENIZER.with(|cell| {
        *cell.borrow_mut() = Some(cached);
    });
    Ok(Some(wrap_tokens_list(py, found)?))
}

/// Fast path used by `Dialect.tokenize` for unmodified built-in dialects.
#[pyfunction]
pub(crate) fn _fast_tokenize<'py>(
    py: Python<'py>,
    sql: &str,
    spec: &str,
) -> PyResult<Option<Bound<'py, PyList>>> {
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
            Some(obj) if !obj.is_truthy()? => Some(std::borrow::Cow::Borrowed("")),
            Some(obj) => obj.cast::<PyString>().ok().and_then(|s| s.to_cow().ok()),
        };
        if let Some(spec) = spec
            && let Some(tokens) = tokenize_cached(py, sql, &spec)?
        {
            return Ok(tokens.into_any());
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
