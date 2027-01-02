//! The tokenizer, and the settings each dialect gives it.
//!
//! Internal: depend on `ferrosql`, which exports the public part. Anything here may change in any
//! release.

pub use ferrosql_base::{errors, helper, trie};

pub mod dialect_tokenizers;
mod plain;
mod plain_swar;
pub mod spans;
pub mod tokenizer_core;
pub mod tokens;
