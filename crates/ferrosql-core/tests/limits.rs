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

#[cfg(feature = "tokio")]
#[test]
fn a_dropped_run_does_not_start_its_queued_job() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::task::Poll;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .expect("a runtime");
    let ran = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&ran);
    runtime.block_on(async {
        let (release, blocked) = mpsc::channel::<()>();
        let busy = tokio::task::spawn_blocking(move || blocked.recv());
        let pool = ferrosql_core::tokio::Pool::new(2);
        {
            let job = pool.run(move || seen.store(true, Ordering::SeqCst));
            let mut job = std::pin::pin!(job);
            std::future::poll_fn(|cx| {
                assert!(job.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        release.send(()).expect("the busy job waits");
        busy.await.expect("no panic").expect("released");
        // Queued behind the dropped job, had that been kept
        tokio::task::spawn_blocking(|| {}).await.expect("no panic");
    });
    assert!(!ran.load(Ordering::SeqCst));
}
