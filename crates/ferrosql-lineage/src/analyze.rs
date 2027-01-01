use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::Instant;

use ferrosql::ast::{Ast, Kind, NodeId, nodes};
use ferrosql::check::{Diagnostic, DiagnosticKind, check as run_check};
use ferrosql::dialects::Dialect;
use ferrosql::parser::ParserOptions;
use ferrosql::partial_lineage::{OutputColumn, TableSchema, partial_lineage_of, select_of_pivots};
use ferrosql::tokens::TokenType;
use serde::Serialize;

use crate::mcp::truncate_utf8;
use crate::meta::{self, MetaValue};
use crate::notebook::{self, NotebookPlace};
use crate::shapes::{Shape, shapes};
use crate::usage::{FileUsage, cte_of};
use crate::writes::{self, Effect, is_system_table, same_table, same_write_target, table_name};

#[derive(Clone, Serialize)]
pub struct ColumnSource {
    pub table: String,
    pub column: String,
}

#[derive(Clone, Serialize)]
pub struct ColumnInfo {
    pub name: String,
    pub sources: Vec<ColumnSource>,
    pub unresolved: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct TableInfo {
    pub id: String,
    pub layer: String,
    pub file: Option<String>,
    pub error: Option<String>,
    pub columns: Vec<ColumnInfo>,
    pub meta: BTreeMap<String, MetaValue>,
}

#[derive(Clone, Serialize)]
pub struct TableSummary {
    pub id: String,
    pub layer: String,
    pub columns: usize,
    pub unresolved: usize,
    pub error: Option<String>,
    pub meta: BTreeMap<String, MetaValue>,
}

#[derive(Clone, Serialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
}

#[derive(Serialize)]
pub struct Neighborhood {
    pub tables: Vec<TableInfo>,
    pub edges: Vec<Edge>,
}

pub(crate) type TraceCacheEntry = Arc<Result<Option<crate::trace::FileTrace>, String>>;
pub(crate) type RevColumns = HashMap<(String, String), Vec<(String, String)>>;

/// Tables as `check` knows them.
#[derive(Default)]
pub(crate) struct Known {
    /// The columns, by the lower-case dotted name as written.
    pub(crate) tables: HashMap<String, TableSchema>,
    /// The last part of every name which exists, however it is qualified.
    pub(crate) last: HashSet<String>,
}

impl Known {
    pub(crate) fn add(&mut self, name: &str, schema: Option<TableSchema>) {
        self.last.insert(last_part(name).to_owned());
        if let Some(schema) = schema {
            self.tables.insert(name.to_owned(), schema);
        }
    }
}

