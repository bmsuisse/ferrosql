//! `Tokenizer`, `Token` and `TokenType` of `ferrosql-core`.

use ferrosql_core::athena::athena_tokenize;
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::tokenizer_core::TokenizerCore;
use ferrosql_core::tokens;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::api::resolve;
use crate::errors::{TokenError, to_py};

#[pyclass(frozen, eq, hash)]
#[derive(PartialEq, Hash)]
struct TokenType(tokens::TokenType);

#[pymethods]
impl TokenType {
    #[getter]
    fn name(&self) -> String {
        format!("{:?}", self.0)
    }
}

/// The `TokenType` namespace: one attribute per variant.
pub fn token_types(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let members = PyDict::new(py);
    for &kind in tokens::TokenType::VARIANTS {
        members.set_item(format!("{kind:?}"), TokenType(kind))?;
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
    fn token_type(&self) -> TokenType {
        TokenType(self.0.token_type)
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
    core: TokenizerCore,
    /// Whether `tokenize` is Athena's, which routes between other tokenizers.
    athena: bool,
}

impl Tokenizer {
    /// Holds the settings of one of Athena's runs, for a replaced `tokenize`.
    pub(crate) fn set_run(&mut self, core: &TokenizerCore) {
        self.core = core.clone();
        self.athena = false;
    }
}

#[pymethods]
impl Tokenizer {
    /// The tables are those of the class's `spec`; the settings it reads from `self.dialect`
    /// are those of `dialect`.
    #[new]
    #[pyo3(signature = (spec="", dialect=None))]
    fn new(spec: &str, dialect: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let dialect = resolve(dialect)?;
        let core = Dialect::get_or_raise(spec).and_then(|class| class.tokenizer_of(&dialect));
        let core = core.map_err(|error| Python::attach(|py| to_py(py, &error)))?;
        Ok(Self {
            core,
            athena: spec == "athena",
        })
    }

    fn tokenize(&mut self, py: Python<'_>, sql: &str) -> PyResult<Vec<Token>> {
        let found = match self.athena {
            true => athena_tokenize(&mut self.core, sql, None),
            false => self.core.tokenize(sql).map_err(SqlglotError::from),
        };
        match found {
            Ok(found) => Ok(found.into_iter().map(Token).collect()),
            Err(SqlglotError::Token(error)) => {
                let raised = TokenError::new_err(error.message);
                raised.value(py).setattr("start", error.start)?;
                raised.value(py).setattr("end", error.end)?;
                Err(raised)
            }
            Err(error) => Err(to_py(py, &error)),
        }
    }

    /// The tokens scanned so far, also after an error.
    #[getter]
    fn tokens(&self) -> Vec<Token> {
        self.core.tokens().iter().cloned().map(Token).collect()
    }
}
