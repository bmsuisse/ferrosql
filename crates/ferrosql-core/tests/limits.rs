//! Oversized thread counts and repeated generation stay bounded.

use ferrosql_core::ast::Kind;
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::split::statements;

#[test]
fn any_thread_count_splits() -> Result<(), SqlglotError> {
    for threads in [usize::MAX, usize::MAX / (64 << 10) + 1] {
        let dialect = Dialect::get_or_raise("")?;
        let sql = "SELECT 1; SELECT 2";
        let found = statements(dialect, sql.as_bytes(), Default::default())?;
        assert_eq!(found.threads(threads).count(), 2);
    }
    Ok(())
}

#[test]
fn generation_keeps_no_nodes() -> Result<(), SqlglotError> {
    for name in ["", "tsql", "athena"] {
        let dialect = Dialect::get_or_raise(name)?;
        let (mut ast, root) = dialect.parse_one(
            "CREATE TABLE t AS SELECT DISTINCT ON (a) a, b FROM x",
            Default::default(),
        )?;
        let nodes = ast.node_count();
        let first = dialect.generate(&mut ast, root, Default::default())?;
        assert_eq!(dialect.generate(&mut ast, root, Default::default())?, first);
        assert_eq!(ast.node_count(), nodes, "{name}");
        assert_eq!(ast[root].kind, Kind::Create);
    }
    Ok(())
}

#[cfg(feature = "tokio")]
#[test]
fn any_pool_limit_is_accepted() {
    ferrosql_core::tokio::Pool::new(usize::MAX);
}