pub(crate) fn last_part(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

struct CheckIndex {
    names: Vec<String>,
    known: Known,
}

pub const DEFAULT_DIALECT: &str = "databricks";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Coverage {
    pub parse_errors: usize,
    pub write_gaps: usize,
    pub hook_files: usize,
    /// Referenced names which may be the table of a file, so the two are not linked.
    pub ambiguous_names: usize,
    /// Places of notebooks which may read a table that is not seen.
    pub notebook_gaps: usize,
    /// Notebooks which could not be read at all.
    pub notebooks_not_read: usize,
    /// Notebooks which are read, and build SQL at run time or use `spark` in a way not followed.
    pub notebooks_unresolved: usize,
    pub complete: bool,
}

pub struct LineageGraph {
    dialect: String,
    tables: BTreeMap<String, TableInfo>,
    files: HashMap<String, (String, PathBuf)>,
    upstream: HashMap<String, Vec<String>>,
    downstream: HashMap<String, Vec<String>>,
    mentions: HashMap<String, BTreeSet<String>>,
    mentions_by_last: HashMap<String, Vec<String>>,
    write_gaps: HashMap<String, String>,
    /// The words of each pre and post run file.
    hook_words: Vec<(String, Vec<String>)>,
    hook_files: Vec<String>,
    hook_file_count: usize,
    hooks_by_last: HashMap<String, Vec<usize>>,
    /// Table, file, and why the file is not analyzed.
    error_tables: Vec<(String, Option<String>, String)>,
    /// A referenced name, and the ids of the files whose table it may be.
    ambiguous: Vec<(String, Vec<String>)>,
    /// The files which only create functions: they define no table.
    functions: HashSet<String>,
    /// A table, and the files which name it in another statement than the one which defines
    /// their table.
    named: HashMap<String, BTreeSet<String>>,
    /// A table, and the places of notebooks which name it; with a reason if they may mean another.
    notebook_reads: HashMap<String, Vec<NotebookPlace>>,
    notebook_gaps: Vec<NotebookPlace>,
    /// A table, and the files whose functions read it.
    function_readers: HashMap<String, BTreeSet<String>>,
    /// A file whose functions read or may read, and the files which call them.
    callers: HashMap<String, Vec<String>>,
    pub(crate) usage: Mutex<HashMap<String, Arc<FileUsage>>>,
    pub(crate) trace_cache: Mutex<HashMap<String, TraceCacheEntry>>,
    sql_cache: OnceLock<Vec<crate::index::CachedSqlFile>>,
    rev_columns: OnceLock<RevColumns>,
    summary_cache: OnceLock<crate::index::CodebaseSummary>,
    check_index: OnceLock<CheckIndex>,
    /// What the statements of all files say about the columns of each table they name.
    shapes: BTreeMap<String, Shape>,
    /// The tables whose defining statement does not prove their columns, for `check`.
    open: HashSet<String>,
    extra_columns: meta::ExtraColumns,
}

pub struct Summary {
    pub files: usize,
    pub tables: usize,
    pub columns: usize,
    pub unresolved: usize,
    pub errors: usize,
    pub seconds: f64,
}

struct SqlFile {
    id: String,
    layer: String,
    rel_path: String,
    abs_path: PathBuf,
}

impl SqlFile {
    /// The table the file defines: its columns, or why there are none.
    fn table(
        &self,
        found: Result<Vec<ColumnInfo>, String>,
        meta: BTreeMap<String, MetaValue>,
    ) -> TableInfo {
        let (columns, error) = match found {
            Ok(columns) => (columns, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        TableInfo {
            id: self.id.clone(),
            layer: self.layer.clone(),
            file: Some(self.rel_path.clone()),
            error,
            columns,
            meta,
        }
    }
}

#[derive(Clone)]
pub(crate) struct RawRead {
    pub(crate) catalog: Option<String>,
    pub(crate) db: Option<String>,
    pub(crate) table: String,
    pub(crate) cte: bool,
}

impl RawRead {
    pub(crate) fn resolve(&self, has_file: impl Fn(&str) -> bool) -> String {
        resolve_table_id(
            self.catalog.as_deref(),
            self.db.as_deref(),
            &self.table,
            has_file,
        )
    }
}

struct ParsedBody {
    ast: Ast,
    stmt: NodeId,
    reads: Vec<RawRead>,
    star_except: Option<BTreeSet<String>>,
    /// The tables any statement of the file names, for `used_by`.
    mentions: Vec<RawRead>,
    /// Why the columns of `stmt` are not all the file says about the table.
    note: Option<String>,
}

enum Body {
    Query(ParsedBody),
    /// A file which only creates functions: it defines no table.
    Functions,
    /// An empty or comment-only SQL file: skipped without error.
    Empty,
}

/// The functions a file creates, and what their bodies show.
#[derive(Default)]
struct Functions {
    names: Vec<String>,
    reads: Vec<RawRead>,
    /// Why a body was not read, so it may read anything.
    unseen: Option<&'static str>,
    /// The file does nothing else.
    only: bool,
}

struct ParsedFile {
    base_name: Option<String>,
    meta: BTreeMap<String, MetaValue>,
    /// The tables the statements write, and whether the statement is the defining one.
    writes: Vec<(String, bool)>,
    /// The tables any statement creates, temporary or not.
    created: Vec<String>,
    functions: Functions,
    shapes: BTreeMap<String, Shape>,
    body: Result<Body, String>,
}

impl ParsedFile {
    fn error(err: String) -> Self {
        Self {
            base_name: None,
            meta: BTreeMap::new(),
            writes: Vec::new(),
            created: Vec::new(),
            functions: Functions::default(),
            shapes: BTreeMap::new(),
            body: Err(err),
        }
    }
}

impl LineageGraph {
    /// `given`, or the folder's dialect when it is missing or blank.
    pub(crate) fn dialect_or<'a>(&'a self, given: Option<&'a str>) -> &'a str {
        given
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.dialect())
    }

    pub fn dialect(&self) -> &str {
        &self.dialect
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn coverage(&self) -> Coverage {
        let parse_errors = self.error_tables.len();
        let write_gaps = self.write_gaps.len();
        let hook_files = self.hook_file_count;
        let ambiguous_names = self.ambiguous.len();
        let notebook_gaps = self.notebook_gaps.len();
        let gaps = parse_errors + write_gaps + hook_files + ambiguous_names + notebook_gaps;
        let notebooks = |read: bool| {
            let found = self.notebook_gaps.iter();
            let found = found.filter(|gap| gap.cell.is_some() == read);
            found.map(|gap| &gap.file).collect::<HashSet<_>>().len()
        };
        Coverage {
            parse_errors,
            write_gaps,
            hook_files,
            ambiguous_names,
            notebook_gaps,
            notebooks_not_read: notebooks(false),
            notebooks_unresolved: notebooks(true),
            complete: gaps == 0,
        }
    }

    pub fn summaries(&self) -> Vec<TableSummary> {
        self.tables
            .values()
            .map(|t| TableSummary {
                id: t.id.clone(),
                layer: t.layer.clone(),
                columns: t.columns.len(),
                unresolved: t
                    .columns
                    .iter()
                    .filter(|c| !c.unresolved.is_empty())
                    .count(),
                error: t.error.clone(),
                meta: t.meta.clone(),
            })
            .collect()
    }

    /// (source, consumer) table ids, sorted.
    pub fn edges(&self) -> Vec<(&str, &str)> {
        let mut edges: Vec<(&str, &str)> = self
            .upstream
            .iter()
            .flat_map(|(to, from)| from.iter().map(move |f| (f.as_str(), to.as_str())))
            .collect();
        edges.sort_unstable();
        edges.dedup();
        edges
    }

    pub fn sql_file(&self, id: &str) -> Option<(&str, &Path)> {
        self.files
            .get(id)
            .map(|(rel, abs)| (rel.as_str(), abs.as_path()))
    }

    pub(crate) fn table(&self, id: &str) -> Option<&TableInfo> {
        self.tables.get(id)
    }

    pub(crate) fn tables(&self) -> &BTreeMap<String, TableInfo> {
        &self.tables
    }

    pub(crate) fn has_file(&self, id: &str) -> bool {
        self.files.contains_key(id)
    }

    pub(crate) fn direct_downstream(&self, id: &str) -> &[String] {
        self.downstream.get(id).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn write_gap(&self, id: &str) -> Option<&String> {
        self.write_gaps.get(id)
    }

    pub(crate) fn write_gaps(&self) -> &HashMap<String, String> {
        &self.write_gaps
    }

    pub(crate) fn hook_files(&self) -> &[String] {
        &self.hook_files
    }

    /// The pre and post run files which may name the table.
    pub(crate) fn hooks_naming<'a>(&'a self, id: &'a str) -> Vec<&'a String> {
        let last = last_part(id).to_ascii_lowercase();
        let Some(indices) = self.hooks_by_last.get(&last) else {
            return Vec::new();
        };
        indices
            .iter()
            .filter_map(|&idx| {
                let (file, words) = &self.hook_words[idx];
                words
                    .iter()
                    .any(|w| {
                        same_table(w, id)
                            && (w.eq_ignore_ascii_case(id)
                                || (!is_system_table(w) && !is_system_table(id)))
                    })
                    .then_some(file)
            })
            .collect()
    }

    /// The files which name a table that may be `id` under another name.
    pub(crate) fn mentioned_as_other(&self, id: &str) -> Vec<(&String, &String)> {
        let last = last_part(id).to_ascii_lowercase();
        let Some(candidates) = self.mentions_by_last.get(&last) else {
            return Vec::new();
        };
        let mut found: Vec<(&String, &String)> = candidates
            .iter()
            .filter(|name| {
                name.as_str() != id
                    && same_table(name, id)
                    && !is_system_table(name)
                    && !is_system_table(id)
            })
            .flat_map(|name| {
                self.mentions
                    .get(name)
                    .into_iter()
                    .flatten()
                    .map(move |f| (f, name))
            })
            .collect();
        found.sort();
        found
    }

    pub(crate) fn error_tables(&self) -> &[(String, Option<String>, String)] {
        &self.error_tables
    }

    pub(crate) fn ambiguous(&self) -> &[(String, Vec<String>)] {
        &self.ambiguous
    }

    pub(crate) fn is_function_file(&self, id: &str) -> bool {
        self.functions.contains(id)
    }

    pub(crate) fn named_by(&self, table: &str) -> impl Iterator<Item = &String> {
        self.named.get(table).into_iter().flatten()
    }

    pub(crate) fn notebooks_reading(&self, table: &str) -> &[NotebookPlace] {
        self.notebook_reads.get(table).map_or(&[], Vec::as_slice)
    }

    pub fn notebook_gaps(&self) -> &[NotebookPlace] {
        &self.notebook_gaps
    }

    pub(crate) fn function_readers(&self, table: &str) -> impl Iterator<Item = &String> {
        self.function_readers.get(table).into_iter().flatten()
    }

    pub(crate) fn callers(&self, function_file: &str) -> &[String] {
        self.callers.get(function_file).map_or(&[], Vec::as_slice)
    }

    /// The files with a statement which names the table.
    pub(crate) fn mentioned_by(&self, id: &str) -> impl Iterator<Item = &String> {
        self.mentions.get(id).into_iter().flatten()
    }

    pub(crate) fn rev_columns(&self) -> &RevColumns {
        self.rev_columns.get_or_init(|| {
            let mut rev: RevColumns = HashMap::with_capacity(self.tables.len().saturating_mul(16));
            for t in self.tables.values() {
                for c in &t.columns {
                    for src in &c.sources {
                        let col_key = if src.column.is_ascii()
                            && !src.column.bytes().any(|b| b.is_ascii_uppercase())
                        {
                            src.column.clone()
                        } else {
                            src.column.to_lowercase()
                        };
                        let entry = rev.entry((src.table.clone(), col_key)).or_default();
                        let item = (t.id.clone(), c.name.clone());
                        if !entry.contains(&item) {
                            entry.push(item);
                        }
                    }
                }
            }
            for targets in rev.values_mut() {
                if targets.len() > 1 {
                    targets.sort_unstable();
                }
            }
            rev
        })
    }

    pub fn check_sql(&self, sql: &str, dialect: &Dialect) -> Vec<Diagnostic> {
        self.check_sql_in(sql, dialect, &Known::default())
    }

    /// [`Self::check_sql`] in a script, whose statements make or change the tables `local`.
    ///
    /// A table's columns are those of the name as written: `orders` says nothing about
    /// `staging.orders`, though both exist where one of them does.
    pub(crate) fn check_sql_in(
        &self,
        sql: &str,
        dialect: &Dialect,
        local: &Known,
    ) -> Vec<Diagnostic> {
        let index = self.check_index.get_or_init(|| {
            let schemas = self.check_schemas();
            let mut known = Known::default();
            let names = schemas.iter().map(|(n, _)| n.clone()).collect();
            for (name, schema) in schemas {
                known.add(&name, Some(schema));
            }
            CheckIndex { names, known }
        });
        let mut diagnostics = run_check(sql, dialect, &index.names, |catalog, db, name| {
            let parts = [catalog, db, Some(name)];
            let written = parts.into_iter().flatten().collect::<Vec<_>>().join(".");
            let written = written.to_lowercase();
            let other = index.known.tables.get(&written);
            if let Some(mut schema) = local.tables.get(&written).cloned() {
                // another file may have added columns to what the script declares
                if let Some(other) = other.filter(|_| schema.complete) {
                    let added: Vec<_> = other
                        .columns
                        .iter()
                        .filter(|(name, _)| !schema.columns.iter().any(|(c, _)| c == name))
                        .cloned()
                        .collect();
                    schema.columns.extend(added);
                }
                return Some(schema);
            }
            other.cloned().or_else(|| {
                let last = name.to_lowercase();
                let exists = local.last.contains(&last) || index.known.last.contains(&last);
                exists.then(TableSchema::default)
            })
        });
        // Match CLI `ferrosql check --names` on `__*` framework columns when no explicit
        // `[_columns]` override is configured in `lineage.meta.*`.
        if self.extra_columns.is_empty() {
            diagnostics.retain(|d| {
                if d.kind != DiagnosticKind::UnknownColumn {
                    return true;
                }
                let written = sql.get(d.span.clone()).unwrap_or_default();
                !written.trim_matches(['`', '"', '[', ']']).starts_with("__")
            });
        }
        diagnostics
    }

    /// [`Self::schemas`] with only the columns which are certain: those a `CREATE` declares or
    /// gets from a query, or a file of one query without one.
    pub(crate) fn check_schemas(&self) -> Vec<(String, TableSchema)> {
        let mut tables: BTreeMap<String, TableSchema> = BTreeMap::new();
        let mut suffixed = Vec::new();
        for (id, schema) in self.schemas() {
            // `name (path)`: several files make a table of this name
            if let Some((name, _)) = id.split_once(" (") {
                suffixed.push(name.to_owned());
                continue;
            }
            let file = self.tables.get(&id);
            let proven = file.is_some_and(|t| t.file.is_some() && t.error.is_none())
                && !self.open.contains(&id);
            let found = proven.then_some(schema);
            let schema = match self.shapes.get(&id) {
                Some(shape) => shape.schema(found),
                None => found.unwrap_or_default(),
            };
            tables.insert(id, schema);
        }
        for (name, shape) in &self.shapes {
            if !tables.contains_key(name) {
                tables.insert(name.clone(), shape.schema(None));
            }
        }
        for name in suffixed {
            tables.entry(name).or_default();
        }
        // what another statement did to `t` may have been done to `s.t`
        let mut doubtful: HashMap<&str, Vec<&str>> = HashMap::new();
        for (name, shape) in &self.shapes {
            if shape.doubtful() {
                doubtful.entry(last_part(name)).or_default().push(name);
            }
        }
        for (name, schema) in &mut tables {
            let others = doubtful.get(last_part(name)).into_iter().flatten();
            if others
                .into_iter()
                .any(|other| other != name && same_table(other, name))
            {
                *schema = TableSchema::default();
            }
        }
        if !self.extra_columns.is_empty() {
            for (name, schema) in &mut tables {
                if schema.complete || !schema.columns.is_empty() {
                    let extras: Vec<(String, _)> = self
                        .extra_columns
                        .matching(name)
                        .into_iter()
                        .filter(|col| {
                            !schema
                                .columns
                                .iter()
                                .any(|(c, _)| c.eq_ignore_ascii_case(col))
                        })
                        .map(|col| (col, None))
                        .collect();
                    schema.columns.extend(extras);
                }
            }
        }
        tables.into_iter().collect()
    }

    pub fn schemas(&self) -> Vec<(String, TableSchema)> {
        crate::index::schemas(self)
    }

    /// `limit` matches of each kind from `offset` on.
    pub fn search(&self, query: &str, offset: usize, limit: usize) -> crate::index::SearchResponse {
        crate::index::search(self, query, offset, limit)
    }

    pub fn impact(
        &self,
        table: &str,
        column: Option<&str>,
        max_depth: usize,
    ) -> Option<crate::index::ImpactResponse> {
        crate::index::impact(self, table, column, max_depth)
    }

    pub fn codebase_summary(&self) -> crate::index::CodebaseSummary {
        self.summary_cache
            .get_or_init(|| crate::index::codebase_summary(self))
            .clone()
    }

    pub(crate) fn sql_cache(&self) -> &[crate::index::CachedSqlFile] {
        self.sql_cache
            .get_or_init(|| crate::index::load_sql_cache(self))
    }

    pub fn trace(
        &self,
        table: &str,
        column: &str,
    ) -> Result<crate::trace::TraceResponse, crate::trace::TraceError> {
        crate::trace::trace(self, table, column)
    }

    pub fn neighborhood(&self, id: &str, up: usize, down: usize) -> Option<Neighborhood> {
        if !self.tables.contains_key(id) {
            return None;
        }
        let mut visited = BTreeSet::new();
        visited.insert(id.to_owned());
        walk_direction(&self.upstream, id, up, &mut visited);
        walk_direction(&self.downstream, id, down, &mut visited);

        let tables = visited
            .iter()
            .filter_map(|tid| self.tables.get(tid).cloned())
            .collect();
        let mut edges = Vec::new();
        for from in &visited {
            if let Some(nexts) = self.downstream.get(from) {
                for to in nexts {
                    if visited.contains(to) {
                        edges.push(Edge {
                            from: from.clone(),
                            to: to.clone(),
                        });
                    }
                }
            }
        }
        Some(Neighborhood { tables, edges })
    }
}

fn walk_direction(
    adj: &HashMap<String, Vec<String>>,
    start: &str,
    max_depth: usize,
    visited: &mut BTreeSet<String>,
) {
    let mut seen = HashSet::new();
    seen.insert(start.to_owned());
    let mut queue = VecDeque::new();
    queue.push_back((start.to_owned(), 0));
    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= max_depth {
            continue;
        }
        if let Some(neighbors) = adj.get(&cur) {
            for next in neighbors {
                if seen.insert(next.clone()) {
                    visited.insert(next.clone());
                    queue.push_back((next.clone(), depth + 1));
                }
            }
        }
    }
}

pub fn analyze(root: &Path) -> Result<(LineageGraph, Summary), String> {
    analyze_with_dialect(root, DEFAULT_DIALECT)
}

pub fn analyze_with_dialect(
    root: &Path,
    dialect_name: &str,
) -> Result<(LineageGraph, Summary), String> {
    analyze_capped(root, dialect_name, u64::MAX)
}

/// [`analyze_with_dialect`] which does not parse a file over `max_bytes`.
pub(crate) fn analyze_capped(
    root: &Path,
    dialect_name: &str,
    max_bytes: u64,
) -> Result<(LineageGraph, Summary), String> {
    let started = Instant::now();
    let dialect_name = dialect_name.trim();
    let dialect = Dialect::get_or_raise(dialect_name).map_err(|e| e.to_string())?;

    let mut files = Vec::new();
    let mut notebooks = Vec::new();
    discover_files(root, &mut Vec::new(), &mut files, &mut notebooks)?;
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    notebooks.sort();
    // pre and post run files define no table, but they can write and read any
    let (hooks, mut files): (Vec<SqlFile>, Vec<SqlFile>) =
        files.into_iter().partition(|f| is_hook(&f.rel_path));
    let extra_columns = meta::load_extra_columns(root);

    let parsed = parse_all(&files, &dialect, max_bytes);
    let func_names_by_file: Vec<Vec<String>> =
        parsed.iter().map(|p| p.functions.names.clone()).collect();
    let file_count = files
        .iter()
        .zip(&parsed)
        .filter(|(_, p)| !is_empty_file(p))
        .count();

    let hook_parsed = parse_all(&hooks, &dialect, max_bytes);

    let notebooks = par_map(&notebooks, WORKER_STACK_BYTES, |(rel, abs)| {
        catch_unwind(AssertUnwindSafe(|| notebook::read(rel, abs, &dialect)))
            .unwrap_or_else(|_| notebook::Notebook::crashed(rel))
    });

    let mut base_names: Vec<String> = files
        .iter()
        .zip(&parsed)
        .map(|(file, p)| p.base_name.clone().unwrap_or_else(|| file.id.clone()))
        .collect();
    let all: Vec<&ParsedFile> = parsed.iter().chain(&hook_parsed).collect();
    let referenced = referenced_names(&all, &base_names);
    let stems = base_names.clone();
    let ambiguous = match_by_path(&files, &all, &mut base_names, &referenced);
    // a table which is read by the name of a function file is not that file
    let taken: Vec<bool> = parsed
        .iter()
        .zip(&base_names)
        .map(|(p, base)| is_function_file(p) && referenced.contains_key(base))
        .collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for ((base, _), _) in base_names
        .iter()
        .zip(&taken)
        .zip(&parsed)
        .filter(|((_, taken), p)| !**taken && !is_empty_file(p))
    {
        *counts.entry(base.as_str()).or_default() += 1;
    }
    let mut used: HashSet<String> = HashSet::new();
    for ((file, base), taken) in files.iter_mut().zip(&base_names).zip(taken) {
        let candidate = if taken || counts.get(base.as_str()).copied().unwrap_or(0) > 1 {
            // without the `.sql` every file ends with, in whatever case
            let end = file.rel_path.len().saturating_sub(4);
            let stem_path = file.rel_path.get(..end).unwrap_or(&file.rel_path);
            format!("{base} ({stem_path})")
        } else {
            base.clone()
        };
        let mut id = candidate.clone();
        let mut n = 2_usize;
        while !used.insert(id.clone()) {
            id = format!("{candidate} #{n}");
            n += 1;
        }
        file.id = id;
    }

    let file_ids: HashSet<String> = files.iter().map(|f| f.id.clone()).collect();
    let id_to_idx: HashMap<String, usize> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.id.clone(), i))
        .collect();

    let n = files.len();
    let hook_file_count = hooks.len();
    let hook_files: Vec<String> = hooks.iter().map(|h| h.rel_path.clone()).collect();
    let mut table_shapes: BTreeMap<String, Shape> = BTreeMap::new();
    for file in parsed.iter().chain(&hook_parsed) {
        for (name, shape) in &file.shapes {
            table_shapes
                .entry(name.clone())
                .or_default()
                .merge(shape.clone());
        }
    }
    let mut open = HashSet::new();
    let mut hook_words = Vec::new();
    let mut hook_writes = Vec::new();
    for (i, (hook, parsed)) in hooks.iter().zip(hook_parsed).enumerate() {
        hook_writes.extend(parsed.writes.into_iter().map(|(name, _)| (name, n + i)));
        if let Ok(Some(sql)) = meta::read_capped(&hook.abs_path, 1 << 20) {
            hook_words.push((hook.rel_path.clone(), writes::words(&sql)));
        }
    }
    let mut tables: BTreeMap<String, TableInfo> = BTreeMap::new();
    let mut file_map: HashMap<String, (String, PathBuf)> = HashMap::new();
    let mut deps: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut table_reads: Vec<BTreeSet<String>> = vec![BTreeSet::new(); n];
    let mut pending_ast: Vec<Option<(Ast, NodeId)>> = (0..n).map(|_| None).collect();
    let mut pending_meta: Vec<BTreeMap<String, MetaValue>> = vec![BTreeMap::new(); n];
    let mut remaining: Vec<usize> = Vec::new();
    let mut star_except: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut done = vec![false; n];
    let mut mentions: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut notes: Vec<Option<String>> = vec![None; n];
    // table name -> the files which write it, and whether with their defining statement
    // the sources of a file which are named with a catalog the table does not have
    let mut guessed: Vec<BTreeSet<String>> = vec![BTreeSet::new(); n];
    let mut written: HashMap<String, Vec<(String, usize, bool)>> = HashMap::new();

    let mut source_cols: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut edge_set: BTreeSet<(String, String)> = BTreeSet::new();
    let mut functions = HashSet::new();
    let calls = function_calls(&files, &parsed, &dialect);
    let mut named: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut function_readers: HashMap<String, BTreeSet<String>> = HashMap::new();
    // a function's file depends on what it reads, and a caller on that file
    for (file, p) in files.iter().zip(&parsed) {
        for read in &p.functions.reads {
            let table = read.resolve(|id| file_ids.contains(id));
            if table == file.id {
                continue;
            }
            if !file_ids.contains(&table) {
                source_cols.entry(table.clone()).or_default();
            }
            if p.functions.only {
                mentions
                    .entry(table.clone())
                    .or_default()
                    .insert(file.id.clone());
            }
            edge_set.insert((table.clone(), file.id.clone()));
            function_readers
                .entry(table)
                .or_default()
                .insert(file.id.clone());
        }
    }
    let mut callers: HashMap<String, Vec<String>> = HashMap::new();
    for &(function, caller) in &calls.links {
        let (from, to) = (&files[function].id, &files[caller].id);
        if function != caller {
            edge_set.insert((from.clone(), to.clone()));
        }
        callers.entry(from.clone()).or_default().push(to.clone());
    }

    for (name, idx) in hook_writes {
        let last = last_part(&name).to_owned();
        written.entry(last).or_default().push((name, idx, false));
    }

    for (idx, (file, result)) in files.iter().zip(parsed).enumerate() {
        if matches!(result.body, Ok(Body::Empty)) {
            done[idx] = true;
            continue;
        }
        file_map.insert(
            file.id.clone(),
            (file.rel_path.clone(), file.abs_path.clone()),
        );
        for (name, defines) in result.writes {
            let last = last_part(&name).to_owned();
            written.entry(last).or_default().push((name, idx, defines));
        }
        let local = result.created;
        match result.body {
            Ok(Body::Empty) => {
                done[idx] = true;
            }
            Ok(Body::Functions) => {
                done[idx] = true;
                functions.insert(file.id.clone());
                let found = match &calls.unseen[idx] {
                    Some(why) => Err(why.clone()),
                    None => Ok(Vec::new()),
                };
                tables.insert(file.id.clone(), file.table(found, result.meta));
            }
            Ok(Body::Query(body)) => {
                if !proves_columns(&body, &file.id) {
                    open.insert(file.id.clone());
                }
                let mut mentioned = Vec::new();
                for read in body.mentions {
                    let table = read.resolve(|id| file_ids.contains(id));
                    mentions
                        .entry(table.clone())
                        .or_default()
                        .insert(file.id.clone());
                    if !read.cte {
                        mentioned.push(table);
                    }
                }
                notes[idx] = body.note;
                let mut dep_set = BTreeSet::new();
                let mut resolved_reads = BTreeSet::new();
                for read in body.reads {
                    let resolved = read.resolve(|id| file_ids.contains(id));
                    if resolved == file.id {
                        continue;
                    }
                    if let Some(&dep_idx) = id_to_idx.get(&resolved)
                        && dep_idx != idx
                    {
                        dep_set.insert(dep_idx);
                    }
                    if read
                        .catalog
                        .is_some_and(|c| !resolved.starts_with(&format!("{c}.")))
                    {
                        guessed[idx].insert(resolved.clone());
                    }
                    resolved_reads.insert(resolved);
                }
                // what another statement reads may reach the table, through a temporary table say
                for table in mentioned {
                    if table == file.id || resolved_reads.contains(&table) || local.contains(&table)
                    {
                        continue;
                    }
                    if !file_ids.contains(&table) {
                        source_cols.entry(table.clone()).or_default();
                    }
                    named.entry(table).or_default().insert(file.id.clone());
                }
                deps[idx] = dep_set.into_iter().collect();
                deps[idx].sort_unstable_by(|&a, &b| files[a].id.cmp(&files[b].id));
                table_reads[idx] = resolved_reads;
                if let Some(except) = body.star_except {
                    star_except.insert(file.id.clone(), except);
                }
                pending_ast[idx] = Some((body.ast, body.stmt));
                pending_meta[idx] = result.meta;
                remaining.push(idx);
            }
            Err(err) => {
                done[idx] = true;
                tables.insert(file.id.clone(), file.table(Err(err), result.meta));
            }
        }
    }

    let udf_taints: Vec<(usize, usize, crate::udf_taint::UdfTaint)> = calls
        .links
        .iter()
        .map(|&(function, caller)| {
            let names: HashSet<String> = func_names_by_file[function].iter().cloned().collect();
            let taint = match &pending_ast[caller] {
                Some((ast, stmt)) => crate::udf_taint::analyze_udf_taint(ast, *stmt, &names),
                None => crate::udf_taint::UdfTaint::All,
            };
            (function, caller, taint)
        })
        .collect();

    let mut schemas: Vec<Option<Arc<TableSchema>>> = vec![None; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut remaining_deps = vec![0_usize; n];
    let mut queued = vec![false; n];
    let mut ready = VecDeque::new();
    for &idx in &remaining {
        for &d in &deps[idx] {
            if !done[d] {
                remaining_deps[idx] += 1;
                dependents[d].push(idx);
            }
        }
        if remaining_deps[idx] == 0 {
            queued[idx] = true;
            ready.push_back(idx);
        }
    }

    let (tx, rx) = mpsc::channel();
    let mut in_flight = 0_usize;
    let mut left = remaining.len();
    let files_ref = files.as_slice();
    let file_ids_ref = &file_ids;
    let table_reads_ref = table_reads.as_slice();
    let notes_ref = notes.as_slice();
    let guessed_ref = guessed.as_slice();
    let dialect_ref = &dialect;

    let run_job =
        |idx: usize, ast: Ast, stmt: NodeId, dep_schemas: Vec<(&str, Arc<TableSchema>)>| {
            let file_id = &files_ref[idx].id;
            let caught = catch_unwind(AssertUnwindSafe(|| {
                analyze_one(ast, stmt, dialect_ref, &dep_schemas).map(|out_cols| {
                    build_analyzed_file(
                        out_cols,
                        file_id,
                        file_ids_ref,
                        &table_reads_ref[idx],
                        notes_ref[idx].as_deref(),
                        &guessed_ref[idx],
                    )
                })
            }));
            match caught {
                Ok(res) => res,
                Err(_) => Err(format!("internal panic while analyzing {file_id}")),
            }
        };

    type DagJob<'a> = (usize, Ast, NodeId, Vec<(&'a str, Arc<TableSchema>)>);
    let queue: Mutex<(VecDeque<DagJob<'_>>, bool)> = Mutex::new((VecDeque::new(), false));
    let cvar = Condvar::new();
    let queue_ref = &queue;
    let cvar_ref = &cvar;
    let workers = thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8)
        .min(left.max(1));

    // Run the coordinator on the caller thread so all worker threads stay free for tasks.
    thread::scope(|s| {
        let mut spawned = 0_usize;
        let mut coord_tx = Some(tx);
        if left > 0 {
            for _ in 0..workers {
                let Some(tx) = coord_tx.as_ref().cloned() else {
                    break;
                };
                let res = thread::Builder::new()
                    .stack_size(WORKER_STACK_BYTES)
                    .spawn_scoped(s, move || {
                        loop {
                            let job = {
                                let Ok(mut guard) = queue_ref.lock() else {
                                    break;
                                };
                                loop {
                                    if let Some(job) = guard.0.pop_front() {
                                        break Some(job);
                                    }
                                    if guard.1 {
                                        break None;
                                    }
                                    guard = match cvar_ref.wait(guard) {
                                        Ok(g) => g,
                                        Err(_) => return,
                                    };
                                }
                            };
                            let Some((idx, ast, stmt, dep_schemas)) = job else {
                                break;
                            };
                            let _ = tx.send((idx, run_job(idx, ast, stmt, dep_schemas)));
                        }
                    });
                if res.is_ok() {
                    spawned += 1;
                }
            }
        }
        if spawned > 0 {
            // Drop coordinator's sender so `rx.recv()` exits cleanly if all workers exit.
            drop(coord_tx.take());
        }
        while left > 0 {
            while let Some(idx) = ready.pop_front() {
                let Some((ast, stmt)) = pending_ast[idx].take() else {
                    continue;
                };
                let dep_schemas: Vec<(&str, Arc<TableSchema>)> = deps[idx]
                    .iter()
                    .filter_map(|&d| {
                        let schema = schemas[d].as_ref()?;
                        Some((files_ref[d].id.as_str(), Arc::clone(schema)))
                    })
                    .collect();
                if spawned > 0 {
                    if let Ok(mut guard) = queue_ref.lock() {
                        guard.0.push_back((idx, ast, stmt, dep_schemas));
                        cvar_ref.notify_one();
                        in_flight += 1;
                    }
                } else if let Some(tx) = coord_tx.as_ref() {
                    let _ = tx.send((idx, run_job(idx, ast, stmt, dep_schemas)));
                    in_flight += 1;
                }
            }
            if in_flight == 0 {
                let Some(min_left) = remaining
                    .iter()
                    .copied()
                    .filter(|&i| !done[i])
                    .map(|i| remaining_deps[i])
                    .min()
                else {
                    break;
                };
                for &idx in &remaining {
                    if !done[idx] && !queued[idx] && remaining_deps[idx] == min_left {
                        queued[idx] = true;
                        ready.push_back(idx);
                    }
                }
                continue;
            }
            let Ok((idx, result)) = rx.recv() else {
                break;
            };
            in_flight -= 1;
            left -= 1;
            done[idx] = true;
            let file = &files_ref[idx];
            match result {
                Ok(mut analyzed) => {
                    if !extra_columns.is_empty() {
                        apply_extra_columns(
                            &file.id,
                            &mut analyzed.columns,
                            Some(Arc::make_mut(&mut analyzed.schema)),
                            &extra_columns,
                        );
                    }
                    schemas[idx] = Some(analyzed.schema);
                    for src_id in analyzed.edges {
                        edge_set.insert((src_id, file.id.clone()));
                    }
                    for ext_id in analyzed.ext_tables {
                        source_cols.entry(ext_id).or_default();
                    }
                    for (ext_table, ext_col) in analyzed.ext_source_cols {
                        source_cols.entry(ext_table).or_default().insert(ext_col);
                    }
                    let meta = std::mem::take(&mut pending_meta[idx]);
                    tables.insert(file.id.clone(), file.table(Ok(analyzed.columns), meta));
                }
                Err(err) => {
                    let meta = std::mem::take(&mut pending_meta[idx]);
                    tables.insert(file.id.clone(), file.table(Err(err), meta));
                }
            }
            for &dep_of in &dependents[idx] {
                remaining_deps[dep_of] -= 1;
                if !done[dep_of] && !queued[dep_of] && remaining_deps[dep_of] == 0 {
                    queued[dep_of] = true;
                    ready.push_back(dep_of);
                }
            }
        }
        if let Ok(mut guard) = queue_ref.lock() {
            guard.1 = true;
            cvar_ref.notify_all();
        }
    });

    pass_through_stars(&mut tables, &mut source_cols, &star_except);
    let mut notebook_gaps = Vec::new();
    let mut notebook_names = Vec::new();
    for notebook in notebooks {
        notebook_gaps.extend(notebook.gaps);
        for (read, place) in notebook.reads {
            let name = read.resolve(|id| file_ids.contains(id));
            // an unqualified name may be a temporary view of the notebook
            if name.contains('.') && !file_ids.contains(&name) {
                source_cols.entry(name.clone()).or_default();
            }
            notebook_names.push((name, place));
        }
    }
    for (src_id, cols) in source_cols {
        if tables.contains_key(&src_id) {
            continue;
        }
        let columns = cols
            .into_iter()
            .map(|name| ColumnInfo {
                name,
                sources: Vec::new(),
                unresolved: Vec::new(),
            })
            .collect();
        tables.insert(
            src_id.clone(),
            TableInfo {
                id: src_id,
                layer: "source".to_owned(),
                file: None,
                error: None,
                columns,
                meta: BTreeMap::new(),
            },
        );
    }
    if !extra_columns.is_empty() {
        for (id, table) in &mut tables {
            if !functions.contains(id) && table.error.is_none() {
                apply_extra_columns(id, &mut table.columns, None, &extra_columns);
            }
        }
    }

    let mut write_gaps = HashMap::new();
    // certain only if nothing but the statement which defines a table writes it
    for (id, table) in &mut tables {
        if functions.contains(id) {
            continue;
        }
        let name = id.split(" (").next().unwrap_or(id);
        let name = name.split(" #").next().unwrap_or(name);
        if is_system_table(name) {
            continue;
        }
        let own = id_to_idx.get(id).copied();
        let last = last_part(name);
        let others: BTreeSet<usize> = written
            .get(last)
            .into_iter()
            .flatten()
            .filter(|(to, idx, defines)| {
                let matches = if Some(*idx) == own {
                    same_table(to, name)
                } else {
                    same_write_target(to, name)
                };
                matches && !(*defines && Some(*idx) == own)
            })
            .map(|&(_, idx, _)| idx)
            .collect();
        if others.is_empty() {
            continue;
        }
        let gap = if others.iter().all(|&idx| Some(idx) == own) {
            format!("other statements of the file also write to {name}")
        } else {
            let files: Vec<&str> = others
                .iter()
                .filter(|&&idx| Some(idx) != own)
                .map(|&idx| {
                    files
                        .get(idx)
                        .unwrap_or_else(|| &hooks[idx - n])
                        .rel_path
                        .as_str()
                })
                .collect();
            let verb = if files.len() > 1 { "write" } else { "writes" };
            format!("{} also {verb} to {name}", files.join(", "))
        };
        for column in &mut table.columns {
            column.unresolved.push(gap.clone());
        }
        write_gaps.insert(id.clone(), gap);
    }
    // what a function reads is traced only into the columns whose expressions invoke it
    for (function, caller, taint) in udf_taints {
        let gap = format!(
            "calls a function of {}, which reads or may read tables",
            files[function].rel_path
        );
        if let Some(table) = tables.get_mut(&files[caller].id) {
            match taint {
                crate::udf_taint::UdfTaint::None => {}
                crate::udf_taint::UdfTaint::All => {
                    for column in &mut table.columns {
                        column.unresolved.push(gap.clone());
                    }
                }
                crate::udf_taint::UdfTaint::Columns { indices, names } => {
                    for (idx, column) in table.columns.iter_mut().enumerate() {
                        let hit = indices.contains(&idx)
                            || names.contains(&column.name.to_lowercase())
                            || (is_star(&column.name) && !names.is_empty());
                        if hit {
                            column.unresolved.push(gap.clone());
                        }
                    }
                }
            }
        }
    }
    let ambiguous: Vec<(String, Vec<String>)> = ambiguous
        .into_iter()
        .map(|(name, found)| (name, found.iter().map(|&i| files[i].id.clone()).collect()))
        .collect();
    for (name, ids) in &ambiguous {
        let paths: Vec<&str> = ids
            .iter()
            .filter_map(|id| file_map.get(id).map(|(rel, _)| rel.as_str()))
            .collect();
        let gap = format!("{name} may be the table of {}", paths.join(" or "));
        for table in tables.values_mut() {
            if table.file.is_none() && names_table(&table.id, name) {
                for column in &mut table.columns {
                    column.unresolved.push(gap.clone());
                }
            }
        }
    }
    carry_unresolved(&mut tables);

    let mut overrides = meta::load(root);
    for (i, stem) in stems.iter().enumerate() {
        if *stem == base_names[i] || !overrides.contains_key(stem) {
            continue;
        }
        let id = &files[i].id;
        if tables.contains_key(stem) || stems.iter().filter(|s| *s == stem).count() > 1 {
            let file = meta::printable(&files[i].rel_path);
            eprintln!("warning: metadata [{stem}] does not apply to {file}, which is now {id}");
        } else if let Some(old) = overrides.remove(stem) {
            let new = overrides.entry(id.clone()).or_default();
            for (key, value) in old {
                new.entry(key).or_insert(value);
            }
        }
    }
    for (id, found) in overrides {
        if let Some(table) = tables.get_mut(&id) {
            table.meta.extend(found);
        }
    }

    let mut upstream: HashMap<String, Vec<String>> = HashMap::new();
    let mut downstream: HashMap<String, Vec<String>> = HashMap::new();
    for (from, to) in edge_set {
        if tables.contains_key(&from) && tables.contains_key(&to) {
            downstream.entry(from.clone()).or_default().push(to.clone());
            upstream.entry(to).or_default().push(from);
        }
    }

    let notebook_reads = match_notebooks(&tables, notebook_names);

    let summary = Summary {
        files: file_count,
        tables: tables.len(),
        columns: tables.values().map(|t| t.columns.len()).sum(),
        unresolved: tables
            .values()
            .flat_map(|t| &t.columns)
            .filter(|c| !c.unresolved.is_empty())
            .count(),
        errors: tables.values().filter(|t| t.error.is_some()).count(),
        seconds: started.elapsed().as_secs_f64(),
    };

    let mut mentions_by_last: HashMap<String, Vec<String>> = HashMap::new();
    for name in mentions.keys() {
        let last = last_part(name).to_ascii_lowercase();
        mentions_by_last.entry(last).or_default().push(name.clone());
    }
    let mut hooks_by_last: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, (_, words)) in hook_words.iter().enumerate() {
        for word in words {
            let last = last_part(word).to_ascii_lowercase();
            let entry = hooks_by_last.entry(last).or_default();
            if entry.last().copied() != Some(idx) {
                entry.push(idx);
            }
        }
    }
    // a file with a query keeps it, but a function of it may read anything
    let why = |i: usize, error: Option<&String>| {
        calls.unseen[i].clone().unwrap_or_else(|| {
            let error = error.map_or("", |e| truncate_utf8(e, 160).0);
            format!("file could not be analyzed: {error}")
        })
    };
    let mut error_tables: Vec<(String, Option<String>, String)> = tables
        .values()
        .filter_map(|t| {
            let error = t.error.as_ref()?;
            let why = why(*id_to_idx.get(t.id.as_str())?, Some(error));
            Some((t.id.clone(), t.file.clone(), why))
        })
        .collect();
    for (i, file) in files.iter().enumerate() {
        if calls.unseen[i].is_some() && tables.get(&file.id).is_some_and(|t| t.error.is_none()) {
            error_tables.push((file.id.clone(), Some(file.rel_path.clone()), why(i, None)));
        }
    }
    error_tables.sort();

    Ok((
        LineageGraph {
            dialect: dialect_name.to_owned(),
            tables,
            files: file_map,
            upstream,
            downstream,
            mentions,
            mentions_by_last,
            write_gaps,
            notebook_reads,
            notebook_gaps,
            hook_words,
            hook_files,
            hook_file_count,
            hooks_by_last,
            error_tables,
            ambiguous,
            functions,
            named,
            function_readers,
            callers,
            usage: Mutex::default(),
            trace_cache: Mutex::default(),
            sql_cache: OnceLock::new(),
            rev_columns: OnceLock::new(),
            summary_cache: OnceLock::new(),
            check_index: OnceLock::new(),
            shapes: table_shapes,
            open,
            extra_columns,
        },
        summary,
    ))
}

