//! SQL in, SQL out. `ferrosql-engine` does the work. When it cannot, `sqlparser` parses and prints,
//! with per-dialect rewrites in between.
//!
//! Each dialect file has the same four hooks. `read_*` normalizes the tree after parsing that
//! dialect, `write_*` adapts it before printing for that dialect. `finish` adjusts printed text.

mod databricks;
mod duckdb;
mod generic;
mod postgres;
mod tsql;

use std::ops::ControlFlow;

use ferrosql_engine::DialectType;
use sqlparser::ast::{Expr, Statement, visit_expressions_mut};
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

struct Hooks {
    read_statement: fn(&mut Statement),
    read_expr: fn(&mut Expr),
    write_statement: fn(&mut Statement),
    write_expr: fn(&mut Expr),
    finish: fn(String) -> String,
}

fn hooks(name: &str) -> Option<Hooks> {
    macro_rules! of {
        ($module:ident) => {
            Some(Hooks {
                read_statement: $module::read_statement,
                read_expr: $module::read_expr,
                write_statement: $module::write_statement,
                write_expr: $module::write_expr,
                finish: $module::finish,
            })
        };
    }
    match name {
        "postgres" => of!(postgres),
        "tsql" => of!(tsql),
        "databricks" => of!(databricks),
        "duckdb" => of!(duckdb),
        _ => None,
    }
}

fn parser_dialect(name: &str) -> Result<Box<dyn Dialect>, TranspileError> {
    Ok(match name {
        "" => Box::new(dialect::GenericDialect {}),
        "postgres" => postgres::dialect(),
        "tsql" => tsql::dialect(),
        "databricks" => databricks::dialect(),
        "duckdb" => duckdb::dialect(),
        other => dialect::dialect_from_str(other)
            .ok_or_else(|| TranspileError::UnknownDialect(other.to_owned()))?,
    })
}

enum Parsed {
    Statements(Vec<Statement>),
    Expression(Box<Expr>),
}

fn parse(sql: &str, dialect: &dyn Dialect) -> Result<Parsed, TranspileError> {
    Parser::parse_sql(dialect, sql)
        .map(Parsed::Statements)
        .or_else(|error| {
            // sqlglot also accepts a bare expression.
            expression(dialect, sql)
                .map(|expr| Parsed::Expression(Box::new(expr)))
                .ok_or(TranspileError::Parse(error))
        })
}

fn expression(dialect: &dyn Dialect, sql: &str) -> Option<Expr> {
    let mut parser = Parser::new(dialect).try_with_sql(sql).ok()?;
    let expr = parser.parse_expr().ok()?;
    (parser.peek_token().token == Token::EOF).then_some(expr)
}

fn exprs<V: sqlparser::ast::VisitMut>(node: &mut V, hook: fn(&mut Expr)) {
    let _: ControlFlow<()> = visit_expressions_mut(node, |expr| {
        hook(expr);
        ControlFlow::Continue(())
    });
}

fn polyglot(sql: &str, read: &str, write: &str) -> Option<Vec<String>> {
    let kind = |name: &str| match name {
        "" => Some(DialectType::Generic),
        other => other.parse::<DialectType>().ok(),
    };
    let (read, write) = (kind(read)?, kind(write)?);
    // A panic in the dependency must not take the caller down.
    std::panic::catch_unwind(|| ferrosql_engine::transpile(sql, read, write).ok())
        .ok()
        .flatten()
}

/// Parses `sql` in the `read` dialect and prints it for the `write` dialect.
///
/// An empty name means generic SQL. The `sqlparser` fallback drops comments.
///
/// # Errors
/// Returns [`TranspileError`] for an unknown dialect or input that does not parse.
pub fn transpile(sql: &str, read: &str, write: &str) -> Result<Vec<String>, TranspileError> {
    match polyglot(sql, read, write) {
        Some(out) => Ok(out),
        None => with_sqlparser(sql, read, write),
    }
}

fn with_sqlparser(sql: &str, read: &str, write: &str) -> Result<Vec<String>, TranspileError> {
    let mut parsed = parse(sql, parser_dialect(read)?.as_ref())?;
    parser_dialect(write)?;
    let (read, write) = (hooks(read), hooks(write));
    let finish = |text: String| write.as_ref().map_or(text.clone(), |h| (h.finish)(text));
    Ok(match &mut parsed {
        Parsed::Statements(statements) => statements
            .iter_mut()
            .map(|statement| {
                if let Some(h) = &read {
                    (h.read_statement)(statement);
                    exprs(statement, h.read_expr);
                }
                if let Some(h) = &write {
                    (h.write_statement)(statement);
                    exprs(statement, h.write_expr);
                }
                generic::statement(statement);
                exprs(statement, generic::expr);
                finish(generic::finish(statement.to_string()))
            })
            .collect(),
        Parsed::Expression(expr) => {
            if let Some(h) = &read {
                exprs(expr.as_mut(), h.read_expr);
            }
            if let Some(h) = &write {
                exprs(expr.as_mut(), h.write_expr);
            }
            exprs(expr.as_mut(), generic::expr);
            vec![finish(generic::finish(expr.to_string()))]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_reports_errors() -> Result<(), TranspileError> {
        assert_eq!(
            transpile("select a from t", "", "")?,
            ["SELECT a FROM t".to_owned()]
        );
        assert_eq!(
            transpile("SELECT [a]", "tsql", "tsql")?,
            ["SELECT [a]".to_owned()]
        );
        assert_eq!(transpile("a / b", "", "")?, ["a / b".to_owned()]);
        assert!(matches!(
            transpile("a b c", "", ""),
            Err(TranspileError::Parse(_))
        ));
        assert!(matches!(
            transpile("SELECT 1", "", "nope"),
            Err(TranspileError::UnknownDialect(_))
        ));
        Ok(())
    }
}
