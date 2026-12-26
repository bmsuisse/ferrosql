//! Parallel batches and opt-in result caches.
//!
//! A [`Transpiler`] or [`Optimizer`] fixes dialects, options and schema when it is built, so the
//! SQL text alone keys its cache: for other settings or another schema, build another one. Both
//! refuse dialects and schemas with overrides, whose answers may change between calls.

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use crate::ast::{Ast, NodeId};
use crate::compact::Compact;
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::generator::GeneratorOptions;
use crate::holes::{self, Span};
use crate::log::{self, Source};
use crate::optimizer::schema::MappingSchema;
use crate::optimizer::{Options, optimize};
use crate::parser::ParserOptions;
use crate::reuse::Reuse;

/// What one call returned and logged.
#[derive(Debug)]
pub struct Outcome<T> {
    result: Result<T, SqlglotError>,
    logs: Vec<(Source, String)>,
}

impl<T> Outcome<T> {
    /// Runs `fun`, keeping apart what it logs.
    pub fn of(fun: impl FnOnce() -> Result<T, SqlglotError>) -> Self {
        let earlier = log::take();
        let result = fun();
        let logs = log::take();
        replay(&earlier);
        Self { result, logs }
    }

    pub(crate) fn plain(result: T) -> Self {
        let (result, logs) = (Ok(result), Vec::new());
        Self { result, logs }
    }

    /// Whether it succeeded without logging.
    pub(crate) fn is_plain(&self) -> bool {
        self.result.is_ok() && self.logs.is_empty()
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
    let threads = match threads {
        0 => thread::available_parallelism().map_or(1, NonZeroUsize::get),
        given => given,
    };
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

/// The least recently used of at most `capacity` entries goes first.
struct Cache<V> {
    capacity: usize,
    entries: Mutex<Entries<V>>,
}

struct Entries<V> {
    by_key: HashMap<Arc<str>, (u64, Arc<V>)>,
    by_use: BTreeMap<u64, Arc<str>>,
    uses: u64,
}

impl<V> Cache<V> {
    fn new(capacity: usize) -> Self {
        let entries = Mutex::new(Entries {
            by_key: HashMap::new(),
            by_use: BTreeMap::new(),
            uses: 0,
        });
        Self { capacity, entries }
    }

    fn entries(&self) -> MutexGuard<'_, Entries<V>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The entry of `key`, made by `fun` outside the lock if there is none.
    fn get(&self, key: &str, fun: impl FnOnce() -> V) -> Arc<V> {
        if self.capacity == 0 {
            return Arc::new(fun());
        }
        {
            let mut guard = self.entries();
            let entries = &mut *guard;
            if let Some((used, value)) = entries.by_key.get_mut(key) {
                if let Some(key) = entries.by_use.remove(used) {
                    entries.uses += 1;
                    *used = entries.uses;
                    entries.by_use.insert(entries.uses, key);
                }
                return Arc::clone(value);
            }
        }
        let value = Arc::new(fun());
        let mut entries = self.entries();
        if !entries.by_key.contains_key(key) {
            if entries.by_key.len() >= self.capacity
                && let Some((_, oldest)) = entries.by_use.pop_first()
            {
                entries.by_key.remove(&oldest);
            }
            entries.uses += 1;
            let (used, key): (u64, Arc<str>) = (entries.uses, key.into());
            entries.by_use.insert(used, Arc::clone(&key));
            entries.by_key.insert(key, (used, Arc::clone(&value)));
        }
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
    reuse: Option<Reuse>,
    compact: Option<Compact>,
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
            reuse: None,
            compact: None,
        })
    }

    /// Reuses answers across queries that differ only in literals that do not matter, for
    /// `shapes` kinds of query; see [`crate::reuse`]. Replaces the cache.
    pub fn reusing(mut self, shapes: usize) -> Self {
        // Athena picks another parser per statement
        let athena = self.read.data.name == "athena" || self.write.data.name == "athena";
        self.reuse = (!athena).then(|| Reuse::new(shapes, self.generator.pretty));
        self
    }

    /// Answers ordinary queries through [`Compact`], which takes about 0.1 s to set up. Has no
    /// effect with options or dialects it does not know.
    pub fn compact(mut self) -> Self {
        let settled = self.parser == ParserOptions::default()
            && self.generator == GeneratorOptions::default();
        self.compact = settled
            .then(|| Compact::new(&self.read, &self.write))
            .flatten();
        self
    }

    fn run(&self, sql: &str, holes: &[Span]) -> Outcome<Vec<String>> {
        if let (Some(compact), []) = (&self.compact, holes)
            && let Some(found) = compact.transpile(sql)
        {
            return Outcome::plain(vec![found]);
        }
        Outcome::of(|| {
            let (mut ast, statements) = match holes {
                [] => self.read.parse(sql, self.parser)?,
                _ => self.read.parse_with_holes(sql, self.parser, holes)?,
            };
            let mut write = || {
                self.write
                    .generate_all(&mut ast, &statements, &self.generator)
            };
            match holes {
                [] => write(),
                _ => holes::writing(write),
            }
        })
    }

    pub fn transpile(&self, sql: &str) -> Arc<Outcome<Vec<String>>> {
        match &self.reuse {
            Some(reuse) => reuse.get(sql, &|sql, holes| self.run(sql, holes)),
            None => self.cache.get(sql, || self.run(sql, &[])),
        }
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
    schema: Mutex<MappingSchema>,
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
            schema: Mutex::new(schema),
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
        // The guard is a temporary: it must not live while the query is optimized
        let mut schema = self
            .schema
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let root = optimize(
            &mut ast,
            root,
            &self.dialect,
            &mut schema,
            Options::default(),
        )?;
        Ok((ast, root))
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
    fn the_least_recently_used_entry_goes_first() {
        let cache = Cache::new(2);
        let mut made = Vec::new();
        for key in ["a", "b", "a", "c", "a", "b"] {
            cache.get(key, || made.push(key));
        }
        assert_eq!(made, ["a", "b", "c", "b"]);
    }
}
