//! Python bindings for `ferrosql_core::anonymize`.

use std::collections::HashSet;

use ferrosql_core::anonymize;
use ferrosql_core::dialects::Dialect;
use ferrosql_core::tokens::{Token, TokenType};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyList, PyString};

use crate::api::{resolve, unlocked};
use crate::tokens::{Token as PyToken, TokenList};

/// `(token_type name, text, line, col, start, end, comments)`
type Row = (String, String, usize, usize, usize, usize, Vec<String>);

fn unknown(dialect: &str) -> PyErr {
    PyValueError::new_err(format!("Unknown dialect '{dialect}'"))
}

fn token((kind, text, line, col, start, end, comments): Row) -> PyResult<Token> {
    let token_type = TokenType::VARIANTS
        .iter()
        .find(|variant| format!("{variant:?}") == kind)
        .copied()
        .ok_or_else(|| PyValueError::new_err(format!("Unknown token type '{kind}'")))?;
    Ok(Token {
        token_type,
        text: text.into(),
        line,
        col,
        start,
        end,
        comments,
    })
}

fn rows(tokens: Vec<Token>) -> Vec<Row> {
    let row = |t: Token| {
        let kind = format!("{:?}", t.token_type);
        (
            kind,
            t.text.into(),
            t.line,
            t.col,
            t.start,
            t.end,
            t.comments,
        )
    };
    tokens.into_iter().map(row).collect()
}

/// `functions` holds the names in the dialect parser's `FUNCTIONS` and `FUNCTION_PARSERS`.
#[pyfunction]
pub fn _anonymize(
    py: Python<'_>,
    sql: &str,
    dialect: &str,
    functions: HashSet<String>,
) -> PyResult<Vec<Row>> {
    let tokens = py.detach(|| anonymize::anonymize(sql, dialect, |name| functions.contains(name)));
    tokens.map(rows).ok_or_else(|| unknown(dialect))
}

#[pyfunction]
pub fn _anonymize_tokens(
    found: Vec<Row>,
    dialect: &str,
    functions: HashSet<String>,
) -> PyResult<Vec<Row>> {
    let mut tokens: Vec<Token> = found.into_iter().map(token).collect::<PyResult<_>>()?;
    anonymize::anonymize_tokens(&mut tokens, dialect, |name| functions.contains(name))
        .ok_or_else(|| unknown(dialect))?;
    Ok(rows(tokens))
}

#[pyfunction]
pub fn _render(sql: &str, found: Vec<Row>, dialect: &str) -> PyResult<String> {
    let tokens: Vec<Token> = found.into_iter().map(token).collect::<PyResult<_>>()?;
    anonymize::render(sql, &tokens, dialect).ok_or_else(|| unknown(dialect))
}

fn functions(dialect: &Dialect) -> impl Fn(&str) -> bool {
    let parser = dialect.data.parser;
    move |name| {
        parser.entry(|flags| flags.functions, name).is_some()
            || parser.entry(|flags| flags.function_parsers, name).is_some()
    }
}

fn unwrap_tokens(tokens: &Bound<'_, PyList>) -> PyResult<Vec<Token>> {
    let tokens = tokens.iter();
    tokens
        .map(|token| Ok(token.cast::<PyToken>()?.get().0.clone()))
        .collect()
}

/// A list of tokens is anonymized in place.
// py: anonymize.py::anonymize
#[pyfunction]
#[pyo3(name = "anonymize", signature = (sql_or_tokens, dialect=None))]
pub fn public_anonymize<'py>(
    sql_or_tokens: &Bound<'py, PyAny>,
    dialect: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = sql_or_tokens.py();
    let dialect = resolve(dialect)?;
    let name = dialect.data.name;
    let wrap = |tokens: Vec<Token>| PyList::new(py, tokens.into_iter().map(PyToken));
    if let Ok(sql) = sql_or_tokens.cast::<PyString>() {
        let sql = sql.to_str()?;
        let tokens = unlocked(py, &dialect, || {
            anonymize::anonymize(sql, name, functions(&dialect))
        });
        return Ok(wrap(tokens.ok_or_else(|| unknown(name))?)?.into_any());
    }
    if let Ok(token_list) = sql_or_tokens.cast::<TokenList>() {
        let found = token_list.borrow().replace_tokens(py, |tokens| {
            anonymize::anonymize_tokens(tokens, name, functions(&dialect))
        })?;
        found.ok_or_else(|| unknown(name))?;
        return Ok(sql_or_tokens.clone());
    }
    let list = sql_or_tokens.cast::<PyList>()?;
    let mut tokens = unwrap_tokens(list)?;
    unlocked(py, &dialect, || {
        anonymize::anonymize_tokens(&mut tokens, name, functions(&dialect))
    })
    .ok_or_else(|| unknown(name))?;
    list.set_slice(0, list.len(), wrap(tokens)?.as_any())?;
    Ok(list.clone().into_any())
}

// py: anonymize.py::render
#[pyfunction]
#[pyo3(name = "render", signature = (sql, tokens, dialect=None))]
pub fn public_render(
    sql: &str,
    tokens: &Bound<'_, PyAny>,
    dialect: Option<&Bound<'_, PyAny>>,
) -> PyResult<String> {
    let py = tokens.py();
    let name = resolve(dialect)?.data.name;
    if let Ok(token_list) = tokens.cast::<TokenList>() {
        let rendered = token_list
            .borrow()
            .with_tokens(py, |tokens| anonymize::render(sql, tokens, name))?;
        return rendered.ok_or_else(|| unknown(name));
    }
    let list = tokens.cast::<PyList>()?;
    anonymize::render(sql, &unwrap_tokens(list)?, name).ok_or_else(|| unknown(name))
}
