use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use ferrosql::ast::{Ast, Kind, NodeId};
use ferrosql::check::DiagnosticKind;
use ferrosql::dialects::{Dialect, NormalizationStrategy};
use ferrosql::errors::SqlglotError;
use ferrosql::generator::GeneratorOptions;
use ferrosql::optimizer::normalize_identifiers::normalize_identifiers;
use ferrosql::optimizer::schema::{Mapping, MappingSchema, SchemaHost};
use ferrosql::optimizer::{Options as OptimizerOptions, RULES, Rule, optimize as run_optimize};
use ferrosql::parser::ParserOptions;
use ferrosql::partial_lineage::TableSchema;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::service::NotificationContext;
use rmcp::{Peer, RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::analyze::{self, ColumnSource, LineageGraph, Summary, TableSummary};
use crate::index::{MAX_IMPACT_ENTRIES, next_offset, page};
use crate::mcp_roots::{self, FolderSource};
use crate::trace::find_column;
use crate::usage::{self, UsedBy, UsedByUnknown};

const DEFAULT_TABLES_LIMIT: usize = 100;
const MAX_TABLES_LIMIT: usize = 500;
const DEFAULT_DUPLICATES_LIMIT: usize = 20;
const MAX_DUPLICATES_LIMIT: usize = 100;
const MAX_DUP_OCCURRENCES: usize = 20;

type DuplicateInputs = (Dialect, Vec<(String, String, PathBuf)>);
const MAX_DUP_SQL_BYTES: usize = 2048;
const MIN_DUP_SQL_BYTES: usize = 40;
const MAX_SQL_BYTES: usize = 48 * 1024;
const MAX_RESULT_BYTES: usize = 64 * 1024;
const MAX_SNIPPET_BYTES: usize = 200;
const MAX_PATH_DEPTH: usize = 32;
const MAX_PATHS_COLUMN: usize = 50;
const MAX_PATHS_TABLE: usize = 10;
const MAX_DFS_STEPS: usize = 2000;

#[derive(Deserialize, JsonSchema)]
struct TablesParams {
    /// Optional case-insensitive substring filter matched against table id or layer.
    #[serde(default)]
    filter: Option<String>,
    /// Matching tables to skip: pass `next_offset` of the previous answer.
    #[serde(default)]
    offset: Option<usize>,
    /// Maximum number of tables to return (default 100, max 500).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct LineageParams {
    /// Table ID as returned by `tables`.
    table: String,
    /// Optional column name to trace upstream and downstream column paths.
    #[serde(default)]
    column: Option<String>,
    /// Without `column`: columns to skip, pass `next_offset` of the previous answer.
    #[serde(default)]
    offset: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct SqlParams {
    /// Table ID as returned by `tables`.
    table: String,
    /// Bytes of the file to skip: pass `next_offset` of the previous answer.
    #[serde(default)]
    offset: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct TraceParams {
    /// Table ID as returned by `tables`.
    table: String,
    /// Column name to trace upstream with transformation SQL and direct consumers.
    column: String,
}

#[derive(Deserialize, JsonSchema)]
struct DuplicatesParams {
    /// Duplicate groups to skip: pass `next_offset` of the previous answer.
    #[serde(default)]
    offset: Option<usize>,
    /// Occurrences to skip in each group, of which at most 20 are listed: pass the group's
    /// `next_occurrence_offset`, with its position as `offset` and `limit` 1.
    #[serde(default)]
    occurrence_offset: Option<usize>,
    /// Maximum number of duplicate groups to return (default 20, max 100).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct SummaryParams {
    /// Entries of `error_tables`, `ambiguous_names`, `write_gaps`, `hook_files` and `notebook_gaps`
    /// to skip: pass `next_offset` of the previous answer.
    #[serde(default)]
    offset: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct CheckParams {
    /// SQL query to validate against the folder's known tables and columns.
    sql: String,
    /// Input SQL dialect name (defaults to the server's configured dialect).
    #[serde(default)]
    read: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct TranspileParams {
    /// SQL text to transpile.
    sql: String,
    /// Source SQL dialect name (defaults to the server's configured dialect).
    #[serde(default)]
    read: Option<String>,
    /// Target SQL dialect name (e.g. "duckdb", "postgres", "snowflake", "bigquery", "tsql").
    write: String,
    /// Pretty-print generated SQL (default false).
    #[serde(default)]
    pretty: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
struct ImpactParams {
    /// Table ID as returned by `tables`.
    table: String,
    /// Optional column name to compute column-level downstream blast radius and `used_by`.
    #[serde(default)]
    column: Option<String>,
    /// Maximum hop depth to traverse downstream (default 16, max 32).
    #[serde(default)]
    max_depth: Option<usize>,
    /// Entries of each list to skip: pass `next_offset` of the previous answer.
    #[serde(default)]
    offset: Option<usize>,
    /// Maximum entries of each list to return (default and max 500).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct SearchParams {
    /// Case-insensitive substring query searched across table ids, column names, and SQL files.
    query: String,
    /// Matches of each category to skip: pass `next_offset` of the previous answer.
    #[serde(default)]
    offset: Option<usize>,
    /// Maximum matches per category (default 25, max 100).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct OptimizeParams {
    /// SQL query to optimize against the folder's known table schemas.
    sql: String,
    /// SQL dialect name for parsing and generating (defaults to the server's configured dialect).
    #[serde(default)]
    dialect: Option<String>,
    /// Pretty-print the optimized SQL (default false).
    #[serde(default)]
    pretty: Option<bool>,
}

#[derive(Serialize)]
struct OptimizeResponse {
    dialect: String,
    sql: String,
    truncated: bool,
}

#[derive(Serialize)]
struct ReloadResponse {
    folder: String,
    dialect: String,
    files: usize,
    tables: usize,
    columns: usize,
    unresolved: usize,
    errors: usize,
    seconds: f64,
}

#[derive(Serialize)]
struct TablesResponse {
    total: usize,
    returned: usize,
    offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    truncated: bool,
    tables: Vec<TableSummary>,
}

#[derive(Serialize)]
struct ColumnLineageResponse {
    table: String,
    column: String,
    unresolved: Vec<String>,
    upstream_paths: Vec<Vec<ColumnSource>>,
    downstream_paths: Vec<Vec<ColumnSource>>,
    used_by: Vec<UsedBy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    used_by_unknown: Vec<UsedByUnknown>,
    truncated: bool,
}

#[derive(Serialize)]
struct ColumnSummaryLineage {
    name: String,
    unresolved: Vec<String>,
    upstream_paths: Vec<Vec<ColumnSource>>,
    downstream_paths: Vec<Vec<ColumnSource>>,
    used_by: Vec<UsedBy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    used_by_unknown: Vec<UsedByUnknown>,
}

#[derive(Serialize)]
struct TableLineageResponse {
    id: String,
    layer: String,
    file: Option<String>,
    error: Option<String>,
    upstream_tables: Vec<String>,
    downstream_tables: Vec<String>,
    /// What may read any of the columns, listed once.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    used_by_unknown: Vec<UsedByUnknown>,
    columns: Vec<ColumnSummaryLineage>,
    total_columns: usize,
    offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    truncated: bool,
}

#[derive(Serialize)]
struct SqlResponse {
    table: String,
    file: String,
    sql: String,
    offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    truncated: bool,
}

#[derive(Clone, Serialize)]
struct DuplicateOccurrence {
    table: String,
    file: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Clone, Serialize)]
struct DuplicateGroup {
    files: usize,
    sql: String,
    sql_truncated: bool,
    total_occurrences: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_occurrence_offset: Option<usize>,
    occurrences: Vec<DuplicateOccurrence>,
}

#[derive(Serialize)]
struct DuplicatesResponse {
    total: usize,
    returned: usize,
    offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    truncated: bool,
    duplicates: Vec<DuplicateGroup>,
}

#[derive(Serialize)]
pub(crate) struct CheckDiagnostic {
    kind: &'static str,
    pub(crate) is_error: bool,
    start: usize,
    end: usize,
    line: usize,
    col: usize,
    snippet: String,
    message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    suggestions: Vec<String>,
}

#[derive(Serialize)]
struct CheckResponse {
    ok: bool,
    diagnostics: Vec<CheckDiagnostic>,
    truncated: bool,
}

#[derive(Serialize)]
struct TranspileResponse {
    read: String,
    write: String,
    statements: Vec<String>,
    truncated: bool,
}

#[derive(Clone, Copy)]
enum Direction {
    Upstream,
    Downstream,
}

struct PathCollector {
    paths: Vec<Vec<ColumnSource>>,
    truncated: bool,
    max_paths: usize,
    steps: usize,
}

struct GraphState {
    folder: Option<PathBuf>,
    graph: LineageGraph,
    optimizer: Optimizer,
    duplicates: Arc<OnceLock<Vec<DuplicateGroup>>>,
}

impl GraphState {
    fn new(graph: LineageGraph, folder: Option<PathBuf>) -> Self {
        Self {
            folder,
            graph,
            optimizer: Optimizer::default(),
            duplicates: Arc::new(OnceLock::new()),
        }
    }

    fn neighbors(&self, table: &str, column: &str, dir: Direction) -> Vec<ColumnSource> {
        match dir {
            Direction::Upstream => self
                .graph
                .table(table)
                .and_then(|t| find_column(t, column))
                .map_or_else(Vec::new, |c| c.sources.clone()),
            Direction::Downstream => self
                .graph
                .rev_columns()
                .get(&(table.to_owned(), column.to_lowercase()))
                .map_or_else(Vec::new, |targets| {
                    targets
                        .iter()
                        .map(|(t, c)| ColumnSource {
                            table: t.clone(),
                            column: c.clone(),
                        })
                        .collect()
                }),
        }
    }

    fn collect_paths(
        &self,
        table: &str,
        column: &str,
        dir: Direction,
        max_paths: usize,
    ) -> (Vec<Vec<ColumnSource>>, bool) {
        let first_hops = self.neighbors(table, column, dir);
        if first_hops.is_empty() {
            return (Vec::new(), false);
        }
        let mut out = PathCollector {
            paths: Vec::new(),
            truncated: false,
            max_paths,
            steps: 0,
        };
        let mut stack = vec![ColumnSource {
            table: table.to_owned(),
            column: column.to_owned(),
        }];
        let mut visited = HashSet::new();
        visited.insert((table.to_owned(), column.to_lowercase()));
        for hop in first_hops {
            self.dfs_paths(hop, dir, &mut stack, &mut visited, &mut out);
            if out.truncated {
                break;
            }
        }
        (out.paths, out.truncated)
    }

    fn dfs_paths(
        &self,
        node: ColumnSource,
        dir: Direction,
        stack: &mut Vec<ColumnSource>,
        visited: &mut HashSet<(String, String)>,
        out: &mut PathCollector,
    ) {
        if out.paths.len() >= out.max_paths || out.steps >= MAX_DFS_STEPS {
            out.truncated = true;
            return;
        }
        out.steps += 1;

        let key = (node.table.clone(), node.column.to_lowercase());
        if !visited.insert(key.clone()) {
            if stack.len() >= 2 {
                out.paths.push(stack.clone());
            }
            return;
        }
        stack.push(node.clone());

        let nexts = if stack.len() >= MAX_PATH_DEPTH {
            out.truncated = true;
            Vec::new()
        } else {
            self.neighbors(&node.table, &node.column, dir)
        };

        if nexts.is_empty() {
            out.paths.push(stack.clone());
        } else {
            let mut expanded = false;
            for next in nexts {
                let next_key = (next.table.clone(), next.column.to_lowercase());
                if visited.contains(&next_key) {
                    continue;
                }
                expanded = true;
                self.dfs_paths(next, dir, stack, visited, out);
                if out.truncated {
                    break;
                }
            }
            if !expanded {
                out.paths.push(stack.clone());
            }
        }

        stack.pop();
        visited.remove(&key);
    }

    /// The message for an id which names no table, with ids it may mean.
    fn unknown_table(&self, id: &str) -> String {
        let name = id.to_lowercase();
        let name = name.strip_suffix(".sql").unwrap_or(&name);
        let name = name.rsplit(['.', '/', '\\']).next().unwrap_or(name);
        let mut near: Vec<&str> = self
            .graph
            .tables()
            .keys()
            .filter(|k| !name.is_empty() && k.to_lowercase().contains(name))
            .map(String::as_str)
            .collect();
        let label = if near.is_empty() {
            near = self.graph.tables().keys().map(String::as_str).collect();
            "valid ids include"
        } else {
            "did you mean"
        };
        near.truncate(10);
        format!("unknown table: {id}; {label}: {}", near.join(", "))
    }

    fn duplicate_inputs(&self) -> Option<DuplicateInputs> {
        let dialect = Dialect::get_or_raise(self.graph.dialect()).ok()?;
        let mut files: Vec<(String, String, PathBuf)> = self
            .graph
            .tables()
            .keys()
            .filter_map(|id| {
                let (rel, abs) = self.graph.sql_file(id)?;
                Some((id.clone(), rel.to_owned(), abs.to_path_buf()))
            })
            .collect();
        files.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        Some((dialect, files))
    }
}

struct McpState {
    source: FolderSource,
    dialect: String,
    current: RwLock<Option<Arc<GraphState>>>,
    scan_lock: tokio::sync::Mutex<()>,
    reloading: AtomicBool,
    roots_dirty: AtomicBool,
}

struct FlagGuard<'a>(&'a AtomicBool);

impl Drop for FlagGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct LineageMcp {
    state: Arc<McpState>,
    tool_router: ToolRouter<Self>,
}

impl LineageMcp {
    pub fn new(graph: LineageGraph) -> Self {
        let dialect = graph.dialect().to_owned();
        let initial = Arc::new(GraphState::new(graph, None));
        Self {
            state: Arc::new(McpState {
                source: FolderSource::Static,
                dialect,
                current: RwLock::new(Some(initial)),
                scan_lock: tokio::sync::Mutex::new(()),
                reloading: AtomicBool::new(false),
                roots_dirty: AtomicBool::new(false),
            }),
            tool_router: Self::tool_router(),
        }
    }

    fn deferred(source: FolderSource, dialect: String) -> Self {
        Self {
            state: Arc::new(McpState {
                source,
                dialect,
                current: RwLock::new(None),
                scan_lock: tokio::sync::Mutex::new(()),
                reloading: AtomicBool::new(false),
                roots_dirty: AtomicBool::new(false),
            }),
            tool_router: Self::tool_router(),
        }
    }

    pub fn from_folder(folder: &Path) -> Result<Self, String> {
        Self::from_folder_with_dialect(folder, analyze::DEFAULT_DIALECT)
    }

    pub fn from_folder_with_dialect(folder: &Path, dialect: &str) -> Result<Self, String> {
        let canon = canonical_dir(folder)?;
        let (graph, _) = analyze::analyze_with_dialect(&canon, dialect)?;
        let dialect = graph.dialect().to_owned();
        let initial = Arc::new(GraphState::new(graph, Some(canon.clone())));
        Ok(Self {
            state: Arc::new(McpState {
                source: FolderSource::Fixed(canon),
                dialect,
                current: RwLock::new(Some(initial)),
                scan_lock: tokio::sync::Mutex::new(()),
                reloading: AtomicBool::new(false),
                roots_dirty: AtomicBool::new(false),
            }),
            tool_router: Self::tool_router(),
        })
    }

    fn current_graph(&self) -> Option<Arc<GraphState>> {
        self.state
            .current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn scan_and_install(
        &self,
        folder: PathBuf,
    ) -> Result<(Arc<GraphState>, Summary), String> {
        let dialect = self.state.dialect.clone();
        let scan_folder = folder.clone();
        let (graph, summary) = tokio::task::spawn_blocking(move || {
            analyze::analyze_with_dialect(&scan_folder, &dialect)
        })
        .await
        .map_err(|e| format!("failed to scan folder {}: {e}", folder.display()))??;
        eprintln!(
            "ferrosql-lineage mcp: dialect={} files={} tables={} columns={} unresolved={} errors={} seconds={:.2}",
            graph.dialect(),
            summary.files,
            summary.tables,
            summary.columns,
            summary.unresolved,
            summary.errors,
            summary.seconds
        );
        let next = Arc::new(GraphState::new(graph, Some(folder)));
        *self
            .state
            .current
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&next));
        Ok((next, summary))
    }

    async fn ensure_loaded(
        &self,
        peer: Option<&Peer<RoleServer>>,
    ) -> Result<Arc<GraphState>, String> {
        if !self.state.roots_dirty.load(Ordering::Acquire)
            && let Some(state) = self.current_graph()
        {
            return Ok(state);
        }
        let _guard = self.state.scan_lock.lock().await;
        if !self.state.roots_dirty.load(Ordering::Acquire)
            && let Some(state) = self.current_graph()
        {
            return Ok(state);
        }
        let folder = mcp_roots::resolve_folder(&self.state.source, peer).await?;
        let was_dirty = self.state.roots_dirty.swap(false, Ordering::AcqRel);
        if was_dirty
            && let Some(existing) = self.current_graph()
            && existing.folder.as_deref() == Some(folder.as_path())
        {
            return Ok(existing);
        }
        self.scan_and_install(folder).await.map(|(state, _)| state)
    }

    async fn refresh_from_roots(&self, peer: &Peer<RoleServer>) {
        if !matches!(self.state.source, FolderSource::Auto { .. }) {
            return;
        }
        self.state.roots_dirty.store(true, Ordering::Release);
        let _dirty = FlagGuard(&self.state.roots_dirty);
        let _guard = self.state.scan_lock.lock().await;
        let Ok(folder) = mcp_roots::resolve_folder(&self.state.source, Some(peer)).await else {
            return;
        };
        let unchanged = self
            .current_graph()
            .and_then(|g| g.folder.clone())
            .is_some_and(|existing| existing == folder);
        if !unchanged {
            let _ = self.scan_and_install(folder).await;
        }
    }

    fn compute_duplicates(
        dialect: &Dialect,
        files: &[(String, String, PathBuf)],
    ) -> Vec<DuplicateGroup> {
        let per_file: Vec<Vec<(String, String, DuplicateOccurrence)>> =
            analyze::par_map(files, analyze::WORKER_STACK_BYTES, |(table, rel, abs)| {
                extract_file_nodes(table, rel, abs, dialect)
            });

        // the spelling of a group is that of its first file
        let mut grouped: BTreeMap<String, (String, Vec<DuplicateOccurrence>)> = BTreeMap::new();
        for items in per_file {
            for (key, shown, occ) in items {
                let group = grouped.entry(key).or_insert_with(|| (shown, Vec::new()));
                group.1.push(occ);
            }
        }

        let mut out: Vec<DuplicateGroup> = grouped
            .into_values()
            .filter_map(|(sql, occs)| {
                let file_count = occs
                    .iter()
                    .map(|o| o.file.as_str())
                    .collect::<BTreeSet<_>>()
                    .len();
                if file_count < 2 {
                    return None;
                }
                let (capped, sql_truncated) = truncate_utf8(&sql, MAX_DUP_SQL_BYTES);
                Some(DuplicateGroup {
                    files: file_count,
                    sql: capped.to_owned(),
                    sql_truncated,
                    total_occurrences: occs.len(),
                    next_occurrence_offset: None,
                    occurrences: occs,
                })
            })
            .collect();

        out.sort_by(|a, b| {
            b.files
                .cmp(&a.files)
                .then_with(|| b.sql.len().cmp(&a.sql.len()))
                .then_with(|| a.sql.cmp(&b.sql))
        });
        out
    }
}

#[tool_router]
impl LineageMcp {
    #[tool(
        description = "List analyzed tables with their ids, layer, column counts, unresolved counts, errors, and metadata. Covers the SQL files of the folder and the source tables they read. `total` counts every match; while `next_offset` is present, call again with it as `offset`.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn tables(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<TablesParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        let limit = params
            .limit
            .unwrap_or(DEFAULT_TABLES_LIMIT)
            .clamp(1, MAX_TABLES_LIMIT);
        let offset = params.offset.unwrap_or(0);
        let needle = params
            .filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let mut matched = Vec::new();
        for t in state.graph.summaries() {
            if let Some(q) = &needle
                && !t.id.to_lowercase().contains(q)
                && !t.layer.to_lowercase().contains(q)
            {
                continue;
            }
            matched.push(t);
        }

        let total = matched.len();
        page(&mut matched, offset, limit);
        let next = next_offset(offset, &[(matched.len(), total)]);
        let mut resp = TablesResponse {
            total,
            returned: matched.len(),
            offset,
            next_offset: next,
            truncated: next.is_some() || offset > 0,
            tables: matched,
        };
        let text = fit_json(&mut resp, |r| {
            let Some(len) = shorter(&[r.tables.len()]) else {
                return false;
            };
            r.tables.truncate(len);
            r.returned = r.tables.len();
            r.next_offset = next_offset(r.offset, &[(r.returned, r.total)]);
            r.truncated = true;
            true
        });
        ok_text(text)
    }

    #[tool(
        description = "Upstream and downstream table and column lineage. Paths follow values into output columns; `used_by` lists where other files read a column in WHERE, JOIN, GROUP BY, window and other non-output positions, so renaming or unused-column questions need both. `used_by_unknown` lists places which cannot be determined; do not treat them as unused. Without `column`, the `used_by_unknown` next to `columns` applies to every column, and while `next_offset` is present more columns follow: call again with it as `offset`. Where `truncated` cuts `used_by`, `used_by_unknown` or downstream paths, `impact` of the column pages through all of them; for cut upstream paths, `trace` lists the sources of each step. Scope & Coverage: static analysis of the folder's SQL files and notebooks (read at table level) only; check `unresolved`, `used_by_unknown`, `coverage`, and consumers outside the folder before dropping or renaming columns.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn lineage(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<LineageParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        let Some(table) = state.graph.table(&params.table) else {
            return tool_error(state.unknown_table(&params.table));
        };

        if let Some(col_name) = params.column.as_deref() {
            let Some(col) = find_column(table, col_name)
                .cloned()
                .or_else(|| usage::unlisted_column(&state.graph, &table.id, col_name))
            else {
                return tool_error(format!(
                    "unknown column '{}' on table '{}'",
                    col_name, table.id
                ));
            };
            let max = MAX_PATHS_COLUMN;
            let (upstream_paths, up_trunc) =
                state.collect_paths(&table.id, &col.name, Direction::Upstream, max);
            let (downstream_paths, down_trunc) =
                state.collect_paths(&table.id, &col.name, Direction::Downstream, max);
            let (used_by, used_by_unknown, cut) =
                usage::used_by(&state.graph, &table.id, &col.name);
            let mut resp = ColumnLineageResponse {
                used_by,
                used_by_unknown,
                table: table.id.clone(),
                column: col.name.clone(),
                unresolved: col.unresolved.clone(),
                upstream_paths,
                downstream_paths,
                truncated: up_trunc || down_trunc || cut,
            };
            let text = fit_json(&mut resp, |r| {
                let popped = if r.upstream_paths.len() >= r.downstream_paths.len() {
                    r.upstream_paths.pop().is_some()
                } else {
                    r.downstream_paths.pop().is_some()
                };
                let popped = popped || r.used_by.pop().is_some();
                if popped {
                    r.truncated = true;
                }
                popped
            });
            return ok_text(text);
        }

        let mut upstream_tables = BTreeSet::new();
        let mut downstream_tables = BTreeSet::new();
        if let Some(hood) = state.graph.neighborhood(&table.id, 1, 1) {
            for edge in hood.edges {
                if edge.to == table.id {
                    upstream_tables.insert(edge.from.clone());
                }
                if edge.from == table.id {
                    downstream_tables.insert(edge.to);
                }
            }
        }

        let max = MAX_PATHS_TABLE;
        let mut shared = usage::table_unknown(&state.graph, &table.id);
        let mut truncated = shared.len() > usage::MAX_USES;
        shared.truncate(usage::MAX_USES);
        let offset = params.offset.unwrap_or(0);
        let columns: Vec<ColumnSummaryLineage> = table
            .columns
            .iter()
            .skip(offset)
            .take(MAX_IMPACT_ENTRIES)
            .map(|col| {
                let (upstream_paths, up_t) =
                    state.collect_paths(&table.id, &col.name, Direction::Upstream, max);
                let (downstream_paths, down_t) =
                    state.collect_paths(&table.id, &col.name, Direction::Downstream, max);
                truncated |= up_t || down_t;
                let (used_by, mut used_by_unknown, cut) =
                    usage::used_by(&state.graph, &table.id, &col.name);
                truncated |= cut;
                used_by_unknown.retain(|u| !shared.contains(u));
                ColumnSummaryLineage {
                    used_by,
                    used_by_unknown,
                    name: col.name.clone(),
                    unresolved: col.unresolved.clone(),
                    upstream_paths,
                    downstream_paths,
                }
            })
            .collect();

        let total_columns = table.columns.len();
        let next = next_offset(offset, &[(columns.len(), total_columns)]);
        truncated |= next.is_some() || offset > 0;
        let mut resp = TableLineageResponse {
            id: table.id.clone(),
            layer: table.layer.clone(),
            file: table.file.clone(),
            error: table.error.clone(),
            upstream_tables: upstream_tables.into_iter().collect(),
            downstream_tables: downstream_tables.into_iter().collect(),
            used_by_unknown: shared,
            columns,
            total_columns,
            offset,
            next_offset: next,
            truncated,
        };
        let text = fit_json(&mut resp, |r| {
            let Some(len) = shorter(&[r.columns.len()]) else {
                return false;
            };
            r.columns.truncate(len);
            r.next_offset = next_offset(r.offset, &[(r.columns.len(), r.total_columns)]);
            r.truncated = true;
            true
        });
        ok_text(text)
    }

    #[tool(
        description = "Explain how a column is computed: each step has transformation SQL, kind (source, copy, rename, calculation, aggregation, unresolved), the JOIN/WHERE/GROUP BY which apply, UNION branches with their source tables, and the tables a COUNT(*) counts. Also direct consumers and `used_by` (reads in filters, joins and other non-output positions) of the start column. `steps` follow values only, not columns used to filter or join. Where `truncated` cuts `consumers`, `used_by` or `used_by_unknown`, `impact` of the column pages through all of them; for cut `steps`, trace a column further upstream. Scope & Coverage: static analysis of the folder's SQL files and notebooks (read at table level) only; check `unresolved`, `used_by_unknown`, `summary.coverage`, and consumers outside the folder before dropping or renaming columns.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn trace(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<TraceParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        match state.graph.trace(&params.table, &params.column) {
            Ok(mut resp) => {
                let text = fit_json(&mut resp, |r| {
                    if r.steps.len() > 1 {
                        r.steps.pop();
                        r.truncated = true;
                        true
                    } else if r.consumers.pop().is_some() || r.used_by.pop().is_some() {
                        r.truncated = true;
                        true
                    } else {
                        false
                    }
                });
                ok_text(text)
            }
            Err(err) => tool_error(err.to_string()),
        }
    }

    #[tool(
        description = "Read the SQL file which writes a table, by table id (e.g. schema.name, not a file path). Source tables have none. Returns up to 48 KiB; while `next_offset` is present, call again with it as `offset`.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn sql(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<SqlParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        let Some((rel, abs)) = state.graph.sql_file(&params.table) else {
            return if state.graph.table(&params.table).is_some() {
                tool_error(format!(
                    "table '{}' is an external source with no SQL file",
                    params.table
                ))
            } else {
                tool_error(state.unknown_table(&params.table))
            };
        };
        let text = match tokio::fs::read_to_string(abs).await {
            Ok(text) => text,
            Err(err) => return tool_error(format!("failed to read {rel}: {err}")),
        };
        let offset = truncate_utf8(&text, params.offset.unwrap_or(0)).0.len();
        let (sql, cut) = truncate_utf8(&text[offset..], MAX_SQL_BYTES);
        ok_json(&SqlResponse {
            table: params.table,
            file: rel.to_owned(),
            sql: sql.to_owned(),
            offset,
            next_offset: cut.then(|| offset + sql.len()),
            truncated: cut || offset > 0,
        })
    }

    #[tool(
        description = "Find non-trivial CTEs and subqueries repeated across SQL files. Covers only whole CTEs and subqueries, not repeated expressions or conditions. `total` counts every group; while `next_offset` is present, call again with it as `offset`. A group lists 20 of its `total_occurrences`; while it has `next_occurrence_offset`, call again for that group alone with it as `occurrence_offset`.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn duplicates(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<DuplicatesParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        let limit = params
            .limit
            .unwrap_or(DEFAULT_DUPLICATES_LIMIT)
            .clamp(1, MAX_DUPLICATES_LIMIT);
        if state.duplicates.get().is_none() {
            let cache = Arc::clone(&state.duplicates);
            let inputs = state.duplicate_inputs();
            let init = tokio::task::spawn_blocking(move || {
                cache.get_or_init(|| match inputs {
                    Some((dialect, files)) => Self::compute_duplicates(&dialect, &files),
                    None => Vec::new(),
                });
            })
            .await;
            if init.is_err() {
                return tool_error("failed to compute duplicate queries".to_owned());
            }
        }
        let Some(all) = state.duplicates.get() else {
            return tool_error("failed to compute duplicate queries".to_owned());
        };
        let total = all.len();
        let offset = params.offset.unwrap_or(0);
        let skip = params.occurrence_offset.unwrap_or(0);
        let mut taken: Vec<DuplicateGroup> = all.iter().skip(offset).take(limit).cloned().collect();
        for group in &mut taken {
            page(&mut group.occurrences, skip, MAX_DUP_OCCURRENCES);
            let shown = group.occurrences.len();
            group.next_occurrence_offset = next_offset(skip, &[(shown, group.total_occurrences)]);
        }
        let next = next_offset(offset, &[(taken.len(), total)]);
        let mut resp = DuplicatesResponse {
            total,
            returned: taken.len(),
            offset,
            next_offset: next,
            truncated: next.is_some()
                || offset > 0
                || skip > 0
                || taken.iter().any(|g| g.next_occurrence_offset.is_some()),
            duplicates: taken,
        };
        let text = fit_json(&mut resp, |r| {
            let Some(len) = shorter(&[r.duplicates.len()]) else {
                return false;
            };
            r.duplicates.truncate(len);
            r.returned = r.duplicates.len();
            r.next_offset = next_offset(r.offset, &[(r.returned, r.total)]);
            r.truncated = true;
            true
        });
        ok_text(text)
    }

    #[tool(
        description = "High-level codebase summary: counts by layer, total tables/edges/columns/unresolved/errors, root sources, leaf tables, top upstream/downstream hubs, tables with parse errors, names which may mean several tables (`ambiguous_names`), `write_gaps`, `hook_files`, `notebook_gaps`, and static-analysis `coverage` (`parse_errors`, `write_gaps`, `hook_files`, `ambiguous_names`, `notebook_gaps`, `notebooks_not_read`, `notebooks_unresolved`, `complete`). While `next_offset` is present, call again with it as `offset`.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn summary(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<SummaryParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        let mut resp = state.graph.codebase_summary();
        resp.page(params.offset.unwrap_or(0));
        let text = fit_json(&mut resp, |r| {
            let lengths = [
                r.error_tables.len(),
                r.ambiguous_names.len(),
                r.write_gaps.len(),
                r.hook_files.len(),
                r.notebook_gaps.len(),
            ];
            let Some(len) = shorter(&lengths) else {
                return false;
            };
            r.error_tables.truncate(len);
            r.ambiguous_names.truncate(len);
            r.write_gaps.truncate(len);
            r.hook_files.truncate(len);
            r.notebook_gaps.truncate(len);
            r.mark_page();
            true
        });
        ok_text(text)
    }

    #[tool(
        description = "Transitive downstream blast radius for a table (and optionally a column): returns affected tables by hop depth, affected downstream columns, non-output `used_by` / `used_by_unknown` references, and static-analysis `coverage` (`parse_errors`, `write_gaps`, `hook_files`, `ambiguous_names`, `notebook_gaps`, `notebooks_not_read`, `notebooks_unresolved`, `complete`). `total_tables`, `total_columns`, `total_used_by` and `total_used_by_unknown` count all of them; while `next_offset` is present, call again with it as `offset`. `truncated` without `next_offset` on a first page means that the walk stopped at `max_depth` (default 16, max 32) and more may lie beyond: raise it. Scope & Coverage: static analysis of the folder's SQL files and notebooks (read at table level) only; check `unresolved`, `used_by_unknown`, `coverage`, and consumers outside the folder before dropping or renaming columns.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn impact(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<ImpactParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        let Some(table) = state.graph.table(&params.table) else {
            return tool_error(state.unknown_table(&params.table));
        };
        let depth = params.max_depth.unwrap_or(16).clamp(1, 32);
        let Some(mut resp) = state
            .graph
            .impact(&table.id, params.column.as_deref(), depth)
        else {
            return tool_error(format!(
                "unknown column '{}' on table '{}'",
                params.column.unwrap_or_default(),
                table.id
            ));
        };
        resp.page(
            params.offset.unwrap_or(0),
            params.limit.unwrap_or(MAX_IMPACT_ENTRIES),
        );
        let text = fit_json(&mut resp, |r| {
            let lengths = [
                r.affected_columns.len(),
                r.affected_tables.len(),
                r.used_by.len(),
                r.used_by_unknown.len(),
            ];
            let Some(len) = shorter(&lengths) else {
                return false;
            };
            r.affected_columns.truncate(len);
            r.affected_tables.truncate(len);
            r.used_by.truncate(len);
            r.used_by_unknown.truncate(len);
            r.truncated = true;
            r.mark_page();
            true
        });
        ok_text(text)
    }

    #[tool(
        description = "Search across table ids/layers, column names, and SQL file contents (returning matching file paths and line numbers). `total_tables`, `total_columns` and `total_sql` count every match; while `next_offset` is present, call again with it as `offset`.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn search(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<SearchParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        let limit = params.limit.unwrap_or(25).clamp(1, 100);
        let offset = params.offset.unwrap_or(0);
        let mut resp = state.graph.search(&params.query, offset, limit);
        let text = fit_json(&mut resp, |r| {
            let Some(len) = shorter(&[r.sql.len(), r.columns.len(), r.tables.len()]) else {
                return false;
            };
            r.sql.truncate(len);
            r.columns.truncate(len);
            r.tables.truncate(len);
            r.mark_page();
            true
        });
        ok_text(text)
    }

    #[tool(
        description = "Optimize a SQL query using ferrosql's optimizer and the folder's analyzed table schemas. Does not run the query.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn optimize(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<OptimizeParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        let dialect_name = state.graph.dialect_or(params.dialect.as_deref()).to_owned();
        let pretty = params.pretty.unwrap_or(false);
        let found = state
            .optimizer
            .run(&state.graph, &dialect_name, &params.sql, pretty);
        let sql = match found {
            Ok(sql) => sql,
            Err(err) => return tool_error(err),
        };
        let (capped, truncated) = truncate_utf8(&sql, MAX_SQL_BYTES);
        ok_json(&OptimizeResponse {
            dialect: dialect_name,
            sql: capped.to_owned(),
            truncated,
        })
    }

    #[tool(
        description = "Rescan the workspace folder's SQL files and notebooks with the configured dialect, refreshing all lineage, schema, and duplicate caches. Returns updated summary counts.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn reload(&self, peer: Peer<RoleServer>) -> CallToolResult {
        self.reload_with_peer(Some(&peer)).await
    }

    #[tool(
        description = "Validate a SQL query against the folder's tables and schemas. Does not run it or check data.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn check(
        &self,
        peer: Peer<RoleServer>,
        Parameters(params): Parameters<CheckParams>,
    ) -> CallToolResult {
        let state = match self.ensure_loaded(Some(&peer)).await {
            Ok(state) => state,
            Err(err) => return tool_error(err),
        };
        let read = state.graph.dialect_or(params.read.as_deref());
        let diagnostics = match check_diagnostics(&state.graph, &params.sql, read) {
            Ok(found) => found,
            Err(err) => return tool_error(err),
        };
        let ok = diagnostics.iter().all(|d| !d.is_error);
        let mut resp = CheckResponse {
            ok,
            diagnostics,
            truncated: false,
        };
        let text = fit_json(&mut resp, |r| {
            if r.diagnostics.pop().is_some() {
                r.truncated = true;
                true
            } else {
                false
            }
        });
        ok_text(text)
    }

    #[tool(
        description = "Transpile SQL text from one dialect (defaults to the server's configured dialect) into another SQL dialect. Does not read the folder.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    fn transpile(&self, Parameters(params): Parameters<TranspileParams>) -> CallToolResult {
        let read = params
            .read
            .as_deref()
            .unwrap_or(&self.state.dialect)
            .to_owned();
        let pretty = params.pretty.unwrap_or(false);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut gen_opts = GeneratorOptions::default();
            gen_opts.pretty = pretty;
            ferrosql::transpile(
                &params.sql,
                &read,
                &params.write,
                ParserOptions::default(),
                gen_opts,
            )
        }));
        let statements = match result {
            Ok(Ok(stmts)) => stmts,
            Ok(Err(err)) => return tool_error(crate::meta::strip_ansi(&err.to_string())),
            Err(_) => return tool_error("internal error while transpiling SQL"),
        };
        let mut capped = Vec::with_capacity(statements.len());
        let mut used = 0_usize;
        let mut truncated = false;
        for stmt in statements {
            if used >= MAX_SQL_BYTES {
                truncated = true;
                break;
            }
            let remaining = MAX_SQL_BYTES - used;
            let (part, cut) = truncate_utf8(&stmt, remaining);
            used += part.len();
            capped.push(part.to_owned());
            if cut {
                truncated = true;
                break;
            }
        }
        let mut resp = TranspileResponse {
            read,
            write: params.write,
            statements: capped,
            truncated,
        };
        let text = fit_json(&mut resp, |r| {
            if r.statements.len() > 1 {
                r.statements.pop();
                r.truncated = true;
                true
            } else {
                false
            }
        });
        ok_text(text)
    }
}