fn is_function_file(file: &ParsedFile) -> bool {
    matches!(file.body, Ok(Body::Functions))
}

fn is_empty_file(file: &ParsedFile) -> bool {
    matches!(file.body, Ok(Body::Empty))
}

fn apply_extra_columns(
    table_id: &str,
    columns: &mut Vec<ColumnInfo>,
    mut schema: Option<&mut TableSchema>,
    extra: &meta::ExtraColumns,
) {
    for col in extra.matching(table_id) {
        if !columns.iter().any(|c| c.name.eq_ignore_ascii_case(&col)) {
            columns.push(ColumnInfo {
                name: col.clone(),
                sources: Vec::new(),
                unresolved: Vec::new(),
            });
        }
        if let Some(s) = schema.as_deref_mut()
            && !s.columns.iter().any(|(c, _)| c.eq_ignore_ascii_case(&col))
        {
            s.columns.extend([(col, None)]);
        }
    }
}

/// Whether the table `id` is `name`, with or without a catalog.
pub(crate) fn names_table(id: &str, name: &str) -> bool {
    id.strip_suffix(name)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// The table names the files read or write, each with those files; also without the catalog if no
/// file has all of it.
fn referenced_names(parsed: &[&ParsedFile], owned: &[String]) -> HashMap<String, BTreeSet<usize>> {
    let mut names: HashMap<String, BTreeSet<usize>> = HashMap::new();
    for (i, file) in parsed.iter().enumerate() {
        let reads: Vec<&RawRead> = match &file.body {
            Ok(Body::Query(body)) => body.reads.iter().chain(&body.mentions).collect(),
            _ => Vec::new(),
        };
        let found = reads
            .into_iter()
            .chain(&file.functions.reads)
            .filter(|r| !r.cte)
            .map(|r| r.resolve(|_| false))
            .chain(file.writes.iter().map(|(name, _)| name.clone()));
        for name in found {
            names.entry(name).or_default().insert(i);
        }
    }
    let owned: HashSet<&String> = owned.iter().collect();
    let short: Vec<(String, BTreeSet<usize>)> = names
        .iter()
        .filter(|(n, _)| !owned.contains(n))
        .filter_map(|(n, files)| Some((n.split_once('.')?.1, files)))
        .filter(|(rest, _)| rest.contains('.'))
        .map(|(rest, files)| (rest.to_owned(), files.clone()))
        .collect();
    for (name, files) in short {
        names.entry(name).or_default().extend(files);
    }
    names
}

/// `a/b/name.sql` without a CREATE is the table `a.b_name` if another file reads or writes that
/// name, none creates it and nothing else can be meant. Returns the names which could mean several
/// things. `parsed` holds the files, then the pre and post run files.
fn match_by_path(
    files: &[SqlFile],
    parsed: &[&ParsedFile],
    base_names: &mut [String],
    referenced: &HashMap<String, BTreeSet<usize>>,
) -> Vec<(String, Vec<usize>)> {
    let owned: HashSet<String> = base_names
        .iter()
        .zip(parsed)
        .filter(|(_, p)| !is_function_file(p) && !is_empty_file(p))
        .map(|(name, _)| name.clone())
        .collect();
    let mut by_path: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, (file, p)) in files.iter().zip(parsed).enumerate() {
        if p.base_name.is_some() || is_function_file(p) || is_empty_file(p) {
            continue;
        }
        let mut parts = file.rel_path.split('/');
        if let (Some(a), Some(b), Some(_), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        {
            let name = format!("{a}.{b}_{}", file.id).to_lowercase();
            by_path.entry(name).or_default().push(i);
        }
    }
    let mut ambiguous = Vec::new();
    for (name, found) in by_path {
        let Some(readers) = referenced.get(&name) else {
            continue;
        };
        // what a file reads itself says nothing about its own name
        if found.len() == 1 && readers.iter().all(|r| found.contains(r)) {
            continue;
        }
        if owned.contains(&name) {
            // a deeper path has the name; a CREATE of it is the table itself
            if (0..files.len()).any(|i| base_names[i] == name && parsed[i].base_name.is_none()) {
                ambiguous.push((name, found));
            }
            continue;
        }
        let created = parsed
            .iter()
            .flat_map(|p| &p.created)
            .any(|c| same_table(c, &name))
            // `cat.a.b_name` of another file may be meant as well
            || owned.iter().any(|id| names_table(id, &name));
        match found[..] {
            // not if it reads the name itself, or is read by the name it has
            [i] if !created
                && !readers.contains(&i)
                && !referenced
                    .get(&base_names[i])
                    .is_some_and(|by| by.iter().any(|&r| r != i)) =>
            {
                base_names[i] = name
            }
            _ => ambiguous.push((name, found)),
        }
    }
    ambiguous
}

pub(crate) fn is_star(column: &str) -> bool {
    column == "*" || column.ends_with(".*")
}

/// The schema of a table with these columns, which a star leaves incomplete.
pub(crate) fn table_schema<'a>(
    names: impl Iterator<Item = &'a str> + Clone,
    complete: bool,
) -> TableSchema {
    TableSchema {
        complete: complete && !names.clone().any(is_star),
        columns: names
            .filter(|name| !is_star(name))
            .map(|name| (name.to_owned(), None))
            .collect(),
    }
}

