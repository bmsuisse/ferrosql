//! Parallel batches and opt-in result caches.
//!
//! A [`Transpiler`] or [`Optimizer`] fixes dialects, options and schema when it is built, so the
//! SQL text alone keys its cache: for other settings or another schema, build another one. Both
//! refuse dialects and schemas with overrides, whose answers may change between calls.

use std::cell::Cell;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;

use crate::ast::{Ast, NodeId};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::generator::GeneratorOptions;
use crate::log::{self, Source};
use crate::optimizer::schema::MappingSchema;
use crate::optimizer::{Options, optimize};
use crate::parser::ParserOptions;

/// What one call returned and logged.
#[derive(Debug)]
pub struct Outcome<T> {
    result: Result<T, SqlglotError>,
    logs: Vec<(Source, String)>,
}

impl<T> Outcome<T> {
    /// Runs `fun`, keeping apart what it logs.
    pub fn of(fun: impl FnOnce() -> Result<T, SqlglotError>) -> Self {
        let mut logs = Vec::new();
        // Also on a panic, what was logged before is put back and what `fun` logged is dropped
        let result = log::quietly(|| {
            let result = fun();
            logs = log::take();
            result
        });
        Self { result, logs }
    }

    /// Logs on this thread what the call logged, and returns what it returned.
    pub fn replay(&self) -> &Result<T, SqlglotError> {
        replay(&self.logs);
        &self.result
    }

    /// As [`Outcome::replay`], giving the result away.
    pub fn into_result(self) -> Result<T, SqlglotError> {
        replay(&self.logs);
        self.result
    }
}

fn replay(logs: &[(Source, String)]) {
    for (source, message) in logs {
        log::log(*source, message.as_str());
    }
}

thread_local! {
    static IN_POOL: Cell<bool> = const { Cell::new(false) };
}

/// Marks the current thread as inside a [`WorkPool`] wave so nested calls fall back instead of
/// deadlocking on the wave barrier.
struct InPool;

impl InPool {
    fn enter() -> Option<Self> {
        IN_POOL.with(|in_pool| (!in_pool.replace(true)).then_some(Self))
    }
}

impl Drop for InPool {
    fn drop(&mut self) {
        IN_POOL.with(|in_pool| in_pool.set(false));
    }
}

/// A reusable pool of 8 MB-stack worker threads so batch calls avoid spawning OS threads.
struct WorkPool {
    pid: u32,
    workers: AtomicUsize,
    state: Mutex<PoolState>,
    wake: Condvar,
    done: Condvar,
}

type JobFn = Arc<dyn Fn() + Send + Sync>;

struct PoolState {
    generation: u64,
    job: Option<JobFn>,
    remaining: usize,
}

impl WorkPool {
    fn new() -> Self {
        Self {
            pid: std::process::id(),
            workers: AtomicUsize::new(1),
            state: Mutex::new(PoolState {
                generation: 0,
                job: None,
                remaining: 0,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
        }
    }

    fn run_on_pool(&self, count: usize, job: JobFn) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // Serialize concurrent callers onto the pool so `remaining` tracks one wave.
        while guard.remaining > 0 {
            guard = self
                .done
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
        }
        guard.generation += 1;
        let generation = guard.generation;
        guard.job = Some(Arc::clone(&job));
        guard.remaining = count;
        self.wake.notify_all();
        drop(guard);

        // Help execute on the calling thread too, dropping our `JobFn` clone before signaling.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _in_pool = InPool::enter();
            job();
        }));

        let dropped_job = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let mut dropped_job = None;
            if guard.generation == generation && guard.remaining > 0 {
                guard.remaining -= 1;
                if guard.remaining == 0 {
                    dropped_job = guard.job.take();
                    self.done.notify_all();
                } else {
                    while guard.generation == generation && guard.remaining > 0 {
                        guard = self
                            .done
                            .wait(guard)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                }
            }
            dropped_job
        };
        drop(dropped_job);
    }
}