impl LineageMcp {
    async fn reload_with_peer(&self, peer: Option<&Peer<RoleServer>>) -> CallToolResult {
        if matches!(self.state.source, FolderSource::Static) {
            return tool_error(
                "cannot reload: server was constructed from an in-memory graph without a folder",
            );
        }
        if self
            .state
            .reloading
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return tool_error("reload already in progress");
        }
        let _reloading = FlagGuard(&self.state.reloading);
        let _guard = self.state.scan_lock.lock().await;
        self.state.roots_dirty.store(false, Ordering::Release);
        let folder = match mcp_roots::resolve_folder(&self.state.source, peer).await {
            Ok(folder) => folder,
            Err(err) => return tool_error(err),
        };
        let (state, summary) = match self.scan_and_install(folder.clone()).await {
            Ok(res) => res,
            Err(err) => return tool_error(err),
        };
        ok_json(&ReloadResponse {
            folder: folder.display().to_string(),
            dialect: state.graph.dialect().to_owned(),
            files: summary.files,
            tables: summary.tables,
            columns: summary.columns,
            unresolved: summary.unresolved,
            errors: summary.errors,
            seconds: summary.seconds,
        })
    }
}

#[tool_handler(
    router = self.tool_router,
    name = "ferrosql-lineage",
    instructions = "Scope & Coverage: static analysis of the SQL files and notebooks (table level) of the scanned folder only. Inspect `unresolved`, `used_by_unknown`, `coverage` (on `summary` and `impact`), and consumers outside the folder before dropping or renaming columns."
)]
impl ServerHandler for LineageMcp {
    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        let _ = self.ensure_loaded(Some(&context.peer)).await;
    }

    async fn on_roots_list_changed(&self, context: NotificationContext<RoleServer>) {
        self.refresh_from_roots(&context.peer).await;
    }
}

