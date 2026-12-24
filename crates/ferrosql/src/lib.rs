//! ferrosql: a SQL parser and transpiler, a port of sqlglot. This is `ferrosql-core` under the
//! product's name.
//!
//! ```
//! let sql = ferrosql::transpile("SELECT TOP 1 a FROM t", "tsql", "postgres", Default::default(), Default::default());
//! assert_eq!(sql.ok(), Some(vec!["SELECT a FROM t LIMIT 1".to_owned()]));
//! ```

pub use ferrosql_core::*;
