//! Parallel batches and opt-in result caches.
//!
//! A [`Transpiler`] or [`Optimizer`] fixes dialects, options and schema when it is built, so the
//! SQL text alone keys its cache: for other settings or another schema, build another one. Both
//! refuse dialects and schemas with overrides, whose answers may change between calls.

use std::cell::Cell;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use crate::ast::{Ast, NodeId};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::generator::GeneratorOptions;
use crate::log::{self, Source};
use crate::optimizer::schema::MappingSchema;
use crate::optimizer::{Options, optimize};
use crate::parser::ParserOptions;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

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

    /// As [`Outcome::replay`], returning a reference without replaying into thread-local logs.
    pub fn result(&self) -> &Result<T, SqlglotError> {
        &self.result
    }

    /// Whether running this call recorded any log messages.
    pub fn has_logs(&self) -> bool {
        !self.logs.is_empty()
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

/// A reusable pool of 8 MB-stack worker threads supporting concurrent callers without a wave barrier.
struct WorkPool {
    pid: u32,
    workers: AtomicUsize,
    state: Mutex<PoolState>,
    wake: Condvar,
}

type JobFn = Arc<dyn Fn() + Send + Sync>;

struct PoolState {
    queue: std::collections::VecDeque<JobFn>,
    idle: usize,
}

impl WorkPool {
    /// Enqueues `extra` worker tasks so idle threads help concurrently with the calling thread.
    fn submit(&self, extra: usize, job: JobFn) {
        if extra == 0 {
            return;
        }
        let mut guard = lock(&self.state);
        for _ in 0..extra {
            guard.queue.push_back(Arc::clone(&job));
        }
        let wake = extra.min(guard.idle);
        drop(guard);
        if wake >= self.workers.load(Ordering::Acquire).saturating_sub(1) && wake > 1 {
            self.wake.notify_all();
        } else {
            for _ in 0..wake {
                self.wake.notify_one();
            }
        }
    }
}

fn run_in_pool(job: JobFn) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _in_pool = InPool::enter();
        job();
    }));
}

fn shared_pool(threads: usize) -> Option<Arc<WorkPool>> {
    static POOL: Mutex<Option<Arc<WorkPool>>> = Mutex::new(None);
    let pid = std::process::id();
    let mut slot = lock(&POOL);
    if let Some(pool) = slot.as_ref().filter(|p| p.pid == pid) {
        return Some(Arc::clone(pool));
    }
    if threads <= 1 {
        return None;
    }
    let pool = Arc::new(WorkPool {
        pid,
        workers: AtomicUsize::new(1),
        state: Mutex::new(PoolState {
            queue: std::collections::VecDeque::new(),
            idle: 0,
        }),
        wake: Condvar::new(),
    });
    let mut spawned = 0usize;
    for _ in 1..threads {
        let worker = Arc::clone(&pool);
        let res = thread::Builder::new().stack_size(8 << 20).spawn(move || {
            loop {
                let job = {
                    let mut guard = lock(&worker.state);
                    loop {
                        if let Some(job) = guard.queue.pop_front() {
                            break job;
                        }
                        guard.idle += 1;
                        guard = worker
                            .wake
                            .wait(guard)
                            .unwrap_or_else(PoisonError::into_inner);
                        guard.idle = guard.idle.saturating_sub(1);
                    }
                };
                run_in_pool(job);
            }
        });
        if res.is_ok() {
            spawned += 1;
        } else {
            break;
        }
    }
    if spawned == 0 {
        *slot = None;
        None
    } else {
        pool.workers.store(spawned + 1, Ordering::Release);
        *slot = Some(Arc::clone(&pool));
        Some(pool)
    }
}

const MAX_THREADS: usize = 64;

fn default_threads(threads: usize) -> usize {
    let cpus = thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let cap = cpus.saturating_mul(2).clamp(1, MAX_THREADS);
    if threads == 0 { cpus } else { threads }.min(cap)
}

type Chunks<R> = Vec<(usize, Vec<R>)>;