fn canonical_dir(folder: &Path) -> Result<PathBuf, String> {
    let canon = std::fs::canonicalize(folder)
        .map_err(|e| format!("invalid folder {}: {e}", folder.display()))?;
    if !canon.is_dir() {
        return Err(format!("folder is not a directory: {}", folder.display()));
    }
    Ok(canon)
}

fn is_cur_dir(path: &Path) -> bool {
    path.components().all(|c| matches!(c, Component::CurDir))
}

pub async fn serve_stdio(folder: &Path) -> Result<(), String> {
    serve_stdio_optional(Some(folder), analyze::DEFAULT_DIALECT).await
}

pub async fn serve_stdio_with_dialect(folder: &Path, dialect: &str) -> Result<(), String> {
    serve_stdio_optional(Some(folder), dialect).await
}

pub async fn serve_stdio_optional(folder: Option<&Path>, dialect: &str) -> Result<(), String> {
    Dialect::get_or_raise(dialect).map_err(|e| format!("invalid --dialect '{dialect}': {e}"))?;
    let source = match folder {
        None => FolderSource::Auto {
            fallback: std::env::current_dir().and_then(std::fs::canonicalize).ok(),
        },
        Some(p) if is_cur_dir(p) => FolderSource::Auto {
            fallback: std::env::current_dir().and_then(std::fs::canonicalize).ok(),
        },
        Some(p) => FolderSource::Fixed(canonical_dir(p)?),
    };
    let server = LineageMcp::deferred(source, dialect.to_owned());
    let running = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| format!("mcp server failed to start: {e}"))?;
    // Gracefully stop waiting on Ctrl-C without terminating an embedding host process.
    tokio::select! {
        res = running.waiting() => {
            res.map_err(|e| format!("mcp server failed: {e}"))?;
        }
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}

