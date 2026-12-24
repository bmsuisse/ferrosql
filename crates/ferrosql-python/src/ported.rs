//! Python names for the parts of sqlglot that `ferrosql-core` ports: tokenizer, time and error text.

use std::collections::HashMap;

use ferrosql_core::time;
use ferrosql_core::tokenizer_core::{TokenizerCore, cached};
use ferrosql_core::tokens;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::api::resolve;
use crate::errors::{TokenError, to_py};

// py: sqlglot/time.py::format_time
#[pyfunction]
pub fn format_time(string: &str, mapping: HashMap<String, String>) -> Option<String> {
    time::format_time(string, &mapping, None)
}

// py: sqlglot/time.py::subsecond_precision
#[pyfunction]
pub fn subsecond_precision(timestamp_literal: &str) -> u8 {
    time::subsecond_precision(timestamp_literal)
}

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

/// `sqlglot.tokens.Tokenizer` of the default dialect.
#[pyclass]
pub struct Tokenizer(TokenizerCore);

#[pymethods]
impl Tokenizer {
    #[new]
    #[pyo3(signature = (dialect=None))]
    fn new(dialect: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let dialect = resolve(dialect)?;
        let config = dialect.tokenizer_config();
        let config = config.map_err(|error| Python::attach(|py| to_py(py, &error)))?;
        let name = dialect.data.name;
        Ok(Self(cached(name, || config, |core| core.clone())))
    }

    fn tokenize(&mut self, py: Python<'_>, sql: &str) -> PyResult<Vec<Token>> {
        match self.0.tokenize(sql) {
            Ok(found) => Ok(found.into_iter().map(Token).collect()),
            Err(error) => {
                let raised = TokenError::new_err(error.message);
                raised.value(py).setattr("start", error.start)?;
                raised.value(py).setattr("end", error.end)?;
                Err(raised)
            }
        }
    }

    /// The tokens scanned so far, also after an error.
    #[getter]
    fn tokens(&self) -> Vec<Token> {
        self.0.tokens().iter().cloned().map(Token).collect()
    }
}
