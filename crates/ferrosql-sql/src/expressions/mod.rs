//! The parts of `sqlglot/expressions/*.py` beyond the tree itself: per-class properties and the
//! builders, as methods of [`Ast`](crate::ast::Ast), one file per Python file.
//!
//! Where Python takes `str | Expr`, these take nodes: parse strings first (`Dialect::parse_one`).
//! Strings that Python does not parse (identifiers, variables, data) are still accepted.
//! Properties that already live in [`crate::ast`] (`name`, `output_name`, `alias_or_name`,
//! `is_star`, ...) are not repeated here.

mod array;
mod builders;
mod constraints;
mod core;
mod datatypes;
mod ddl;
mod dml;
mod functions;
mod properties;
mod query;
mod temporal;

use std::fmt;

pub use builders::{TypeMapping, find_tables};
pub use core::{Convert, Name, PyScalar};
pub use query::JoinOptions;

/// Where Python raises.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ExprError {
    /// `AttributeError`: the node's class has no such member.
    NoAttribute(&'static str),
    /// `ValueError` or `AssertionError`, with sqlglot's message where it has one.
    Invalid(String),
    /// Python would call the SQL parser, which these builders do not.
    NeedsParser,
}

impl fmt::Display for ExprError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExprError::NoAttribute(name) => write!(f, "no attribute '{name}'"),
            ExprError::Invalid(message) => f.write_str(message),
            ExprError::NeedsParser => f.write_str("parsing SQL strings is not supported yet"),
        }
    }
}

impl std::error::Error for ExprError {}

/// The parser and generator raise what a builder raises.
impl From<ExprError> for crate::errors::SqlglotError {
    fn from(error: ExprError) -> Self {
        match error {
            ExprError::NeedsParser => crate::not_ported("parsing inside an expression builder"),
            error => Self::Value(error.to_string()),
        }
    }
}

fn invalid(message: impl Into<String>) -> ExprError {
    ExprError::Invalid(message.into())
}