fn extract_file_nodes(
    table: &str,
    rel: &str,
    abs: &Path,
    dialect: &Dialect,
) -> Vec<(String, String, DuplicateOccurrence)> {
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(sql) = std::fs::read_to_string(abs) else {
            return Vec::new();
        };
        let Ok((mut ast, statements)) = dialect.parse(&sql, ParserOptions::default()) else {
            return Vec::new();
        };
        let mut gen_opts = GeneratorOptions::default();
        gen_opts.normalize = true;
        gen_opts.comments = false;

        let mut out = Vec::new();
        for stmt in statements.into_iter().flatten() {
            if ast.is(stmt, Kind::Semicolon) {
                continue;
            }
            let mut candidates: Vec<(&'static str, Option<String>, NodeId)> = Vec::new();
            for node in ast.walk(stmt, true) {
                let (kind, body) = if ast.is(node, Kind::CTE) {
                    let Some(this) = ast.child(node, "this") else {
                        continue;
                    };
                    ("cte", ast.unnest(this))
                } else if ast.is(node, Kind::Subquery) {
                    if ast[node]
                        .parent
                        .is_some_and(|p| ast.is_any(p, &[Kind::CTE, Kind::Subquery]))
                    {
                        continue;
                    }
                    ("subquery", ast.unnest(node))
                } else {
                    continue;
                };
                if !ast.is_any(body, &[Kind::Select, Kind::SetOperation]) {
                    continue;
                }
                let alias = ast.alias(node);
                let name = (!alias.is_empty()).then(|| alias.to_owned());
                candidates.push((kind, name, body));
            }

            // shown as written; matched with the names normalized
            let mut shown_opts = GeneratorOptions::default();
            shown_opts.comments = false;
            let shown: Vec<String> = candidates
                .iter()
                .map(|&(_, _, body)| {
                    let found = dialect.generate(&mut ast, body, shown_opts.clone());
                    found.unwrap_or_default()
                })
                .collect();
            normalize_identifiers(&mut ast, stmt, dialect, false);

            for ((kind, name, body), shown) in candidates.into_iter().zip(shown) {
                let Ok(generated) = dialect.generate(&mut ast, body, gen_opts.clone()) else {
                    continue;
                };
                if is_trivial_query(&ast, body, &generated) {
                    continue;
                }
                out.push((
                    generated,
                    shown,
                    DuplicateOccurrence {
                        table: table.to_owned(),
                        file: rel.to_owned(),
                        kind,
                        name,
                    },
                ));
            }
        }
        out
    }))
    .unwrap_or_default()
}

