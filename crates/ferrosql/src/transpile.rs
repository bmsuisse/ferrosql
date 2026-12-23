//! SQL in, SQL out, built on `sqlparser`.

use sqlparser::dialect::{self, Dialect};
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::Token;

/// Why a statement could not be transpiled.
#[derive(Debug)]
pub enum TranspileError {
    /// The dialect name is not one `sqlparser` knows.
    UnknownDialect(String),
    /// `sqlparser` rejected the input.
    Parse(ParserError),
}

impl std::fmt::Display for TranspileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownDialect(name) => write!(f, "unknown dialect: {name}"),
            Self::Parse(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for TranspileError {}

fn dialect(name: &str) -> Result<Box<dyn Dialect>, TranspileError> {
    if name.is_empty() {
        return Ok(Box::new(dialect::GenericDialect {}));
    }
    // sqlglot's names where `sqlparser` uses another.
    let known = match name {
        "tsql" => "mssql",
        other => other,
    };
    dialect::dialect_from_str(known).ok_or_else(|| TranspileError::UnknownDialect(name.to_owned()))
}

/// Parses `sql` in the `read` dialect and prints each statement.
///
/// Input that is not a statement is tried as a single expression.
/// The output does not yet depend on a target dialect, and comments are dropped.
///
/// # Errors
/// Returns [`TranspileError`] for an unknown dialect or input that does not parse.
pub fn transpile(sql: &str, read: &str) -> Result<Vec<String>, TranspileError> {
    let dialect = dialect(read)?;
    match Parser::parse_sql(dialect.as_ref(), sql) {
        Ok(statements) => Ok(statements.iter().map(ToString::to_string).collect()),
        Err(error) => expression(dialect.as_ref(), sql)
            .map(|expr| vec![expr])
            .ok_or(TranspileError::Parse(error)),
    }
}

fn expression(dialect: &dyn Dialect, sql: &str) -> Option<String> {
    let mut parser = Parser::new(dialect).try_with_sql(sql).ok()?;
    let expr = parser.parse_expr().ok()?;
    (parser.peek_token().token == Token::EOF).then(|| expr.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_reports_errors() -> Result<(), TranspileError> {
        assert_eq!(
            transpile("select a from t", "")?,
            ["SELECT a FROM t".to_owned()]
        );
        assert_eq!(transpile("SELECT [a]", "tsql")?, ["SELECT [a]".to_owned()]);
        assert_eq!(transpile("a / b", "")?, ["a / b".to_owned()]);
        assert!(matches!(
            transpile("a b c", ""),
            Err(TranspileError::Parse(_))
        ));
        assert!(matches!(
            transpile("SELECT 1", "nope"),
            Err(TranspileError::UnknownDialect(_))
        ));
        assert!(matches!(
            transpile("SELECT (", ""),
            Err(TranspileError::Parse(_))
        ));
        Ok(())
    }
}
