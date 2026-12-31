//! Async callers of the CPU bound functions (feature `tokio`): they run on tokio's blocking
//! threads, so that the runtime is never blocked, at most as many at once as the pool allows.
//!
//! Dropping a future stops the jobs it has not started; a running one finishes unobserved.
//!
//! ```
//! # use std::sync::Arc;
//! use ferrosql_core::batch::Transpiler;
//! use ferrosql_core::dialects::Dialect;
//! use ferrosql_core::tokio::Pool;
//!
//! let (read, write) = (Dialect::get_or_raise("tsql")?, Dialect::get_or_raise("postgres")?);
//! let transpiler = Arc::new(Transpiler::new(read, write, Default::default(), Default::default(), 0)?);
//! let runtime = ::tokio::runtime::Builder::new_current_thread().build()?;
//! let found = runtime.block_on(Pool::new(0).transpile(&transpiler, "SELECT TOP 1 a FROM t".into()));
//! assert_eq!(found.replay().as_deref(), Ok(&["SELECT a FROM t LIMIT 1".to_owned()][..]));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [`execute`](crate::executor::execute) takes and returns values that cannot change threads: build
//! and read them inside [`Pool::run`].

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::{panic, thread};

use ::tokio::sync::{OwnedSemaphorePermit, Semaphore};
use ::tokio::task::{JoinError, JoinSet};

use crate::ast::{Ast, NodeId};
use crate::batch::{Optimizer, Outcome, Transpiler};
use crate::dialects::Dialect;
use crate::parser::ParserOptions;

/// How many jobs may run at once. Clones share the limit.
#[derive(Clone, Debug)]
pub struct Pool(Arc<Semaphore>);

impl Pool {
    /// A `limit` of 0 stands for one job per CPU.
    pub fn new(limit: usize) -> Self {
        let limit = match limit {
            0 => thread::available_parallelism().map_or(1, NonZeroUsize::get),
            given => given,
        };
        Self(Arc::new(Semaphore::new(limit.min(Semaphore::MAX_PERMITS))))
    }

    /// The pool's semaphore is never closed, so there always is a permit to wait for.
    async fn permit(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.0).acquire_owned().await.ok()
    }

    /// Runs `fun` on a blocking thread. A panic in it goes on in the caller.
    pub async fn run<T: Send + 'static>(&self, fun: impl FnOnce() -> T + Send + 'static) -> T {
        let permit = self.permit().await;
        // Unlike a `JoinHandle`, a set aborts on drop the job that is still queued
        let mut jobs = JoinSet::new();
        jobs.spawn_blocking(move || {
            let _permit = permit;
            fun()
        });
        match jobs.join_next().await {
            Some(job) => resolve_or_park(job).await,
            // Unexpectedly empty: park rather than panic/spin.
            None => std::future::pending().await,
        }
    }

    /// `fun` of every item, in the order of the items.
    pub async fn map<I: Send + 'static, T: Send + 'static>(
        &self,
        items: Vec<I>,
        fun: impl Fn(I) -> T + Send + Sync + 'static,
    ) -> Vec<T> {
        let fun = Arc::new(fun);
        let mut jobs = JoinSet::new();
        let mut done = Vec::with_capacity(items.len());
        for (at, item) in items.into_iter().enumerate() {
            while let Some(job) = jobs.try_join_next() {
                done.push(resolve_or_park(job).await);
            }
            let (permit, fun) = (self.permit().await, Arc::clone(&fun));
            jobs.spawn_blocking(move || {
                let _permit = permit;
                (at, fun(item))
            });
        }
        while let Some(job) = jobs.join_next().await {
            done.push(resolve_or_park(job).await);
        }
        done.sort_unstable_by_key(|(at, _)| *at);
        done.into_iter().map(|(_, result)| result).collect()
    }

    pub async fn parse(
        &self,
        dialect: &Dialect,
        sql: String,
    ) -> Outcome<(Ast, Vec<Option<NodeId>>)> {
        let dialect = dialect.clone();
        self.run(move || parse(&dialect, &sql)).await
    }

    pub async fn parse_many(
        &self,
        dialect: &Dialect,
        sqls: Vec<String>,
    ) -> Vec<Outcome<(Ast, Vec<Option<NodeId>>)>> {
        let dialect = dialect.clone();
        self.map(sqls, move |sql| parse(&dialect, &sql)).await
    }

    pub async fn transpile(
        &self,
        transpiler: &Arc<Transpiler>,
        sql: String,
    ) -> Arc<Outcome<Vec<String>>> {
        let transpiler = Arc::clone(transpiler);
        self.run(move || transpiler.transpile(&sql)).await
    }

    pub async fn transpile_many(
        &self,
        transpiler: &Arc<Transpiler>,
        sqls: Vec<String>,
    ) -> Vec<Arc<Outcome<Vec<String>>>> {
        let transpiler = Arc::clone(transpiler);
        self.map(sqls, move |sql| transpiler.transpile(&sql)).await
    }

    pub async fn optimize(&self, optimizer: &Arc<Optimizer>, sql: String) -> Arc<Outcome<String>> {
        let optimizer = Arc::clone(optimizer);
        self.run(move || optimizer.optimize(&sql)).await
    }

    pub async fn optimize_many(
        &self,
        optimizer: &Arc<Optimizer>,
        sqls: Vec<String>,
    ) -> Vec<Arc<Outcome<String>>> {
        let optimizer = Arc::clone(optimizer);
        self.map(sqls, move |sql| optimizer.optimize(&sql)).await
    }
}

fn parse(dialect: &Dialect, sql: &str) -> Outcome<(Ast, Vec<Option<NodeId>>)> {
    Outcome::of(|| dialect.parse(sql, ParserOptions::default()))
}

async fn resolve_or_park<T>(job: Result<T, JoinError>) -> T {
    match job {
        Ok(value) => value,
        Err(error) if error.is_panic() => panic::resume_unwind(error.into_panic()),
        Err(_) => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn pool_run_map_order_panic_and_cancel() {
        let rt = ::tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let pool = Pool::new(2);

        rt.block_on(async {
            assert_eq!(pool.run(|| 40 + 2).await, 42);

            let out = pool
                .map((0..8).collect(), |i| {
                    if i % 2 == 0 {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    i * 3
                })
                .await;
            assert_eq!(out, [0, 3, 6, 9, 12, 15, 18, 21]);

            // Panic propagates to caller and leaves the pool healthy afterwards.
            let panicked = ::tokio::spawn({
                let pool = pool.clone();
                async move { pool.run(|| panic!("boom")).await }
            })
            .await;
            assert!(panicked.is_err());
            assert_eq!(pool.run(|| 99).await, 99);

            // Dropping a pending future leaves the queued job unexecuted.
            let single = Pool::new(1);
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let blocker = ::tokio::spawn({
                let single = single.clone();
                async move {
                    single
                        .run(move || {
                            entered_tx.send(()).unwrap();
                            release_rx.recv().unwrap();
                        })
                        .await
                }
            });
            ::tokio::task::yield_now().await;
            entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let queued_ran = Arc::new(AtomicBool::new(false));
            let queued_flag = Arc::clone(&queued_ran);
            {
                let mut pending = Box::pin(single.run(move || {
                    queued_flag.store(true, Ordering::SeqCst);
                }));
                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                assert!(pending.as_mut().poll(&mut cx).is_pending());
            }
            release_tx.send(()).unwrap();
            blocker.await.unwrap();
            // Ensure semaphore permit returned cleanly and queued job never ran.
            assert_eq!(single.run(|| 7).await, 7);
            assert!(!queued_ran.load(Ordering::SeqCst));
        });
    }
}