fn is_trivial_query(ast: &Ast, body: NodeId, sql: &str) -> bool {
    if sql.len() < MIN_DUP_SQL_BYTES {
        return true;
    }
    if ast.is(body, Kind::SetOperation) {
        return false;
    }
    if !ast.is(body, Kind::Select) {
        return true;
    }
    const CLAUSES: &[&str] = &[
        "joins",
        "where",
        "group",
        "having",
        "qualify",
        "windows",
        "distinct",
        "laterals",
        "pivots",
        "distribute",
        "order",
        "limit",
    ];
    if CLAUSES.iter().any(|k| ast.get(body, k).truthy()) {
        return false;
    }
    if let Some(from) = ast.child(body, "from_")
        && let Some(src) = ast.child(from, "this")
        && !ast.is(src, Kind::Table)
    {
        return false;
    }
    ast.expressions(body).iter().all(|v| {
        v.as_node().is_some_and(|expr| {
            let inner = ast.unalias(expr);
            ast.is_any(inner, &[Kind::Column, Kind::Star])
        })
    })
}

pub(crate) fn truncate_utf8(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

/// The length to cut lists to, shorter than the longest. One length for all, so that the next page
/// repeats nothing, and never none, or `next_offset` would not move.
fn shorter(lengths: &[usize]) -> Option<usize> {
    let longest = lengths.iter().copied().max()?;
    // a step which grows with the list, to serialize a long one only a few times
    (longest > 1).then(|| longest - (longest / 16).max(1))
}

fn fit_json<T: Serialize>(
    value: &mut T,
    mut shrink: impl FnMut(&mut T) -> bool,
) -> Result<String, String> {
    loop {
        let text = serde_json::to_string(value).map_err(|e| format!("serialize error: {e}"))?;
        if text.len() <= MAX_RESULT_BYTES || !shrink(value) {
            return Ok(text);
        }
    }
}

fn ok_text(res: Result<String, String>) -> CallToolResult {
    match res {
        Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
        Err(err) => tool_error(err),
    }
}

fn ok_json<T: Serialize>(value: &T) -> CallToolResult {
    ok_text(serde_json::to_string(value).map_err(|e| format!("serialize error: {e}")))
}

const STAR_SAFE_RULES: [Rule; 12] = [
    Rule::Normalize,
    Rule::UnnestSubqueries,
    Rule::PushdownPredicates,
    Rule::OptimizeJoins,
    Rule::EliminateSubqueries,
    Rule::MergeSubqueries,
    Rule::EliminateJoins,
    Rule::EliminateCtes,
    Rule::QuoteIdentifiers,
    Rule::AnnotateTypes,
    Rule::Canonicalize,
    Rule::Simplify,
];

/// Splits a dotted table identifier without breaking quoted segments (e.g. `delta.`abfss://a.b``).
fn split_table_id(id: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut chars = id.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    if chars.peek() == Some(&q) {
                        chars.next();
                        cur.push(ch);
                    } else {
                        quote = None;
                    }
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '`' | '"' => quote = Some(ch),
                '[' => quote = Some(']'),
                '.' if !cur.contains("://") => {
                    parts.push(std::mem::take(&mut cur));
                }
                _ => cur.push(ch),
            },
        }
    }
    if !cur.is_empty() || !parts.is_empty() {
        parts.push(cur);
    }
    parts
}