/// A column read from a `SELECT *` over a table with unknown columns continues through the star.
fn pass_through_stars(
    tables: &mut BTreeMap<String, TableInfo>,
    source_cols: &mut BTreeMap<String, BTreeSet<String>>,
    star_except: &HashMap<String, BTreeSet<String>>,
) {
    let star_tables: HashSet<&str> = tables
        .values()
        .filter(|t| t.columns.iter().any(|c| is_star(&c.name)))
        .map(|t| t.id.as_str())
        .collect();
    if star_tables.is_empty() {
        return;
    }
    let mut wanted: BTreeSet<(String, String)> = tables
        .values()
        .flat_map(|t| &t.columns)
        .flat_map(|c| &c.sources)
        .filter(|s| star_tables.contains(s.table.as_str()))
        .map(|s| (s.table.clone(), s.column.clone()))
        .collect();
    drop(star_tables);
    let mut known_cols: HashMap<String, HashSet<String>> = HashMap::new();
    while let Some((id, column)) = wanted.pop_first() {
        let Some(table) = tables.get_mut(&id) else {
            continue;
        };
        if is_star(&column) {
            continue;
        }
        let col_lower = column.to_ascii_lowercase();
        let seen = known_cols.entry(id.clone()).or_insert_with(|| {
            table
                .columns
                .iter()
                .map(|c| c.name.to_ascii_lowercase())
                .collect()
        });
        if seen.contains(&col_lower) {
            continue;
        }
        let mut stars = table.columns.iter().filter(|c| is_star(&c.name)).peekable();
        if stars.peek().is_none() {
            continue;
        }
        // any gap but "all columns of" means the star is more than a plain `*` or `table.*`
        let plain = stars
            .flat_map(|c| &c.unresolved)
            .all(|gap| gap.starts_with("all columns of table "));
        let kept = star_except
            .get(&id)
            .is_some_and(|except| !except.contains(&column.to_lowercase()));
        if !plain || !kept {
            seen.insert(col_lower);
            table.columns.push(ColumnInfo {
                unresolved: vec![format!("the `*` of {id} may not provide '{column}'")],
                name: column,
                sources: Vec::new(),
            });
            continue;
        }
        let through: BTreeSet<String> = table
            .columns
            .iter()
            .filter(|c| is_star(&c.name))
            .flat_map(|c| &c.sources)
            .map(|s| s.table.clone())
            .collect();
        if through.is_empty() {
            continue;
        }
        let unresolved = if through.len() > 1 {
            let names: Vec<&str> = through.iter().map(String::as_str).collect();
            vec![format!("may come from any of {}", names.join(", "))]
        } else {
            Vec::new()
        };
        // added before its sources are visited, so a cycle of stars ends
        seen.insert(col_lower);
        table.columns.push(ColumnInfo {
            name: column.clone(),
            sources: through
                .iter()
                .map(|source| ColumnSource {
                    table: source.clone(),
                    column: column.clone(),
                })
                .collect(),
            unresolved,
        });
        for source in through {
            if let Some(columns) = source_cols.get_mut(&source) {
                columns.insert(column.clone());
            }
            wanted.insert((source, column.clone()));
        }
    }
}

