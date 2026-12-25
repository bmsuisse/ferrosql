//! Builders and per-class properties, as methods of [`Ast`](crate::ast::Ast).
//! These take nodes where the API takes `str | Expr`: parse strings first with `Dialect::parse_one`.
//! Identifiers, variables and data strings are still accepted as text.
//! Properties that already live in [`crate::ast`] are not repeated here.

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

/// Errors from the builders.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ExprError {
    /// The node's class has no such member.
    NoAttribute(&'static str),
    /// Invalid input.
    Invalid(String),
    /// Needs the SQL parser, which these builders do not call.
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

/// Lets the parser and generator propagate builder errors.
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