fn shared_pool(threads: usize) -> Option<&'static Arc<WorkPool>> {
    static POOL: OnceLock<Option<Arc<WorkPool>>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        if threads <= 1 {
            return None;
        }
        let pool = Arc::new(WorkPool::new());
        let mut spawned = 0usize;
        for _ in 1..threads {
            let worker = Arc::clone(&pool);
            let res = thread::Builder::new().stack_size(8 << 20).spawn(move || {
                let mut seen = 0u64;
                loop {
                    let job = {
                        let mut guard = worker.state.lock().unwrap_or_else(PoisonError::into_inner);
                        while guard.generation == seen || guard.job.is_none() {
                            guard = worker
                                .wake
                                .wait(guard)
                                .unwrap_or_else(PoisonError::into_inner);
                        }
                        seen = guard.generation;
                        guard.job.clone()
                    };
                    if let Some(job) = job {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                            let _in_pool = InPool::enter();
                            job();
                        }));
                        let dropped_job = {
                            let mut guard =
                                worker.state.lock().unwrap_or_else(PoisonError::into_inner);
                            let mut dropped_job = None;
                            if guard.generation == seen && guard.remaining > 0 {
                                guard.remaining -= 1;
                                if guard.remaining == 0 {
                                    dropped_job = guard.job.take();
                                    worker.done.notify_all();
                                }
                            }
                            dropped_job
                        };
                        drop(dropped_job);
                    }
                }
            });
            if res.is_ok() {
                spawned += 1;
            } else {
                break;
            }
        }
        if spawned == 0 {
            None
        } else {
            pool.workers.store(spawned + 1, Ordering::Release);
            Some(pool)
        }
    });
    pool.as_ref().filter(|p| p.pid == std::process::id())
}

fn default_threads(threads: usize) -> usize {
    match threads {
        0 => thread::available_parallelism().map_or(1, NonZeroUsize::get),
        given => given,
    }
}

/// `fun` of every item on up to `threads` threads (0: one per CPU), in the order of the items.
///
/// ```
/// let doubled = ferrosql_core::batch::parallel(&[1, 2, 3], 0, |n| n * 2);
/// assert_eq!(doubled, [2, 4, 6]);
/// ```
pub fn parallel<T: Sync, R: Send>(
    items: &[T],
    threads: usize,
    fun: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let threads = default_threads(threads);
    if items.len() <= 1 || threads <= 1 {
        return items.iter().map(fun).collect();
    }
    let next = AtomicUsize::new(0);
    // Threads take several items at a time: a cached answer costs less than sharing the counter
    let size = (items.len() / threads.saturating_mul(16)).clamp(1, 256);
    let work = || {
        let mut done = Vec::new();
        loop {
            let at = next.fetch_add(size, Ordering::Relaxed);
            let Some(rest) = items.get(at..) else {
                return done;
            };
            let chunk = &rest[..size.min(rest.len())];
            done.push((at, chunk.iter().map(&fun).collect::<Vec<_>>()));
        }
    };
    let mut done = thread::scope(|scope| {
        // As deep a stack as a main thread has; a thread the system refuses is done without
        let spawned: Vec<_> = (1..threads.min(items.len()))
            .map_while(|_| {
                let builder = thread::Builder::new().stack_size(8 << 20);
                builder.spawn_scoped(scope, work).ok()
            })
            .collect();
        let mut done = work();
        for worker in spawned {
            match worker.join() {
                Ok(found) => done.extend(found),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        done
    });
    done.sort_unstable_by_key(|(at, _)| *at);
    done.into_iter().flat_map(|(_, results)| results).collect()
}

/// As [`parallel`], using the shared persistent worker pool when `threads` fits on it.
///
/// ```
/// use std::sync::Arc;
/// let doubled = ferrosql_core::batch::parallel_arc(Arc::from([1, 2, 3]), 0, |n| n * 2);
/// assert_eq!(doubled, [2, 4, 6]);
/// ```
pub fn parallel_arc<T, R>(
    items: Arc<[T]>,
    threads: usize,
    fun: impl Fn(&T) -> R + Send + Sync + 'static,
) -> Vec<R>
where
    T: Send + Sync + 'static,
    R: Send + 'static,
{
    let count = items.len();
    let max_threads = default_threads(threads);
    if count <= 1 || max_threads <= 1 {
        return items.iter().map(fun).collect();
    }
    let workers = max_threads.min(count);
    let Some(pool) = (!IN_POOL.with(Cell::get))
        .then(|| shared_pool(default_threads(0)))
        .flatten()
        .filter(|pool| max_threads <= pool.workers.load(Ordering::Acquire))
    else {
        return parallel(&items, max_threads, fun);
    };
    let participants = pool.workers.load(Ordering::Acquire);
    let active = workers.min(participants);
    let size = (count / active.saturating_mul(4)).clamp(4, 256);
    let next = Arc::new(AtomicUsize::new(0));
    let claimed = Arc::new(AtomicUsize::new(0));
    type Chunks<R> = Vec<(usize, Vec<R>)>;
    let results: Arc<Mutex<Chunks<R>>> = Arc::new(Mutex::new(Vec::new()));
    let panic_slot: Arc<Mutex<Option<Box<dyn std::any::Any + Send>>>> = Arc::new(Mutex::new(None));
    let job: JobFn = {
        let items = Arc::clone(&items);
        let next = Arc::clone(&next);
        let claimed = Arc::clone(&claimed);
        let results = Arc::clone(&results);
        let panic_slot = Arc::clone(&panic_slot);
        let fun = Arc::new(fun);
        Arc::new(move || {
            if claimed.fetch_add(1, Ordering::Relaxed) >= active {
                return;
            }
            let mut local = Vec::new();
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                loop {
                    let at = next.fetch_add(size, Ordering::Relaxed);
                    let Some(rest) = items.get(at..) else {
                        break;
                    };
                    let chunk = &rest[..size.min(rest.len())];
                    local.push((at, chunk.iter().map(&*fun).collect::<Vec<_>>()));
                }
            }));
            if let Err(panic) = caught {
                let mut slot = panic_slot.lock().unwrap_or_else(PoisonError::into_inner);
                if slot.is_none() {
                    *slot = Some(panic);
                }
                // Stop other workers from pulling more chunks.
                next.store(count, Ordering::Relaxed);
            }
            if !local.is_empty() {
                results
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend(local);
            }
        })
    };
    pool.run_on_pool(participants, job);
    if let Some(panic) = panic_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        std::panic::resume_unwind(panic);
    }
    let mut done = std::mem::take(&mut *results.lock().unwrap_or_else(PoisonError::into_inner));
    done.sort_unstable_by_key(|(at, _)| *at);
    done.into_iter().flat_map(|(_, chunk)| chunk).collect()
}