/// A column is no more certain than the columns it is read from.
fn carry_unresolved(tables: &mut BTreeMap<String, TableInfo>) {
    // Borrowed column index (zero String allocations when names are already lowercase).
    let mut col_exact: HashMap<&str, (bool, HashMap<&str, bool>)> =
        HashMap::with_capacity(tables.len());
    for table in tables.values() {
        let mut cols = HashMap::with_capacity(table.columns.len());
        for c in &table.columns {
            cols.entry(c.name.as_str())
                .or_insert_with(|| !is_star(&c.name) && !c.unresolved.is_empty());
        }
        col_exact.insert(table.id.as_str(), (table.error.is_some(), cols));
    }

    let mut queue = VecDeque::new();
    for table in tables.values() {
        for (i, column) in table.columns.iter().enumerate() {
            for source in &column.sources {
                let Some((has_error, cols)) = col_exact.get(source.table.as_str()) else {
                    continue;
                };
                let unknown = *has_error
                    || match cols.get(source.column.as_str()) {
                        Some(&is_unk) => is_unk,
                        None => match tables.get(&source.table).and_then(|from| {
                            from.columns
                                .iter()
                                .find(|c| c.name.eq_ignore_ascii_case(&source.column))
                        }) {
                            Some(c) => !is_star(&c.name) && !c.unresolved.is_empty(),
                            None => !is_star(&source.column),
                        },
                    };
                if unknown {
                    let key = (source.table.clone(), source.column.to_lowercase());
                    queue.push_back((key, (table.id.clone(), i)));
                }
            }
        }
    }
    drop(col_exact);
    if queue.is_empty() {
        return;
    }

    let mut readers: HashMap<(String, String), Vec<(String, usize)>> = HashMap::new();
    for table in tables.values() {
        for (i, column) in table.columns.iter().enumerate() {
            for source in &column.sources {
                if !tables.contains_key(&source.table) {
                    continue;
                }
                let key = (source.table.clone(), source.column.to_lowercase());
                readers.entry(key).or_default().push((table.id.clone(), i));
            }
        }
    }
    while let Some(((from, name), (id, i))) = queue.pop_front() {
        let Some(column) = tables.get_mut(&id).and_then(|t| t.columns.get_mut(i)) else {
            continue;
        };
        let gap = format!("upstream column {from}.{name} is unresolved");
        if column.unresolved.contains(&gap) {
            continue;
        }
        let first = column.unresolved.is_empty();
        column.unresolved.push(gap);
        let key = (id, column.name.to_lowercase());
        if first && !is_star(&key.1) {
            for reader in readers.get(&key).into_iter().flatten() {
                queue.push_back((key.clone(), reader.clone()));
            }
        }
    }
}

