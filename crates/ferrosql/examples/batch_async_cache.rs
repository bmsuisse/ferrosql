// ANCHOR: main
use std::error::Error;
use std::sync::Arc;

use ferrosql::batch::Transpiler;
use ferrosql::dialects::Dialect;
use ferrosql::tokio::Pool;

fn main() -> Result<(), Box<dyn Error>> {
    let read = Dialect::get_or_raise("tsql")?;
    let write = Dialect::get_or_raise("duckdb")?;
    // The last argument is the cache capacity; 0 caches nothing
    let transpiler = Arc::new(Transpiler::new(
        read,
        write,
        Default::default(),
        Default::default(),
        1000,
    )?);

    // All CPUs (0), results in input order
    let sqls = ["SELECT TOP 1 a FROM t", "SELECT TOP 2 b FROM u"];
    for found in transpiler.transpile_many(&sqls, 0) {
        assert!(found.replay().is_ok());
    }

    // Async: the `tokio` feature
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let pool = Pool::new(0);
    let found = runtime.block_on(pool.transpile(&transpiler, sqls[0].to_owned()));
    let expected = ["SELECT a FROM t LIMIT 1".to_owned()];
    assert_eq!(found.replay().as_deref(), Ok(&expected[..]));
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