/// The least recently used of at most `capacity` entries goes first. O(1) hit and insert via an
/// intrusive doubly-linked list stored in a `Vec`.
struct Cache<V> {
    capacity: usize,
    entries: Mutex<Entries<V>>,
}

struct Entry<V> {
    key: Arc<str>,
    value: Arc<V>,
    prev: usize,
    next: usize,
}

const NO_INDEX: usize = usize::MAX;

struct Entries<V> {
    by_key: HashMap<Arc<str>, usize>,
    slots: Vec<Option<Entry<V>>>,
    free: Vec<usize>,
    head: usize,
    tail: usize,
}

impl<V> Entries<V> {
    fn unlink(&mut self, idx: usize) {
        let (prev, next) = match &self.slots[idx] {
            Some(entry) => (entry.prev, entry.next),
            None => return,
        };
        if prev != NO_INDEX {
            if let Some(p) = &mut self.slots[prev] {
                p.next = next;
            }
        } else {
            self.head = next;
        }
        if next != NO_INDEX {
            if let Some(n) = &mut self.slots[next] {
                n.prev = prev;
            }
        } else {
            self.tail = prev;
        }
    }

    fn push_front(&mut self, idx: usize) {
        let head = self.head;
        if let Some(entry) = &mut self.slots[idx] {
            entry.prev = NO_INDEX;
            entry.next = head;
        }
        if head != NO_INDEX {
            if let Some(h) = &mut self.slots[head] {
                h.prev = idx;
            }
        } else {
            self.tail = idx;
        }
        self.head = idx;
    }
}

impl<V> Cache<V> {
    fn new(capacity: usize) -> Self {
        let entries = Mutex::new(Entries {
            by_key: HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            head: NO_INDEX,
            tail: NO_INDEX,
        });
        Self { capacity, entries }
    }

    fn entries(&self) -> MutexGuard<'_, Entries<V>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns a cached entry without running `fun` on a miss.
    fn get_existing(&self, key: &str) -> Option<Arc<V>> {
        if self.capacity == 0 {
            return None;
        }
        let mut guard = self.entries();
        let idx = *guard.by_key.get(key)?;
        let value = guard.slots[idx].as_ref().map(|e| Arc::clone(&e.value))?;
        if guard.head != idx {
            guard.unlink(idx);
            guard.push_front(idx);
        }
        Some(value)
    }