/// The names every `*` of the statement leaves out, or `None` if a `*` cannot be followed by name.
fn star_except(ast: &Ast, stmt: NodeId) -> Option<BTreeSet<String>> {
    let mut except = BTreeSet::new();
    let (mut renamed, mut set_operation, mut star, mut named) = (false, false, false, false);
    for node in ast.walk(stmt, true) {
        renamed |= ast.is(node, Kind::Schema)
            || (ast.is(node, Kind::TableAlias) && !nodes(ast, node, "columns").is_empty());
        renamed |= ast.is(node, Kind::Lateral)
            && ast
                .child(node, "alias")
                .is_none_or(|a| nodes(ast, a, "columns").is_empty());
        set_operation |= ast.is(node, Kind::SetOperation);
        if ast.is(node, Kind::Star) {
            let listed = nodes(ast, node, "except_").into_iter();
            except.extend(listed.map(|c| ast.name(c).to_lowercase()));
        }
        if ast.is(node, Kind::Select) {
            for projection in nodes(ast, node, "expressions") {
                let is_star = ast.is(projection, Kind::Star)
                    || ast
                        .child(projection, "this")
                        .is_some_and(|c| ast.is(c, Kind::Star));
                star |= is_star;
                named |= !is_star;
            }
        }
    }
    // the branches of a set operation match by position, so named ones may sit under a star
    (!(star && (renamed || set_operation && named))).then_some(except)
}

/// The `.sql` files of a folder, as the scan finds them.
pub(crate) fn sql_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    discover_files(dir, &mut Vec::new(), &mut found, &mut Vec::new())?;
    let mut paths: Vec<PathBuf> = found.into_iter().map(|file| file.abs_path).collect();
    paths.sort();
    Ok(paths)
}

fn discover_files(
    dir: &Path,
    parts: &mut Vec<String>,
    out: &mut Vec<SqlFile>,
    notebooks: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("failed to read dir entry in {}: {e}", dir.display()))?;
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if file_type.is_dir() {
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            parts.push(name);
            if let Err(err) = discover_files(&path, parts, out, notebooks) {
                eprintln!("warning: skipped: {}", meta::printable(&err));
            }
            parts.pop();
            continue;
        }
        if file_type.is_file() && name.to_ascii_lowercase().ends_with(".ipynb") {
            let rel = [parts.as_slice(), &[name]].concat().join("/");
            notebooks.push((rel, path));
            continue;
        }
        if !file_type.is_file() || !is_sql_file(&name) {
            continue;
        }
        let Some(item) = name
            .len()
            .checked_sub(4)
            .and_then(|i| name.get(..i))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let layer = parts.first().map_or("root", String::as_str).to_owned();
        let fallback_id = if parts.len() == 3 {
            format!("{}.{}_{}", parts[1], parts[2], item).to_lowercase()
        } else {
            item.to_lowercase()
        };
        let rel_path = if parts.is_empty() {
            name
        } else {
            format!("{}/{name}", parts.join("/"))
        };
        out.push(SqlFile {
            id: fallback_id,
            layer,
            rel_path,
            abs_path: path,
        });
    }
    Ok(())
}

/// Each table with the places of notebooks which name it, or which name what may be it.
fn match_notebooks(
    tables: &BTreeMap<String, TableInfo>,
    names: Vec<(String, NotebookPlace)>,
) -> HashMap<String, Vec<NotebookPlace>> {
    let last = |name: &str| last_part(name).to_ascii_lowercase();
    let mut by_last: HashMap<String, Vec<&String>> = HashMap::new();
    if !names.is_empty() {
        for id in tables.keys() {
            by_last.entry(last(id)).or_default().push(id);
        }
    }
    let mut found: HashMap<String, Vec<NotebookPlace>> = HashMap::new();
    for (name, place) in names {
        for &id in by_last.get(&last(&name)).into_iter().flatten() {
            if *id != name
                && (!same_table(&name, id) || is_system_table(&name) || is_system_table(id))
            {
                continue;
            }
            let mut place = place.clone();
            if *id != name {
                place.reason = format!("a notebook reads {name}, which may be this table");
            }
            found.entry(id.clone()).or_default().push(place);
        }
    }
    found
}

fn is_sql_file(name: &str) -> bool {
    let end = name.len().checked_sub(4);
    end.is_some_and(|end| name.as_bytes()[end..].eq_ignore_ascii_case(b".sql"))
}

fn is_hook(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.ends_with(".pre_run.sql") || path.ends_with(".post_run.sql")
}

pub(crate) const WORKER_STACK_BYTES: usize = 8 << 20;

pub(crate) fn par_map<T: Sync, R: Send>(
    items: &[T],
    stack_bytes: usize,
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let len = items.len();
    if len == 0 {
        return Vec::new();
    }
    let workers = thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8)
        .min(len);
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(len));
    let f_ref = &f;
    let next_ref = &next;
    let results_ref = &results;
    let drain = || {
        loop {
            let idx = next_ref.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(idx) else {
                break;
            };
            let val = f_ref(item);
            if let Ok(mut out) = results_ref.lock() {
                out.push((idx, val));
            }
        }
    };
    thread::scope(|s| {
        let mut spawned = 0_usize;
        for _ in 0..workers {
            if thread::Builder::new()
                .stack_size(stack_bytes)
                .spawn_scoped(s, drain)
                .is_ok()
            {
                spawned += 1;
            }
        }
        if spawned == 0 {
            drain();
        }
    });
    let mut pairs = results.into_inner().unwrap_or_else(|e| e.into_inner());
    pairs.sort_unstable_by_key(|(idx, _)| *idx);
    pairs.into_iter().map(|(_, val)| val).collect()
}

fn parse_all(files: &[SqlFile], dialect: &Dialect, max_bytes: u64) -> Vec<ParsedFile> {
    par_map(files, WORKER_STACK_BYTES, |file| {
        parse_one(file, dialect, max_bytes)
    })
}

fn parse_one(file: &SqlFile, dialect: &Dialect, max_bytes: u64) -> ParsedFile {
    match catch_unwind(AssertUnwindSafe(|| {
        let sql = match std::fs::read_to_string(&file.abs_path) {
            Ok(sql) => sql,
            Err(e) => return ParsedFile::error(e.to_string()),
        };
        let meta = meta::parse_sql_comments(&sql);
        let parsed = match sql.len() as u64 > max_bytes {
            true => Err("over the size limit".to_owned()),
            false => dialect
                .parse(&sql, ParserOptions::default())
                .map(|parsed| with_selects(parsed, dialect))
                .map_err(|e| meta::strip_ansi(&e.to_string())),
        };
        let (ast, statements) = match parsed {
            Ok(parsed) => parsed,
            Err(error) => {
                let unparsed = writes::names_after_table(&sql)
                    .into_iter()
                    .map(|name| (name, Shape::unknown()));
                return ParsedFile {
                    meta,
                    shapes: unparsed.collect(),
                    // only `check` caps the size, and it needs no writes
                    writes: writes::words_if_writing(match sql.len() as u64 > max_bytes {
                        true => "",
                        false => &sql,
                    })
                    .into_iter()
                    .map(|name| (name, false))
                    .collect(),
                    ..ParsedFile::error(error)
                };
            }
        };
        if statements
            .iter()
            .flatten()
            .all(|&s| ast.is(s, Kind::Semicolon))
        {
            return ParsedFile {
                meta,
                body: Ok(Body::Empty),
                ..ParsedFile::error(String::new())
            };
        }
        let base_name = create_target_name(&ast, &statements);
        let fallback = file.id.clone();
        let found = defining(&ast, &statements, &fallback);
        let defines = found.as_ref().ok().map(|f| f.stmt);
        let writes = statements
            .iter()
            .flatten()
            .flat_map(|&s| {
                let (names, defines) = match writes::effect(&ast, s) {
                    Effect::None => (Vec::new(), false),
                    Effect::Writes(names) => {
                        // the CREATE TABLE (columns) of the INSERT which defines the table
                        let ddl = defines.is_some_and(|d| {
                            writes::is_ddl(&ast, s)
                                && create_target_of(&ast, s)
                                    .is_some_and(|t| inserts_into(&ast, d, &t))
                        });
                        (names, Some(s) == defines || ddl)
                    }
                    Effect::Unknown(names) => (names, false),
                };
                names.into_iter().map(move |name| (name, defines))
            })
            .collect();
        let created = created_names(&ast, &statements);
        let mut functions = functions_of(&ast, &statements);
        if statements
            .iter()
            .flatten()
            .any(|&s| reads_by_string(&ast, s))
        {
            let why = "it reads a table which a string names";
            functions.unseen = functions.unseen.or(Some(why));
        }
        let mut table_shapes = shapes(&ast, &statements);
        let mentions = mentioned_tables(&ast, &statements);
        for read in mentions.iter().filter(|r| !r.cte) {
            table_shapes.entry(read.resolve(|_| false)).or_default();
        }
        let found = match found {
            Ok(found) => found,
            Err(err) => {
                let pure = functions.only && !functions.names.is_empty();
                return ParsedFile {
                    base_name,
                    meta,
                    writes,
                    created,
                    functions,
                    shapes: table_shapes,
                    body: pure.then_some(Body::Functions).ok_or(err),
                };
            }
        };
        let Defining { stmt, reads, note } = found;
        let star_except = star_except(&ast, stmt);
        ParsedFile {
            base_name,
            meta,
            writes,
            created,
            functions,
            shapes: table_shapes,
            body: Ok(Body::Query(ParsedBody {
                ast,
                stmt,
                reads,
                star_except,
                mentions,
                note,
            })),
        }
    })) {
        Ok(res) => res,
        Err(payload) => ParsedFile::error(format!("panic: {}", panic_message(payload))),
    }
}

/// Whether the columns the file's table got are certain: a query, not an `INSERT`, names them
/// all, and the file leaves no doubt which table it is.
fn proves_columns(body: &ParsedBody, id: &str) -> bool {
    let ast = &body.ast;
    let create = ast.is(body.stmt, Kind::Create);
    let Some(mut query) = query_root(ast, body.stmt) else {
        return false;
    };
    if body.note.is_some() || !(create || query == body.stmt) {
        return false;
    }
    // `customers.sql` which reads `customers` reads another table than the one it makes
    let last = last_part(id);
    if !create && body.reads.iter().any(|r| !r.cte && r.table == last) {
        return false;
    }
    while ast.is_any(query, &[Kind::SetOperation, Kind::Subquery]) {
        let Some(inner) = ast.child(query, "this") else {
            return false;
        };
        query = inner;
    }
    // the name of anything else, such as `count(*)` or `explode(m)`, differs between engines
    let named = [
        Kind::Column,
        Kind::Dot,
        Kind::Alias,
        Kind::Aliases,
        Kind::Star,
    ];
    nodes(ast, query, "expressions")
        .into_iter()
        .all(|projection| ast.is_any(projection, &named))
}