fn run_chunks<T, R>(
    items: &[T],
    next: &AtomicUsize,
    size: usize,
    local: &mut Chunks<R>,
    fun: &impl Fn(&T) -> R,
) {
    loop {
        let at = next.fetch_add(size, Ordering::Relaxed);
        let Some(rest) = items.get(at..) else {
            return;
        };
        let chunk = &rest[..size.min(rest.len())];
        local.push((at, chunk.iter().map(fun).collect()));
    }
}

fn flatten_chunks<R>(mut done: Chunks<R>) -> Vec<R> {
    done.sort_unstable_by_key(|(at, _)| *at);
    done.into_iter().flat_map(|(_, chunk)| chunk).collect()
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
        run_chunks(items, &next, size, &mut done, &fun);
        done
    };
    let done = thread::scope(|scope| {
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
    flatten_chunks(done)
}

struct Done<R> {
    rem: usize,
    results: Chunks<R>,
    panic: Option<Box<dyn std::any::Any + Send>>,
}

struct Batch<T, R, F> {
    items: Arc<[T]>,
    next: AtomicUsize,
    fun: F,
    done: Mutex<Done<R>>,
    cvar: Condvar,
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
    let active = workers.min(pool.workers.load(Ordering::Acquire));
    let size = (count / active.saturating_mul(4)).clamp(4, 256);
    let batch = Arc::new(Batch {
        items,
        next: AtomicUsize::new(0),
        fun,
        done: Mutex::new(Done {
            rem: active,
            results: Vec::new(),
            panic: None,
        }),
        cvar: Condvar::new(),
    });
    let job: JobFn = {
        let batch = Arc::clone(&batch);
        Arc::new(move || {
            let mut local = Vec::new();
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_chunks(&batch.items, &batch.next, size, &mut local, &batch.fun);
            }));
            if caught.is_err() {
                // Stop other workers from pulling more chunks before locking `batch.done`.
                batch.next.store(count, Ordering::Relaxed);
            }
            let finished = {
                let mut done = lock(&batch.done);
                if let Err(panic) = caught
                    && done.panic.is_none()
                {
                    done.panic = Some(panic);
                }
                if !local.is_empty() {
                    done.results.extend(local);
                }
                done.rem = done.rem.saturating_sub(1);
                done.rem == 0
            };
            if finished {
                batch.cvar.notify_all();
            }
        })
    };
    pool.submit(active.saturating_sub(1), Arc::clone(&job));
    // Caller executes its own share, then helps drain queued work if other workers are busy.
    run_in_pool(job);
    loop {
        let mut state = lock(&batch.done);
        if state.rem == 0 {
            if let Some(panic) = state.panic.take() {
                drop(state);
                std::panic::resume_unwind(panic);
            }
            return flatten_chunks(std::mem::take(&mut state.results));
        }
        if batch.next.load(Ordering::Relaxed) >= count {
            drop(state);
            if let Some(other) = lock(&pool.state).queue.pop_front() {
                run_in_pool(other);
                continue;
            }
            state = lock(&batch.done);
            if state.rem == 0 {
                continue;
            }
        }
        drop(
            batch
                .cvar
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

const CACHE_SHARDS: usize = 16;
const _: () = assert!(CACHE_SHARDS.is_power_of_two());

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

fn fx_step(mut hash: u64, bytes: &[u8]) -> u64 {
    let (chunks, rem) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        hash = (hash.rotate_left(5) ^ u64::from_le_bytes(chunk)).wrapping_mul(FX_K);
    }
    if !rem.is_empty() {
        let mut tail = [0_u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        hash = (hash.rotate_left(5) ^ u64::from_le_bytes(tail)).wrapping_mul(FX_K);
    }
    hash
}

#[derive(Clone, Copy)]
struct SeededFx(u64);

struct SeededFxHasher(u64);

impl BuildHasher for SeededFx {
    type Hasher = SeededFxHasher;

    fn build_hasher(&self) -> Self::Hasher {
        SeededFxHasher(self.0)
    }
}

impl Hasher for SeededFxHasher {
    fn write(&mut self, bytes: &[u8]) {
        self.0 = fx_step(self.0, bytes);
    }

    fn write_u8(&mut self, byte: u8) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(byte)).wrapping_mul(FX_K);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// The least recently used of at most `capacity` entries goes first. Sharded for concurrent reads
/// with a soft byte budget per shard.
struct Cache<V> {
    seed: u64,
    shards: Vec<Shard<V>>,
}

struct Shard<V> {
    capacity: usize,
    max_bytes: usize,
    entries: Mutex<Entries<V>>,
}

struct Entry<V> {
    key: Arc<str>,
    value: Arc<V>,
    bytes: usize,
    prev: usize,
    next: usize,
}

const NO_INDEX: usize = usize::MAX;

struct Entries<V> {
    by_key: HashMap<Arc<str>, usize, SeededFx>,
    slots: Vec<Option<Entry<V>>>,
    free: Vec<usize>,
    bytes: usize,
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

    fn evict_one(&mut self) -> bool {
        if self.tail == NO_INDEX {
            return false;
        }
        let victim = self.tail;
        self.unlink(victim);
        if let Some(removed) = self.slots[victim].take() {
            self.bytes = self.bytes.saturating_sub(removed.bytes);
            self.by_key.remove(&removed.key);
        }
        self.free.push(victim);
        true
    }
}

impl<V> Shard<V> {
    /// Returns a cached entry, skipping a contended shard lock when `blocking` is `false`.
    fn lookup(&self, key: &str, blocking: bool) -> Option<Arc<V>> {
        if self.capacity == 0 {
            return None;
        }
        let mut guard = if blocking {
            lock(&self.entries)
        } else {
            self.entries.try_lock().ok()?
        };
        let idx = *guard.by_key.get(key)?;
        let value = guard.slots[idx].as_ref().map(|e| Arc::clone(&e.value))?;
        if guard.head != idx {
            guard.unlink(idx);
            guard.push_front(idx);
        }
        Some(value)
    }
}

impl<V> Cache<V> {
    fn new(capacity: usize) -> Self {
        let seed = RandomState::new().hash_one(0_u64);
        let shard_count = if capacity >= CACHE_SHARDS * 2 {
            CACHE_SHARDS
        } else {
            1
        };
        let mut shards = Vec::with_capacity(shard_count);
        for i in 0..shard_count {
            let cap = capacity / shard_count + usize::from(i < capacity % shard_count);
            let max_bytes = cap.saturating_mul(4096).max(64 * 1024);
            shards.push(Shard {
                capacity: cap,
                max_bytes,
                entries: Mutex::new(Entries {
                    by_key: HashMap::with_hasher(SeededFx(seed)),
                    slots: Vec::new(),
                    free: Vec::new(),
                    bytes: 0,
                    head: NO_INDEX,
                    tail: NO_INDEX,
                }),
            });
        }
        Self { seed, shards }
    }

    fn shard(&self, key: &str) -> &Shard<V> {
        if self.shards.len() == 1 {
            &self.shards[0]
        } else {
            // Multiplication carries upward; take the high bits after one more mix so sequential
            // suffixes like `"SELECT 1".."SELECT 9"` spread across shards.
            let hash = fx_step(self.seed, key.as_bytes())
                .rotate_left(5)
                .wrapping_mul(FX_K);
            &self.shards[(hash >> (u64::BITS - CACHE_SHARDS.trailing_zeros())) as usize]
        }
    }

    /// Returns a cached entry without running `fun` on a miss.
    fn lookup(&self, key: &str, blocking: bool) -> Option<Arc<V>> {
        self.shard(key).lookup(key, blocking)
    }

    /// The entry of `key`, made by `fun` outside the lock if there is none.
    fn get(&self, key: &str, fun: impl FnOnce() -> V) -> Arc<V> {
        let shard = self.shard(key);
        if shard.capacity == 0 {
            return Arc::new(fun());
        }
        if let Some(value) = shard.lookup(key, true) {
            return value;
        }
        let value = Arc::new(fun());
        let entry_bytes = key.len();
        if entry_bytes > shard.max_bytes {
            return value;
        }
        let mut entries = lock(&shard.entries);
        if let Some(&idx) = entries.by_key.get(key)
            && let Some(entry) = &entries.slots[idx]
        {
            return Arc::clone(&entry.value);
        }
        while (entries.by_key.len() >= shard.capacity
            || entries.bytes.saturating_add(entry_bytes) > shard.max_bytes)
            && entries.evict_one()
        {}
        let key: Arc<str> = key.into();
        let entry = Entry {
            key: Arc::clone(&key),
            value: Arc::clone(&value),
            bytes: entry_bytes,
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
        entries.bytes = entries.bytes.saturating_add(entry_bytes);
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
        self.cache.lookup(sql, true)
    }

    pub fn try_get_cached(&self, sql: &str) -> Option<Arc<Outcome<Vec<String>>>> {
        self.cache.lookup(sql, false)
    }

    pub fn transpile_uncached(&self, sql: &str) -> Outcome<Vec<String>> {
        // `Dialect::transpile` takes the compact way itself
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
        self.cache.lookup(sql, true)
    }

    pub fn try_get_cached(&self, sql: &str) -> Option<Arc<Outcome<String>>> {
        self.cache.lookup(sql, false)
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
        assert!(one.lookup("a", true).is_none());
        assert_eq!(*one.get("a", || 1), 1);
        assert_eq!(*one.lookup("a", true).unwrap(), 1);
        assert_eq!(*one.get("b", || 2), 2);
        assert!(one.lookup("a", true).is_none());

        let zero = Cache::new(0);
        assert_eq!(*zero.get("a", || 1), 1);
        assert!(zero.lookup("a", true).is_none());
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

    #[test]
    fn concurrent_parallel_arc_callers_do_not_starve_or_serialize() {
        let ready = Arc::new((Mutex::new(0_usize), Condvar::new()));
        let mut handles = Vec::new();
        for group in 0..2 {
            let ready = Arc::clone(&ready);
            handles.push(std::thread::spawn(move || {
                let items: Arc<[usize]> = (0..4).map(|i| group * 10 + i).collect();
                parallel_arc(items, 2, move |&n| {
                    if n % 10 == 0 {
                        let (mutex, cvar) = &*ready;
                        let mut count = lock(mutex);
                        *count += 1;
                        if *count >= 2 {
                            cvar.notify_all();
                        } else {
                            let waited = cvar
                                .wait_timeout(count, std::time::Duration::from_secs(5))
                                .unwrap_or_else(PoisonError::into_inner);
                            assert!(!waited.1.timed_out(), "concurrent callers serialized");
                        }
                    }
                    n * 2
                })
            }));
        }
        let mut results: Vec<Vec<usize>> = handles
            .into_iter()
            .map(|h| h.join().expect("thread panicked"))
            .collect();
        results.sort();
        assert_eq!(results, vec![vec![0, 2, 4, 6], vec![20, 22, 24, 26]]);
    }

    #[test]
    fn sharded_cache_handles_concurrent_access_and_byte_cap() {
        let cache: Arc<Cache<String>> = Arc::new(Cache::new(64));
        let handles: Vec<_> = (0..4)
            .map(|t| {
                let cache = Arc::clone(&cache);
                std::thread::spawn(move || {
                    for i in 0..50 {
                        let key = format!("k_{t}_{i}");
                        let val = cache.get(&key, || format!("v_{t}_{i}"));
                        assert_eq!(*val, format!("v_{t}_{i}"));
                        let _ = cache.lookup(&key, false);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("cache thread panicked");
        }
        // Soft byte cap (tracked by SQL key length) should prevent unbounded retention of huge keys.
        let pad = "x".repeat(32 * 1024);
        let capped: Cache<usize> = Cache::new(64);
        let keys: Vec<String> = (0..32).map(|i| format!("big_{i}_{pad}")).collect();
        for (i, key) in keys.iter().enumerate() {
            let _ = capped.get(key, move || i);
        }
        let kept = keys
            .iter()
            .filter(|key| capped.lookup(key, true).is_some())
            .count();
        assert!(kept < 32, "expected byte cap to evict entries, kept {kept}");
    }

    #[test]
    fn sharded_cache_distributes_sequential_queries() {
        let cache: Cache<usize> = Cache::new(64);
        let mut shards: Vec<*const Shard<usize>> = (1..=32)
            .map(|i| std::ptr::from_ref(cache.shard(&format!("SELECT {i}"))))
            .collect();
        shards.sort_unstable();
        shards.dedup();
        assert!(
            shards.len() >= 6,
            "expected sequential keys across at least 6 shards, got {}",
            shards.len()
        );
    }
}