fn fold_ident(text: &str, quoted: bool, is_table: bool, dialect: &Dialect) -> String {
    use NormalizationStrategy as Strategy;
    let strategy = dialect.normalization_strategy;
    match strategy {
        Strategy::CaseSensitive => return text.to_owned(),
        Strategy::CaseInsensitiveExceptTables if is_table => return text.to_owned(),
        Strategy::CaseInsensitive
        | Strategy::CaseInsensitiveUppercase
        | Strategy::CaseInsensitiveExceptTables => {}
        _ if quoted => return text.to_owned(),
        _ => {}
    }
    let upper = matches!(
        strategy,
        Strategy::Uppercase | Strategy::CaseInsensitiveUppercase
    );
    match (upper, dialect.ascii_only_normalization) {
        (true, true) => text.to_ascii_uppercase(),
        (true, false) => text.to_uppercase(),
        (false, true) => text.to_ascii_lowercase(),
        (false, false) => text.to_lowercase(),
    }
}

type TableColumns = Vec<(Vec<String>, Vec<String>)>;

#[derive(Debug)]
struct LineageSchemaHost {
    dialect: Dialect,
    /// Table-name-first normalized paths mapped to normalized column names, grouped by short name.
    by_table: HashMap<String, TableColumns>,
}

impl SchemaHost for LineageSchemaHost {
    fn column_names(
        &self,
        ast: &Ast,
        table: NodeId,
        _only_visible: bool,
    ) -> Result<Vec<String>, SqlglotError> {
        let mut query_parts = Vec::new();
        for key in ["this", "db", "catalog"] {
            let Some(part) = ast.child(table, key) else {
                continue;
            };
            if ast.is(part, Kind::Dot) {
                let flat: Vec<NodeId> = ast.flatten(part, true).collect();
                for node in flat.into_iter().rev() {
                    let quoted = ast.is(node, Kind::Identifier) && ast.get(node, "quoted").truthy();
                    query_parts.push(fold_ident(ast.name(node), quoted, true, &self.dialect));
                }
            } else {
                let quoted = ast.is(part, Kind::Identifier) && ast.get(part, "quoted").truthy();
                query_parts.push(fold_ident(ast.name(part), quoted, true, &self.dialect));
            }
        }
        let Some(short) = query_parts.first() else {
            return Ok(Vec::new());
        };
        let Some(entries) = self.by_table.get(short) else {
            return Ok(Vec::new());
        };
        if let Some((_, cols)) = entries.iter().find(|(p, _)| p == &query_parts) {
            return Ok(cols.clone());
        }
        let below: Vec<&(Vec<String>, Vec<String>)> = entries
            .iter()
            .filter(|(p, _)| p.starts_with(&query_parts))
            .collect();
        match below.as_slice() {
            [] => Ok(Vec::new()),
            [(_, cols)] => Ok(cols.clone()),
            many => {
                let options: Vec<String> = many
                    .iter()
                    .map(|(p, _)| p[query_parts.len()..].join("."))
                    .collect();
                Err(SqlglotError::Schema(format!(
                    "Ambiguous mapping for {}: {}.",
                    query_parts.join("."),
                    options.join(", ")
                )))
            }
        }
    }
}