/// Every table a statement of the file creates.
fn created_names(ast: &Ast, statements: &[Option<NodeId>]) -> Vec<String> {
    let mut names = Vec::new();
    for &stmt in statements.iter().flatten() {
        names.extend(create_target_of(ast, stmt));
        if ast.is(stmt, Kind::Cache) {
            names.extend(ast.child(stmt, "this").and_then(|t| table_name(ast, t)));
        }
        if ast.is(stmt, Kind::Command)
            && ["CREATE", "REPLACE"]
                .iter()
                .any(|v| ast.text(stmt, "this").eq_ignore_ascii_case(v))
        {
            names.extend(writes::words(ast.text(stmt, "expression")));
        }
        for node in ast.walk(stmt, true) {
            if ast.is_any(node, &[Kind::Into, Kind::AlterRename]) {
                names.extend(ast.child(node, "this").and_then(|t| table_name(ast, t)));
            }
        }
    }
    names
}

fn is_function(ast: &Ast, stmt: NodeId) -> bool {
    ast.is(stmt, Kind::Create)
        && ["FUNCTION", "MACRO", "TABLE FUNCTION"]
            .iter()
            .any(|k| ast.text(stmt, "kind").eq_ignore_ascii_case(k))
}

/// A function is known by the last part of its name: `p.ds.f` is also written as one quoted name.
fn function_name(name: &str) -> String {
    last_part(name).to_lowercase()
}

/// Every kind of quoted literal; a number is none.
fn is_string_literal(ast: &Ast, node: NodeId) -> bool {
    let quoted = [
        Kind::National,
        Kind::RawString,
        Kind::UnicodeString,
        Kind::ByteString,
        Kind::HexString,
        Kind::BitString,
        Kind::Heredoc,
    ];
    ast.is_string(node) || ast.is_any(node, &quoted)
}

/// Whether a statement calls what reads a table a string names, or runs SQL from a string.
pub(crate) fn reads_by_string(ast: &Ast, stmt: NodeId) -> bool {
    const CALLS: [&str; 8] = [
        "identifier",
        "table_changes",
        "query",
        "query_table",
        "query_to_xml",
        "query_to_xmlschema",
        "query_to_xml_and_xmlschema",
        "cursor_to_xml",
    ];
    ast.walk(stmt, true).any(|n| {
        ast.is(n, Kind::Anonymous)
            && CALLS
                .iter()
                .any(|f| ast.text(n, "this").eq_ignore_ascii_case(f))
    })
}

/// What the functions of a file read. A body counts as read only if it is SQL which was parsed.
fn functions_of(ast: &Ast, statements: &[Option<NodeId>]) -> Functions {
    let mut found = Functions {
        only: true,
        ..Functions::default()
    };
    let (mut uses, mut procedural) = (false, false);
    for &stmt in statements.iter().flatten() {
        if !is_function(ast, stmt) {
            let other = [
                Kind::Semicolon,
                Kind::Set,
                Kind::Use,
                Kind::Grant,
                Kind::Revoke,
                Kind::Comment,
                Kind::Drop,
            ];
            found.only &= ast.is_any(stmt, &other);
            uses |= ast.is(stmt, Kind::Use);
            // the rest of a BEGIN ... END body parses as statements of its own
            procedural |= ast.is_any(stmt, &[Kind::Command, Kind::EndStatement]);
            continue;
        }
        let mut name = ast.child(stmt, "this");
        if let Some(udf) = name.filter(|&n| ast.is(n, Kind::UserDefinedFunction)) {
            name = ast.child(udf, "this");
        }
        let mut unseen = None;
        match name {
            Some(name) => found.names.push(function_name(ast.name(name))),
            None => unseen = Some("a function without a name is not read"),
        }
        match ast.child(stmt, "expression") {
            // code in a language which is not read
            Some(body) if is_string_literal(ast, body) => {
                unseen = Some("a function body which is a string is not read");
            }
            body if body.is_none_or(|b| ast.is(b, Kind::Declare)) => {
                unseen = Some("a procedural function body is not read");
            }
            _ => {}
        }
        for node in ast.walk(stmt, true) {
            if ast.is(node, Kind::Command) {
                unseen = Some("a part of a function body is not parsed");
            }
            if !ast.is(node, Kind::Table) || Some(node) == name {
                continue;
            }
            // a table function reads what its arguments show, or nothing one can know of
            if ast
                .child(node, "this")
                .is_some_and(|t| ast.is(t, Kind::Identifier))
            {
                let read = raw_read(ast, node);
                if !read.cte {
                    found.reads.push(read);
                }
            }
        }
        found.unseen = found.unseen.or(unseen);
    }
    if found.names.is_empty() {
        return Functions::default();
    }
    if procedural {
        found.unseen = found
            .unseen
            .or(Some("a procedural function body is not read"));
    }
    // USE changes what the names mean
    if uses && !found.reads.is_empty() {
        found.unseen = found
            .unseen
            .or(Some("USE changes what the names in a function body mean"));
    }
    found
}

/// The words a file follows with `(`, as function names, with how often.
fn called_names(file: &SqlFile, dialect: &Dialect) -> HashMap<String, usize> {
    let sql = std::fs::read_to_string(&file.abs_path).unwrap_or_default();
    let tokens = dialect.tokenize(&sql).unwrap_or_default();
    let mut names = HashMap::new();
    for pair in tokens.windows(2) {
        if pair[1].token_type == TokenType::L_PAREN {
            *names.entry(function_name(&pair[0].text)).or_default() += 1;
        }
    }
    names
}

struct Calls {
    /// Per file: why its functions may read what is not seen.
    unseen: Vec<Option<String>>,
    /// `(function file, calling file)`, where the function reads or may read.
    links: BTreeSet<(usize, usize)>,
}

/// Follows the calls of the folder's functions, each file once. Calls match by name alone, which
/// only adds callers. A name no file of the folder defines reads nothing one can know of.
fn function_calls(files: &[SqlFile], parsed: &[ParsedFile], dialect: &Dialect) -> Calls {
    let mut found = Calls {
        unseen: parsed
            .iter()
            .map(|p| p.functions.unseen.map(str::to_owned))
            .collect(),
        links: BTreeSet::new(),
    };
    let mut defined: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut own: Vec<HashMap<&str, usize>> = vec![HashMap::new(); parsed.len()];
    for (i, file) in parsed.iter().take(files.len()).enumerate() {
        for name in &file.functions.names {
            defined.entry(name).or_default().push(i);
            *own[i].entry(name).or_default() += 1;
        }
    }
    if defined.is_empty() {
        return found;
    }
    // a function file, and the files which call one of its functions
    let mut calling: Vec<Vec<(usize, &str)>> = vec![Vec::new(); files.len()];
    let called = par_map(files, WORKER_STACK_BYTES, |f| called_names(f, dialect));
    for (caller, names) in called.iter().enumerate() {
        for (name, &count) in names {
            let Some((&name, by)) = defined.get_key_value(name.as_str()) else {
                continue;
            };
            for &function in by {
                // a file calls its own function if it names it more often than it defines it
                if function != caller || count > own[caller].get(name).copied().unwrap_or(0) {
                    calling[function].push((caller, name));
                }
            }
        }
    }
    let defines = |i: usize| !parsed[i].functions.names.is_empty();
    let mut live: Vec<bool> = (0..files.len())
        .map(|i| found.unseen[i].is_some() || !parsed[i].functions.reads.is_empty())
        .collect();
    let mut queue: Vec<usize> = (0..files.len()).filter(|&i| live[i]).collect();
    while let Some(function) = queue.pop() {
        for &(caller, _) in &calling[function] {
            if defines(caller) && !live[caller] {
                live[caller] = true;
                queue.push(caller);
            }
        }
    }
    let mut queue: VecDeque<usize> = (0..files.len())
        .filter(|&i| found.unseen[i].is_some())
        .collect();
    while let Some(function) = queue.pop_front() {
        for &(caller, name) in &calling[function] {
            if defines(caller) && found.unseen[caller].is_none() {
                let file = &files[function].rel_path;
                found.unseen[caller] = Some(format!("calls {name} in {file}, which is not read"));
                queue.push_back(caller);
            }
        }
    }
    for (function, callers) in calling.iter().enumerate() {
        if live[function] {
            found
                .links
                .extend(callers.iter().map(|&(caller, _)| (function, caller)));
        }
    }
    found
}

/// The table the file creates: the last one which is not temporary.
fn create_target_name(ast: &Ast, statements: &[Option<NodeId>]) -> Option<String> {
    statements
        .iter()
        .flatten()
        .copied()
        .filter(|&s| !writes::is_temporary(ast, s))
        .filter_map(|s| create_target_of(ast, s))
        .next_back()
}

/// Whether `stmt` is an INSERT into `target`.
fn inserts_into(ast: &Ast, stmt: NodeId, target: &str) -> bool {
    ast.is(stmt, Kind::Insert)
        && ast
            .child(stmt, "this")
            .and_then(|t| table_name(ast, t))
            .is_some_and(|name| same_table(&name, target))
}

/// The names the query gives its output, or `None` if not each column has one.
fn output_names(ast: &Ast, mut query: NodeId) -> Option<Vec<String>> {
    while ast.is_any(query, &[Kind::SetOperation, Kind::Subquery]) {
        query = ast.child(query, "this")?;
    }
    nodes(ast, query, "expressions")
        .into_iter()
        .map(|p| {
            let named = ast.is(p, Kind::Alias)
                || (ast.is(p, Kind::Column)
                    && !ast.child(p, "this").is_some_and(|c| ast.is(c, Kind::Star)));
            let name = if ast.is(p, Kind::Alias) {
                ast.alias(p)
            } else {
                ast.name(p)
            };
            named.then(|| name.to_lowercase())
        })
        .collect()
}

/// Why the columns of the table cannot be told from the names of the query: a column list, or an
/// INSERT, assigns by position, which is safe only if the names agree in order.
fn mapping_gap(
    ast: &Ast,
    statements: &[NodeId],
    stmt: NodeId,
    query: NodeId,
    target: &str,
) -> Option<String> {
    let listed = |node: NodeId| -> Option<Vec<String>> {
        let schema = ast
            .child(node, "this")
            .filter(|&t| ast.is(t, Kind::Schema))?;
        let columns = nodes(ast, schema, "expressions").into_iter();
        Some(columns.map(|c| ast.name(c).to_lowercase()).collect())
    };
    let columns = if ast.is(stmt, Kind::Create) {
        listed(stmt)?
    } else if ast.is(stmt, Kind::Insert) {
        let before = statements.iter().copied().take_while(|&s| s != stmt);
        let mut ddl = before.filter(|&s| {
            writes::is_ddl(ast, s) && create_target_of(ast, s).is_some_and(|n| n == target)
        });
        match (ddl.next(), ddl.next()) {
            (Some(ddl), None) if ast.child(stmt, "partition").is_none() => {
                listed(stmt).or_else(|| listed(ddl)).unwrap_or_default()
            }
            _ => return Some(format!("an INSERT alone does not define {target}")),
        }
    } else {
        return None;
    };
    (output_names(ast, query) != Some(columns))
        .then(|| format!("the columns of {target} may not be those of the query by position"))
}

pub(crate) struct Defining {
    pub(crate) stmt: NodeId,
    reads: Vec<RawRead>,
    /// Why the columns of `query` are not all the file says about the table.
    pub(crate) note: Option<String>,
}