    /// The entry of `key`, made by `fun` outside the lock if there is none.
    fn get(&self, key: &str, fun: impl FnOnce() -> V) -> Arc<V> {
        if self.capacity == 0 {
            return Arc::new(fun());
        }
        if let Some(value) = self.get_existing(key) {
            return value;
        }
        let value = Arc::new(fun());
        let mut entries = self.entries();
        if let Some(&idx) = entries.by_key.get(key)
            && let Some(entry) = &entries.slots[idx]
        {
            return Arc::clone(&entry.value);
        }
        if entries.by_key.len() >= self.capacity && entries.tail != NO_INDEX {
            let victim = entries.tail;
            entries.unlink(victim);
            if let Some(removed) = entries.slots[victim].take() {
                entries.by_key.remove(&removed.key);
            }
            entries.free.push(victim);
        }
        let key: Arc<str> = key.into();
        let entry = Entry {
            key: Arc::clone(&key),
            value: Arc::clone(&value),
            prev: NO_INDEX,
            next: NO_INDEX,
        };
        let idx = match entries.free.pop() {
            Some(free) => {
                entries.slots[free] = Some(entry);
                free
            }
            None => {
                entries.slots.push(Some(entry));
                entries.slots.len() - 1
            }
        };
        entries.push_front(idx);
        entries.by_key.insert(key, idx);
        value
    }
}

fn refuse_overrides(dialect: &Dialect) -> Result<(), SqlglotError> {
    match dialect.user {
        Some(_) => Err(SqlglotError::Value(
            "a dialect with overrides cannot be batched or cached".to_owned(),
        )),
        None => Ok(()),
    }
}

/// [`transpile`](crate::transpile) with settled dialects and options.
///
/// ```
/// use ferrosql_core::batch::Transpiler;
/// use ferrosql_core::dialects::Dialect;
///
/// let (read, write) = (Dialect::get_or_raise("tsql")?, Dialect::get_or_raise("postgres")?);
/// let cached = Transpiler::new(read, write, Default::default(), Default::default(), 100)?;
/// let found = cached.transpile("SELECT TOP 1 a FROM t");
/// assert_eq!(found.replay().as_deref(), Ok(&["SELECT a FROM t LIMIT 1".to_owned()][..]));
/// # Ok::<(), ferrosql_core::errors::SqlglotError>(())
/// ```
pub struct Transpiler {
    read: Dialect,
    write: Dialect,
    parser: ParserOptions,
    generator: GeneratorOptions,
    cache: Cache<Outcome<Vec<String>>>,
}

impl Transpiler {
    /// A `capacity` of 0 caches nothing.
    pub fn new(
        read: Dialect,
        write: Dialect,
        parser: ParserOptions,
        generator: GeneratorOptions,
        capacity: usize,
    ) -> Result<Self, SqlglotError> {
        refuse_overrides(&read)?;
        refuse_overrides(&write)?;
        Ok(Self {
            read,
            write,
            parser,
            generator,
            cache: Cache::new(capacity),
        })
    }

    pub fn get_cached(&self, sql: &str) -> Option<Arc<Outcome<Vec<String>>>> {
        self.cache.get_existing(sql)
    }

    pub fn transpile_uncached(&self, sql: &str) -> Outcome<Vec<String>> {
        if let Some(found) =
            crate::compact::transpile(sql, &self.read, &self.write, &self.parser, &self.generator)
        {
            return Outcome {
                result: Ok(vec![found]),
                logs: Vec::new(),
            };
        }
        Outcome::of(|| {
            self.read
                .transpile(sql, &self.write, self.parser, &self.generator)
        })
    }

    pub fn transpile(&self, sql: &str) -> Arc<Outcome<Vec<String>>> {
        self.cache.get(sql, || self.transpile_uncached(sql))
    }

    pub fn transpile_many<S: AsRef<str> + Sync>(
        &self,
        sqls: &[S],
        threads: usize,
    ) -> Vec<Arc<Outcome<Vec<String>>>> {
        parallel(sqls, threads, |sql| self.transpile(sql.as_ref()))
    }
}

/// Optimizes queries against one schema, with the default rules.
pub struct Optimizer {
    dialect: Dialect,
    /// Cloned for every query, so that none sees what another left behind.
    schema: MappingSchema,
    cache: Cache<Outcome<String>>,
}

impl Optimizer {
    /// A `capacity` of 0 caches nothing.
    pub fn new(
        dialect: Dialect,
        schema: MappingSchema,
        capacity: usize,
    ) -> Result<Self, SqlglotError> {
        refuse_overrides(&dialect)?;
        refuse_overrides(&schema.dialect)?;
        if schema.host.is_some() {
            return Err(SqlglotError::Value(
                "a schema with callbacks cannot be batched or cached".to_owned(),
            ));
        }
        Ok(Self {
            dialect,
            schema,
            cache: Cache::new(capacity),
        })
    }

    /// The optimized tree, which is not cached.
    pub fn tree(&self, sql: &str) -> Result<(Ast, NodeId), SqlglotError> {
        let (mut ast, root) = self.run(sql)?;
        // The rules leave more nodes behind than they keep, and callers hold the trees
        let root = ast.compact(root);
        Ok((ast, root))
    }

