//! What each dialect's expression metadata says about a node.
//! `data.rs` is generated; `rules.rs` holds the functions it names.

mod data;
mod rules;

pub use data::{COERCES_TO, Typing};

pub fn typing(dialect: &str) -> Typing {
    match dialect {
        "DataFusion" => data::typing("Postgres"),
        _ => data::typing(dialect),
    }
}

use super::annotate_types::Annotate;
use crate::ast::DType;

#[derive(Debug, Clone, Copy)]
pub enum Rule {
    /// The node passes through unannotated.
    Keep,
    Returns(DType),
    /// Annotates by the types of the args; the `promote` and `array` flags change the result.
    ByArgs(&'static [&'static str], bool, bool),
    /// A `returns` data type, written in the base dialect.
    BaseType(&'static str),
    /// A type from SQL, built by the dialect.
    Type(&'static str),
    /// The first type if the arg is set, else the second.
    Flag(&'static str, DType, DType),
    Call(Annotate),
}