/// The statement which defines the table of a file; `id` names the table if no CREATE does.
/// The statements with `PIVOT t ON ..` and `UNPIVOT t ON ..` read as the `SELECT` each stands for.
pub(crate) fn with_selects(
    (mut ast, mut statements): (Ast, Vec<Option<NodeId>>),
    dialect: &Dialect,
) -> (Ast, Vec<Option<NodeId>>) {
    for statement in statements.iter_mut().flatten() {
        *statement = select_of_pivots(&mut ast, *statement, dialect);
    }
    (ast, statements)
}

pub(crate) fn defining(
    ast: &Ast,
    statements: &[Option<NodeId>],
    id: &str,
) -> Result<Defining, String> {
    let created = create_target_name(ast, statements);
    let statements: Vec<NodeId> = statements
        .iter()
        .flatten()
        .copied()
        .filter(|&s| !ast.is(s, Kind::Semicolon))
        .collect();
    let target = created
        .clone()
        .unwrap_or_else(|| id.split(" (").next().unwrap_or(id).to_owned());
    let queries = || {
        statements
            .iter()
            .copied()
            .filter(|&s| !is_function(ast, s))
            .filter_map(|s| query_root(ast, s).map(|q| (s, q)))
    };
    let temporary = |s| writes::is_temporary(ast, s);
    let found = if created.is_some() {
        queries()
            .rfind(|&(s, _)| !temporary(s) && create_target_of(ast, s).as_ref() == Some(&target))
            .or_else(|| queries().rfind(|&(s, _)| inserts_into(ast, s, &target)))
    } else {
        // a temporary view only if there is nothing else
        queries()
            .rfind(|&(s, _)| !temporary(s))
            .or_else(|| queries().next_back())
    };
    let (stmt, query) = found.ok_or("no query statement found")?;

    let local: HashSet<String> = statements
        .iter()
        .filter_map(|&s| {
            if ast.is(s, Kind::Cache) {
                ast.child(s, "this").and_then(|t| table_name(ast, t))
            } else {
                create_target_of(ast, s)
            }
        })
        .filter(|name| *name != target)
        .collect();
    let reads = extract_reads(ast, stmt, query);
    let reads_local = !local.is_empty()
        && reads.iter().any(|r| {
            let parts = [r.catalog.as_deref(), r.db.as_deref(), Some(&r.table)];
            local.contains(&parts.into_iter().flatten().collect::<Vec<_>>().join("."))
        });
    let global_temp = reads.iter().any(|r| r.db.as_deref() == Some("global_temp"));
    let note = if reads_local || global_temp {
        Some("reads a table which the same file creates".to_owned())
    } else if statements.iter().any(|&s| ast.is(s, Kind::Use)) {
        Some("the file holds a USE, which changes what names mean".to_owned())
    } else if temporary(stmt) {
        Some("the file holds only a temporary view".to_owned())
    } else if created.is_none() && queries().filter(|&(s, _)| !temporary(s)).count() > 1 {
        Some("the file holds several queries and none creates the table".to_owned())
    } else {
        mapping_gap(ast, &statements, stmt, query, &target)
    };
    Ok(Defining { stmt, reads, note })
}

/// The tables named by any statement, except the ones a CREATE makes.
pub(crate) fn mentioned_tables(ast: &Ast, statements: &[Option<NodeId>]) -> Vec<RawRead> {
    let mut out = Vec::new();
    for &stmt in statements.iter().flatten() {
        let mut created = ast
            .is(stmt, Kind::Create)
            .then(|| ast.child(stmt, "this"))
            .flatten();
        if let Some(schema) = created.filter(|&c| ast.is(c, Kind::Schema)) {
            created = ast.child(schema, "this");
        }
        for node in ast.walk(stmt, true) {
            if Some(node) != created && ast.is(node, Kind::Table) && !ast.name(node).is_empty() {
                out.push(raw_read(ast, node));
            }
        }
    }
    out
}

fn create_target_of(ast: &Ast, stmt: NodeId) -> Option<String> {
    if !ast.is(stmt, Kind::Create) {
        return None;
    }
    let kind = ast.text(stmt, "kind").to_ascii_uppercase();
    if !matches!(kind.as_str(), "TABLE" | "VIEW") {
        return None;
    }
    table_name(ast, ast.child(stmt, "this")?)
}

pub(crate) fn query_root(ast: &Ast, stmt: NodeId) -> Option<NodeId> {
    let mut q = stmt;
    if ast.is_any(stmt, &[Kind::Create, Kind::Insert]) {
        q = ast.child(stmt, "expression")?;
    }
    while ast.is(q, Kind::Subquery)
        && ast.alias(q).is_empty()
        && let Some(inner) = ast.child(q, "this")
    {
        q = inner;
    }
    ast.is_any(q, &[Kind::Select, Kind::SetOperation])
        .then_some(q)
}

pub(crate) fn raw_read(ast: &Ast, table: NodeId) -> RawRead {
    let part = |key| Some(ast.text(table, key).to_lowercase()).filter(|p| !p.is_empty());
    RawRead {
        catalog: part("catalog"),
        db: part("db"),
        table: ast.name(table).to_lowercase(),
        cte: part("catalog").is_none() && cte_of(ast, table).is_some(),
    }
}

fn extract_reads(ast: &Ast, stmt: NodeId, query: NodeId) -> Vec<RawRead> {
    let mut roots = vec![query];
    if query != stmt
        && let Some(with) = ast.child(stmt, "with_")
    {
        roots.push(with);
    }
    let mut reads = Vec::new();
    for root in roots {
        for node in ast.walk(root, true) {
            if !ast.is(node, Kind::Table) {
                continue;
            }
            if !ast
                .child(node, "this")
                .is_some_and(|t| ast.is(t, Kind::Identifier))
            {
                continue;
            }
            if ast.name(node).is_empty() {
                continue;
            }
            let read = raw_read(ast, node);
            if read.cte {
                continue;
            }
            reads.push(read);
        }
    }
    reads
}

struct AnalyzedFile {
    schema: Arc<TableSchema>,
    columns: Vec<ColumnInfo>,
    edges: Vec<String>,
    ext_tables: Vec<String>,
    ext_source_cols: Vec<(String, String)>,
}

fn build_analyzed_file(
    out_cols: Vec<OutputColumn>,
    file_id: &str,
    file_ids: &HashSet<String>,
    table_reads: &BTreeSet<String>,
    note: Option<&str>,
    guessed: &BTreeSet<String>,
) -> AnalyzedFile {
    let names = out_cols.iter().map(|c| c.name.as_str());
    let schema = Arc::new(table_schema(names, true));

    let mut edges = Vec::with_capacity(table_reads.len() + 2);
    let mut ext_tables = Vec::new();
    for read_id in table_reads {
        if read_id != file_id {
            edges.push(read_id.clone());
            if !file_ids.contains(read_id) {
                ext_tables.push(read_id.clone());
            }
        }
    }

    let mut resolved_cache: HashMap<(Option<String>, Option<String>, String), String> =
        HashMap::new();
    let mut ext_source_cols = Vec::new();
    let columns = out_cols
        .into_iter()
        .map(|col| {
            let mut sources = Vec::with_capacity(col.sources.len());
            let dedup_src = col.sources.len() > 1;
            let mut seen_src = if dedup_src {
                HashSet::with_capacity(col.sources.len())
            } else {
                HashSet::new()
            };
            for src in col.sources {
                let key = (src.catalog, src.db, src.table);
                let src_table = if let Some(cached) = resolved_cache.get(&key) {
                    cached.clone()
                } else {
                    let resolved =
                        resolve_table_id(key.0.as_deref(), key.1.as_deref(), &key.2, |id| {
                            file_ids.contains(id)
                        });
                    if resolved != file_id {
                        edges.push(resolved.clone());
                    }
                    resolved_cache.insert(key, resolved.clone());
                    resolved
                };
                if !file_ids.contains(&src_table) {
                    ext_source_cols.push((src_table.clone(), src.column.clone()));
                }
                if !dedup_src || seen_src.insert((src_table.clone(), src.column.clone())) {
                    sources.push(ColumnSource {
                        table: src_table,
                        column: src.column,
                    });
                }
            }
            let mut unresolved = Vec::new();
            if !col.unresolved.is_empty() {
                let mut seen_gap = HashSet::with_capacity(col.unresolved.len());
                for gap in col.unresolved {
                    let msg = gap.to_string();
                    if seen_gap.insert(msg.clone()) {
                        unresolved.push(msg);
                    }
                }
            }
            if let Some(note) = note {
                unresolved.push(note.to_owned());
            }
            if !guessed.is_empty()
                && let Some(s) = sources.iter().find(|s| guessed.contains(&s.table))
            {
                unresolved.push(format!(
                    "the catalog of {} is assumed to be the one of its file",
                    s.table
                ));
            }
            ColumnInfo {
                name: col.name,
                sources,
                unresolved,
            }
        })
        .collect();

    AnalyzedFile {
        schema,
        columns,
        edges,
        ext_tables,
        ext_source_cols,
    }
}

fn analyze_one(
    ast: Ast,
    stmt: NodeId,
    dialect: &Dialect,
    schemas: &[(&str, Arc<TableSchema>)],
) -> Result<Vec<OutputColumn>, String> {
    match catch_unwind(AssertUnwindSafe(|| {
        partial_lineage_of(ast, stmt, dialect, |catalog, db, table| {
            lookup_schema(schemas, catalog, db, table)
        })
    })) {
        Ok(Ok(found)) => Ok(found.columns),
        Ok(Err(err)) => Err(meta::strip_ansi(&err.to_string())),
        Err(payload) => Err(format!("panic: {}", panic_message(payload))),
    }
}

fn lookup_schema(
    schemas: &[(&str, Arc<TableSchema>)],
    catalog: Option<&str>,
    db: Option<&str>,
    table: &str,
) -> Option<TableSchema> {
    by_name(catalog, db, table, |key| {
        schemas
            .binary_search_by(|entry| entry.0.cmp(key))
            .ok()
            .map(|i| schemas[i].1.as_ref().clone())
    })
}

/// What `get` knows a source as: by `catalog.db.table`, else by `db.table`; by the table alone
/// only if nothing qualifies it.
pub(crate) fn by_name<T>(
    catalog: Option<&str>,
    db: Option<&str>,
    table: &str,
    get: impl Fn(&str) -> Option<T>,
) -> Option<T> {
    let get = |key: String| get(&key.to_lowercase());
    match (catalog, db) {
        (Some(cat), Some(d)) => {
            get(format!("{cat}.{d}.{table}")).or_else(|| get(format!("{d}.{table}")))
        }
        (None, Some(d)) => get(format!("{d}.{table}")),
        (None, None) => get(table.to_owned()),
        (Some(_), None) => None,
    }
}

pub(crate) fn resolve_table_id(
    catalog: Option<&str>,
    db: Option<&str>,
    table: &str,
    has_file: impl Fn(&str) -> bool,
) -> String {
    let full = match (catalog, db) {
        (Some(cat), Some(d)) => format!("{cat}.{d}.{table}").to_lowercase(),
        (Some(cat), None) => format!("{cat}.{table}").to_lowercase(),
        (None, Some(d)) => format!("{d}.{table}").to_lowercase(),
        (None, None) => table.to_lowercase(),
    };
    if has_file(&full) {
        return full;
    }
    if let Some(d) = db {
        let db_table = format!("{d}.{table}").to_lowercase();
        if has_file(&db_table) {
            return db_table;
        }
    }
    full
}

pub(crate) fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_owned()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else {
        "unknown panic".to_owned()
    }
}
