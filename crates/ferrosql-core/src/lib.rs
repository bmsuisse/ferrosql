//! Parts of sqlglot ported function by function. The code is in the `ferrosql-*` crates below this
//! one (see docs/ARCHITECTURE.md); this crate keeps it under one name, with what needs all of them:
//! `transpile`, the batches and the tokio pool.

pub use ferrosql_analysis::{anonymize, diff, lineage, serde};
pub use ferrosql_base::{errors, helper, time, trie};
pub use ferrosql_executor::{executor, planner};
pub use ferrosql_optimizer::optimizer;
pub use ferrosql_sql::{
    ast, athena, dialects, expressions, generator, generators, jsonpath, log, overrides, parser,
    parsers, transforms,
};
pub use ferrosql_tokenizer::{dialect_tokenizers, tokenizer_core, tokens};

pub mod batch;
#[cfg(feature = "tokio")]
pub mod tokio;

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