pub(crate) fn build_mapping_schema(
    schemas: &[(String, TableSchema)],
    dialect: Dialect,
) -> Result<MappingSchema, SqlglotError> {
    let mut by_table: HashMap<String, TableColumns> = HashMap::new();
    for (id, schema) in schemas {
        let mut parts: Vec<String> = split_table_id(id)
            .into_iter()
            .map(|p| fold_ident(&p, false, true, &dialect))
            .collect();
        if parts.is_empty() {
            continue;
        }
        parts.reverse();
        let cols: Vec<String> = if schema.complete {
            schema
                .columns
                .iter()
                .map(|(name, _)| fold_ident(name, false, false, &dialect))
                .collect()
        } else {
            Vec::new()
        };
        let entries = by_table.entry(parts[0].clone()).or_default();
        if let Some((_, existing)) = entries.iter_mut().find(|(p, _)| p == &parts) {
            *existing = cols;
        } else {
            entries.push((parts, cols));
        }
    }
    let mut built = MappingSchema::from_mapping(Mapping::Dict(Vec::new()), dialect.clone(), true)?;
    if !by_table.is_empty() {
        built.host = Some(Arc::new(LineageSchemaHost { dialect, by_table }));
    }
    Ok(built)
}

/// The folder's schemas for the optimizer, built once per dialect.
#[derive(Default)]
pub(crate) struct Optimizer {
    schemas: OnceLock<Vec<(String, TableSchema)>>,
    by_dialect: Mutex<HashMap<String, MappingSchema>>,
}

