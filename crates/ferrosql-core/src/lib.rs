//! Parts of sqlglot ported function by function.

pub mod ast;
pub mod athena;
pub mod dialect_tokenizers;
pub mod dialects;
pub mod errors;
pub mod generator;
pub mod generators;
pub mod helper;
pub mod jsonpath;
pub mod overrides;
pub mod parser;
pub mod parsers;
pub mod time;
pub mod tokenizer_core;
pub mod tokens;
pub mod trie;

/// The Python code at `place` has no port yet.
fn not_ported(place: &str) -> errors::SqlglotError {
    errors::SqlglotError::NotPorted(place.to_owned())
}
