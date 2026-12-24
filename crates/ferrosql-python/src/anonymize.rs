//! `sqlglot.anonymize`, taking and returning tokens as tuples until the parser can name functions.

use std::collections::HashSet;

use ferrosql_core::anonymize;
use ferrosql_core::tokens::{Token, TokenType};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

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
        text,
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
        (kind, t.text, t.line, t.col, t.start, t.end, t.comments)
    };
    tokens.into_iter().map(row).collect()
}

/// `functions` holds the names in the dialect parser's `FUNCTIONS` and `FUNCTION_PARSERS`.
#[pyfunction]
pub fn _anonymize(sql: &str, dialect: &str, functions: HashSet<String>) -> PyResult<Vec<Row>> {
    let tokens = anonymize::anonymize(sql, dialect, |name| functions.contains(name));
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