    fn run(&self, sql: &str) -> Result<(Ast, NodeId), SqlglotError> {
        let (mut ast, root) = self.dialect.parse_one(sql, ParserOptions::default())?;
        let mut schema = self.schema.clone();
        let root = optimize(
            &mut ast,
            root,
            &self.dialect,
            &mut schema,
            Options::default(),
        )?;
        Ok((ast, root))
    }

    pub fn get_cached(&self, sql: &str) -> Option<Arc<Outcome<String>>> {
        self.cache.get_existing(sql)
    }

    /// The optimized query, written in the dialect it was read in.
    pub fn optimize(&self, sql: &str) -> Arc<Outcome<String>> {
        self.cache.get(sql, || {
            Outcome::of(|| {
                let (mut ast, root) = self.run(sql)?;
                self.dialect
                    .generate_in_place(&mut ast, root, GeneratorOptions::default())
            })
        })
    }

    pub fn optimize_many<S: AsRef<str> + Sync>(
        &self,
        sqls: &[S],
        threads: usize,
    ) -> Vec<Arc<Outcome<String>>> {
        parallel(sqls, threads, |sql| self.optimize(sql.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_optimized_tree_holds_no_leftovers() -> Result<(), SqlglotError> {
        let dialect = Dialect::get_or_raise("duckdb")?;
        let optimizer = Optimizer::new(dialect.clone(), MappingSchema::empty(dialect)?, 0)?;
        let sql = "WITH c AS (SELECT 1 AS a) SELECT a FROM c WHERE 1 = 1 AND a > 1 + 2";
        let (mut ast, root) = optimizer.tree(sql)?;
        let kept = ast.node_count();
        ast.compact(root);
        assert_eq!(ast.node_count(), kept);
        assert!(kept < optimizer.run(sql)?.0.node_count());
        let options = GeneratorOptions::default();
        let written = optimizer
            .dialect
            .generate_in_place(&mut ast, root, options)?;
        assert_eq!(optimizer.optimize(sql).replay().as_ref(), Ok(&written));
        Ok(())
    }

    #[test]
    fn a_panic_leaves_no_log_behind_on_its_thread() {
        let caught = std::panic::catch_unwind(|| {
            Outcome::<()>::of(|| {
                log::log(Source::ParserWarning, "SELECT 'secret'");
                panic!("partway");
            })
        });
        assert!(caught.is_err());
        assert_eq!(log::take(), []);
    }

    #[test]
    fn the_least_recently_used_entry_goes_first() {
        let cache = Cache::new(2);
        let mut made = Vec::new();
        for key in ["a", "b", "a", "c", "a", "b"] {
            cache.get(key, || made.push(key));
        }
        assert_eq!(made, ["a", "b", "c", "b"]);

        let one = Cache::new(1);
        assert!(one.get_existing("a").is_none());
        assert_eq!(*one.get("a", || 1), 1);
        assert_eq!(*one.get_existing("a").unwrap(), 1);
        assert_eq!(*one.get("b", || 2), 2);
        assert!(one.get_existing("a").is_none());

        let zero = Cache::new(0);
        assert_eq!(*zero.get("a", || 1), 1);
        assert!(zero.get_existing("a").is_none());
    }

    #[test]
    fn parallel_arc_preserves_order_and_handles_reentrancy_and_panics() {
        let items: Arc<[usize]> = (0..128).collect();
        for threads in [0, 1, 2, 4] {
            let out = parallel_arc(Arc::clone(&items), threads, |&n| n * 3 + 1);
            let expected: Vec<_> = (0..128).map(|n| n * 3 + 1).collect();
            assert_eq!(out, expected);
        }

        // Nested call inside a pool worker must not deadlock.
        let nested = parallel_arc(Arc::from([1_usize, 2, 3, 4]), 0, |&n| {
            let inner = parallel_arc(Arc::from([n, n + 10]), 0, |&m| m * 2);
            inner.into_iter().sum::<usize>()
        });
        assert_eq!(nested, [24, 28, 32, 36]);

        // A panic unwinds to the caller and leaves the shared pool usable afterwards.
        let caught = std::panic::catch_unwind(|| {
            parallel_arc(Arc::from([0_usize, 1, 2, 3]), 0, |&n| {
                assert!(n != 2, "boom");
                n
            })
        });
        assert!(caught.is_err());
        assert_eq!(parallel_arc(Arc::from([1, 2, 3]), 0, |&n| n + 1), [2, 3, 4]);
    }
}
