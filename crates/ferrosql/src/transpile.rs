//! SQL in, SQL out, built on `sqlparser`.

use sqlparser::dialect::{self, Dialect};
use sqlparser::parser::{Parser, ParserError};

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
    dialect::dialect_from_str(name).ok_or_else(|| TranspileError::UnknownDialect(name.to_owned()))
}

/// Parses `sql` in the `read` dialect and prints each statement.
///
/// The output does not yet depend on a target dialect, and comments are dropped.
///
/// # Errors
/// Returns [`TranspileError`] for an unknown dialect or input that does not parse.
pub fn transpile(sql: &str, read: &str) -> Result<Vec<String>, TranspileError> {
    let statements =
        Parser::parse_sql(dialect(read)?.as_ref(), sql).map_err(TranspileError::Parse)?;
    Ok(statements.iter().map(ToString::to_string).collect())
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
