//! Tree, dialects, parser and generator, with the parts of the optimizer they call. One crate
//! because they call each other, and builders are methods of [`ast::Ast`].
//! Internal: depend on `ferrosql`, which exports the public part. Anything here may change in any
//! release.

pub use ferrosql_base::{errors, helper, time, trie};
pub use ferrosql_tokenizer::{dialect_tokenizers, holes, tokenizer_core, tokens};

#[macro_use]
mod macros;
pub mod ast;
pub mod athena;
pub mod compact;
pub mod dialects;
pub mod expressions;
pub mod generator;
pub mod generators;
pub mod jsonpath;
pub mod log;
pub mod optimizer;
pub mod overrides;
pub mod parser;
pub mod parsers;
pub mod transforms;
mod unported;

#[doc(hidden)]
pub fn not_ported(place: &str) -> errors::SqlglotError {
    errors::SqlglotError::NotPorted(place.to_owned())
}
