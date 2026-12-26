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
        loop {
            if let Some(job) = jobs.join_next().await {
                return job.unwrap_or_else(resume);
            }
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
        for (at, item) in items.into_iter().enumerate() {
            let (permit, fun) = (self.permit().await, Arc::clone(&fun));
            jobs.spawn_blocking(move || {
                let _permit = permit;
                (at, fun(item))
            });
        }
        let mut done = Vec::with_capacity(jobs.len());
        while let Some(job) = jobs.join_next().await {
            done.push(job.unwrap_or_else(resume));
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

fn resume<T>(error: JoinError) -> T {
    // Jobs are never aborted while awaited, so a failed one has panicked
    panic::resume_unwind(error.into_panic())
}