impl Optimizer {
    pub(crate) fn run(
        &self,
        graph: &LineageGraph,
        dialect_name: &str,
        sql: &str,
        pretty: bool,
    ) -> Result<String, String> {
        let cache = || {
            self.by_dialect
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let found = catch_unwind(AssertUnwindSafe(|| {
            let dialect = Dialect::get_or_raise(dialect_name)?;
            let key = format!(
                "{}:{:?}:{:?}:{:?}",
                dialect.data.name,
                dialect.version,
                dialect.normalization_strategy,
                dialect.settings
            );
            let found = cache().get(&key).cloned();
            let mut schema = match found {
                Some(found) => found,
                None => {
                    let schemas = self.schemas.get_or_init(|| graph.check_schemas());
                    let built = build_mapping_schema(schemas, dialect.clone())?;
                    let mut map = cache();
                    if map.len() >= 16 && !map.contains_key(&key) {
                        map.clear();
                    }
                    map.entry(key).or_insert(built).clone()
                }
            };
            let (mut ast, root) = dialect.parse_one(sql, ParserOptions::default())?;
            let mut qualify_opts = OptimizerOptions::default();
            qualify_opts.rules = &[Rule::Qualify];
            qualify_opts.validate_qualify_columns = false;
            let (root, partial_fallback) =
                match run_optimize(&mut ast, root, &dialect, &mut schema, qualify_opts) {
                    Ok(root) => (root, false),
                    Err(SqlglotError::Optimize(ref msg))
                        if msg.starts_with("Unknown column: __")
                            && !graph.check_sql(sql, &dialect).iter().any(|d| {
                                d.kind == DiagnosticKind::UnknownColumn && d.is_error()
                            }) =>
                    {
                        let (mut retry_ast, retry_root) =
                            dialect.parse_one(sql, ParserOptions::default())?;
                        let mut partial_opts = ferrosql::optimizer::qualify::Options {
                            isolate_tables: true,
                            quote_identifiers: false,
                            identify: true,
                            validate_qualify_columns: false,
                            ..Default::default()
                        };
                        partial_opts.columns.allow_partial_qualification = true;
                        let qualified = ferrosql::optimizer::qualify::qualify(
                            &mut retry_ast,
                            retry_root,
                            &dialect,
                            &mut schema,
                            partial_opts,
                        )?;
                        ast = retry_ast;
                        (qualified, true)
                    }
                    Err(err) => return Err(err),
                };
            let skip_pushdown = partial_fallback
                || ast.walk(root, true).any(|n| {
                    (ast.is(n, Kind::Select) && ast.is_star(n))
                        || (ast.is(n, Kind::Column) && !ast.get(n, "table").truthy())
                });
            let mut rest_opts = OptimizerOptions::default();
            rest_opts.rules = if skip_pushdown {
                &STAR_SAFE_RULES
            } else {
                &RULES[1..]
            };
            let root = run_optimize(&mut ast, root, &dialect, &mut schema, rest_opts)?;
            let mut gen_opts = GeneratorOptions::default();
            gen_opts.pretty = pretty;
            dialect.generate_in_place(&mut ast, root, gen_opts)
        }));
        match found {
            Ok(found) => found.map_err(|err| crate::meta::strip_ansi(&err.to_string())),
            Err(_) => Err("internal error while optimizing SQL".to_owned()),
        }
    }
}

fn byte_offset_to_line_col(sql: &str, offset: usize) -> (usize, usize) {
    let mut clamped = offset.min(sql.len());
    while clamped > 0 && !sql.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let prefix = &sql[..clamped];
    let line = prefix.matches('\n').count() + 1;
    let col = match prefix.rsplit_once('\n') {
        Some((_, rest)) => rest.chars().count() + 1,
        None => prefix.chars().count() + 1,
    };
    (line, col)
}

pub(crate) fn check_diagnostics(
    graph: &LineageGraph,
    sql: &str,
    read: &str,
) -> Result<Vec<CheckDiagnostic>, String> {
    let dialect = Dialect::get_or_raise(read).map_err(|e| e.to_string())?;
    let found = catch_unwind(AssertUnwindSafe(|| graph.check_sql(sql, &dialect)))
        .map_err(|_| "internal error while checking SQL".to_owned())?;
    Ok(found
        .into_iter()
        .map(|d| {
            let raw = sql.get(d.span.clone()).unwrap_or("");
            let (snippet, _) = truncate_utf8(raw, MAX_SNIPPET_BYTES);
            let (line, col) = byte_offset_to_line_col(sql, d.span.start);
            CheckDiagnostic {
                kind: d.kind.as_str(),
                is_error: d.is_error(),
                start: d.span.start,
                end: d.span.end,
                line,
                col,
                snippet: snippet.to_owned(),
                message: crate::meta::strip_ansi(&d.message),
                suggestions: d.suggestions,
            }
        })
        .collect())
}

fn tool_error(msg: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(msg.into())])
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::LineageMcp;

    #[tokio::test]
    async fn concurrent_reload_returns_error() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ferrosql-lineage-reload-unit-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.sql"), "CREATE VIEW a AS SELECT 1 AS id").unwrap();

        let server = LineageMcp::from_folder(&dir).unwrap();
        server.state.reloading.store(true, Ordering::Release);
        let result = server.reload_with_peer(None).await;
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(result.is_error, Some(true));
        let text = serde_json::to_string(&result.content).unwrap();
        assert!(text.contains("reload already in progress"), "{text}");
    }
}
