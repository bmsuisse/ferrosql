//! Port of `sqlglot/typing/`: what each dialect's `EXPRESSION_METADATA` says about a node.
//!
//! `data.rs` is generated; `rules.rs` holds the functions it names.

mod data;
mod rules;

pub use data::{COERCES_TO, Typing, typing};

use super::annotate_types::Annotate;
use crate::ast::DType;

/// One `EXPRESSION_METADATA` entry.
#[derive(Debug, Clone, Copy)]
pub enum Rule {
    /// The node passes through unannotated.
    Keep,
    Returns(DType),
    /// `_annotate_by_args(e, *args, promote=..., array=...)`.
    ByArgs(&'static [&'static str], bool, bool),
    /// A `returns` data type, written in the base dialect.
    BaseType(&'static str),
    /// A type from SQL, built by the dialect.
    Type(&'static str),
    /// The first type if the arg is set, else the second.
    Flag(&'static str, DType, DType),
    Call(Annotate),
}
