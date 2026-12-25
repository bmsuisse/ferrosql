//! Parts of sqlglot ported function by function.

pub mod anonymize;
pub mod ast;
pub mod athena;
pub mod batch;
pub mod dialect_tokenizers;
pub mod dialects;
pub mod diff;
pub mod errors;
pub mod executor;
pub mod expressions;
pub mod generator;
pub mod generators;
pub mod helper;
pub mod jsonpath;
pub mod lineage;
pub mod log;
pub mod optimizer;
pub mod overrides;
pub mod parser;
pub mod parsers;
pub mod planner;
pub mod serde;
pub mod time;
pub mod tokenizer_core;
pub mod tokens;
#[cfg(feature = "tokio")]
pub mod tokio;
pub mod transforms;
pub mod trie;
mod unported;

/// The Python code at `place` has no port yet.
fn not_ported(place: &str) -> errors::SqlglotError {
    errors::SqlglotError::NotPorted(place.to_owned())
}

/// One SQL string per statement of `sql`, read as `read` and written as `write`.
/// `""` names the base dialect.
// py: sqlglot/__init__.py::transpile
pub fn transpile(
    sql: &str,
    read: &str,
    write: &str,
    parser: parser::ParserOptions,
    generator: generator::GeneratorOptions,
) -> Result<Vec<String>, errors::SqlglotError> {
    let write = dialects::Dialect::get_or_raise(write)?;
    let (mut ast, statements) = dialects::Dialect::get_or_raise(read)?.parse(sql, parser)?;
    statements
        .into_iter()
        .map(|statement| match statement {
            // The tree is dropped with `ast`, so there is nothing to keep by copying it
            Some(root) => write.generate_in_place(&mut ast, root, generator.clone()),
            None => Ok(String::new()),
        })
        .collect()
}
