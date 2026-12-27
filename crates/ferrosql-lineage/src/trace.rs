use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use ferrosql::ast::{Ast, Kind, NodeId, Value};
use ferrosql::dialects::Dialect;
use ferrosql::generator::GeneratorOptions;
use ferrosql::lineage::Node;
use ferrosql::parser::ParserOptions;
use ferrosql::partial_lineage::{TableSchema, partial_lineage_of};
use serde::Serialize;

use crate::analyze::{self, ColumnInfo, LineageGraph, TableInfo};
use crate::mcp::truncate_utf8;
use crate::meta;
use crate::usage::{self, UsedBy, UsedByUnknown};

pub const MAX_EXPR_BYTES: usize = 512;
pub const MAX_TRACE_DEPTH: usize = 24;
pub const MAX_TRACE_STEPS: usize = 128;
pub const MAX_INNER_STEPS: usize = 32;
pub const MAX_CONSUMERS: usize = 64;
pub(crate) const MAX_FILE_BYTES: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransformKind {
    Copy,
    Rename,
    Calculation,
    Aggregation,
    Unresolved,
    /// A column of a table no file writes.
    Source,
}

impl TransformKind {
    fn rank(self) -> u8 {
        match self {
            Self::Source | Self::Copy => 0,
            Self::Rename => 1,
            Self::Calculation => 2,
            Self::Aggregation => 3,
            Self::Unresolved => 4,
        }
    }

    fn combine(self, other: Self) -> Self {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ColumnRef {
    pub table: String,
    pub column: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InnerStep {
    pub name: String,
    pub expression: String,
    pub kind: TransformKind,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// One operand of a UNION or other set operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Branch {
    pub from: Vec<String>,
    pub expression: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clauses: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TraceStep {
    pub table: String,
    pub column: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub expression: String,
    pub kind: TransformKind,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    pub depth: usize,
    pub sources: Vec<ColumnRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inner_steps: Vec<InnerStep>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unresolved: Vec<String>,
    /// JOIN, WHERE, GROUP BY, HAVING and QUALIFY which apply to this step.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clauses: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<Branch>,
    /// The tables whose rows a `COUNT(*)` counts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub counts_rows_of: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TraceConsumer {
    pub table: String,
    pub column: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub expression: String,
    pub kind: TransformKind,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TraceResponse {
    pub table: String,
    pub column: String,
    pub steps: Vec<TraceStep>,
    pub consumers: Vec<TraceConsumer>,
    pub used_by: Vec<UsedBy>,
    /// Files which may read the column, which cannot be determined.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub used_by_unknown: Vec<UsedByUnknown>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraceError {
    TableNotFound(String),
    ColumnNotFound { table: String, column: String },
    Internal(String),
}

impl fmt::Display for TraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TableNotFound(table) => write!(f, "unknown table: {table}"),
            Self::ColumnNotFound { table, column } => {
                write!(f, "unknown column '{column}' on table '{table}'")
            }
            Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for TraceError {}

struct ColTransform {
    name: String,
    expression: String,
    kind: TransformKind,
    truncated: bool,
    inner_steps: Vec<InnerStep>,
    sources: Vec<ColumnRef>,
    unresolved: Vec<String>,
    clauses: Vec<String>,
    branches: Vec<Branch>,
    counts_rows_of: Vec<String>,
}

pub(crate) struct FileTrace {
    file: String,
    cols: Vec<ColTransform>,
}

impl FileTrace {
    fn find(&self, column: &str) -> Option<&ColTransform> {
        self.cols.iter().find(|c| c.name == column).or_else(|| {
            self.cols
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(column))
        })
    }

    fn find_star(&self) -> Option<&ColTransform> {
        self.cols.iter().find(|c| analyze::is_star(&c.name))
    }
}

fn cached_file_trace(
    graph: &LineageGraph,
    table_id: &str,
    dialect: &Dialect,
) -> Arc<Result<Option<FileTrace>, String>> {
    {
        let guard = graph
            .trace_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(found) = guard.get(table_id) {
            return Arc::clone(found);
        }
    }
    let computed = Arc::new(analyze_file_trace(graph, table_id, dialect));
    let mut guard = graph
        .trace_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(guard.entry(table_id.to_owned()).or_insert_with(|| computed))
}

pub fn trace(graph: &LineageGraph, table: &str, column: &str) -> Result<TraceResponse, TraceError> {
    let start_table =
        find_table(graph, table).ok_or_else(|| TraceError::TableNotFound(table.to_owned()))?;
    let start_col = find_column(start_table, column)
        .cloned()
        .or_else(|| usage::unlisted_column(graph, &start_table.id, column))
        .ok_or_else(|| TraceError::ColumnNotFound {
            table: start_table.id.clone(),
            column: column.to_owned(),
        })?;
    let dialect =
        Dialect::get_or_raise(graph.dialect()).map_err(|e| TraceError::Internal(e.to_string()))?;

    let mut steps = Vec::new();
    let mut truncated = false;
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();

    visited.insert((start_table.id.clone(), start_col.name.to_lowercase()));
    queue.push_back((start_table.id.clone(), start_col.name.clone(), 0_usize));

    while let Some((cur_table, cur_col, depth)) = queue.pop_front() {
        if steps.len() >= MAX_TRACE_STEPS {
            truncated = true;
            break;
        }
        let step = build_step(graph, &cur_table, &cur_col, depth, &dialect);
        truncated |= step.truncated;
        if depth >= MAX_TRACE_DEPTH {
            if !step.sources.is_empty() {
                truncated = true;
            }
        } else {
            for src in &step.sources {
                if graph.table(&src.table).is_none() {
                    continue;
                }
                let key = (src.table.clone(), src.column.to_lowercase());
                if visited.insert(key) {
                    queue.push_back((src.table.clone(), src.column.clone(), depth + 1));
                }
            }
        }
        steps.push(step);
    }

    let mut consumer_hits: Vec<(String, String)> = Vec::new();
    for dst_id in graph.direct_downstream(&start_table.id) {
        let Some(dst) = graph.table(dst_id) else {
            continue;
        };
        for col in &dst.columns {
            let reads_start = col.sources.iter().any(|s| {
                s.table == start_table.id && s.column.eq_ignore_ascii_case(&start_col.name)
            });
            if reads_start {
                consumer_hits.push((dst.id.clone(), col.name.clone()));
            }
        }
    }
    consumer_hits.sort();
    consumer_hits.dedup();
    if consumer_hits.len() > MAX_CONSUMERS {
        truncated = true;
        consumer_hits.truncate(MAX_CONSUMERS);
    }

    let consumers = consumer_hits
        .into_iter()
        .map(|(dst_table, dst_col)| {
            let step = build_step(graph, &dst_table, &dst_col, 1, &dialect);
            truncated |= step.truncated;
            TraceConsumer {
                table: step.table,
                column: step.column,
                file: step.file,
                expression: step.expression,
                kind: step.kind,
                truncated: step.truncated,
            }
        })
        .collect();

    let (used_by, used_by_unknown, cut) = usage::used_by(graph, &start_table.id, &start_col.name);
    truncated |= cut;

    Ok(TraceResponse {
        used_by,
        used_by_unknown,
        table: start_table.id.clone(),
        column: start_col.name.clone(),
        steps,
        consumers,
        truncated,
    })
}

fn build_step(
    graph: &LineageGraph,
    table_id: &str,
    column: &str,
    depth: usize,
    dialect: &Dialect,
) -> TraceStep {
    let table = graph.table(table_id);
    let col_info = table.and_then(|t| find_column(t, column));
    let info_sources = col_info.map_or_else(Vec::new, |c| {
        c.sources
            .iter()
            .map(|s| ColumnRef {
                table: s.table.clone(),
                column: s.column.clone(),
            })
            .collect()
    });
    let info_unresolved = col_info.map_or_else(
        || graph.write_gap(table_id).cloned().into_iter().collect(),
        |c| c.unresolved.clone(),
    );
    let file = table.and_then(|t| t.file.clone());

    if file.is_none() {
        return TraceStep {
            table: table_id.to_owned(),
            column: col_info.map_or_else(|| column.to_owned(), |c| c.name.clone()),
            file: None,
            expression: String::new(),
            kind: if info_unresolved.is_empty() {
                TransformKind::Source
            } else {
                TransformKind::Unresolved
            },
            truncated: false,
            depth,
            sources: info_sources,
            inner_steps: Vec::new(),
            unresolved: info_unresolved,
            clauses: Vec::new(),
            branches: Vec::new(),
            counts_rows_of: Vec::new(),
        };
    }

    if let Some(err) = table.and_then(|t| t.error.as_deref()) {
        return unresolved_step(table_id, column, file, depth, info_sources, err.to_owned());
    }

    let cached = cached_file_trace(graph, table_id, dialect);

    match cached.as_ref() {
        Err(err) => unresolved_step(table_id, column, file, depth, info_sources, err.clone()),
        Ok(None) => unresolved_step(
            table_id,
            column,
            file,
            depth,
            info_sources,
            "sql file not found".to_owned(),
        ),
        Ok(Some(ft)) => {
            if let Some(ct) = ft.find(column) {
                let mut unresolved = ct.unresolved.clone();
                for msg in info_unresolved {
                    if !unresolved.contains(&msg) {
                        unresolved.push(msg);
                    }
                }
                let kind = if !unresolved.is_empty() {
                    TransformKind::Unresolved
                } else {
                    ct.kind
                };
                TraceStep {
                    table: table_id.to_owned(),
                    column: ct.name.clone(),
                    file: Some(ft.file.clone()),
                    expression: ct.expression.clone(),
                    kind,
                    truncated: ct.truncated,
                    depth,
                    sources: if ct.sources.is_empty() {
                        info_sources
                    } else {
                        ct.sources.clone()
                    },
                    inner_steps: ct.inner_steps.clone(),
                    unresolved,
                    clauses: ct.clauses.clone(),
                    branches: ct.branches.clone(),
                    counts_rows_of: ct.counts_rows_of.clone(),
                }
            } else if let Some(star) = ft.find_star() {
                let kind = if info_unresolved.is_empty() && info_sources.len() == 1 {
                    TransformKind::Copy
                } else {
                    TransformKind::Unresolved
                };
                TraceStep {
                    table: table_id.to_owned(),
                    column: col_info.map_or_else(|| column.to_owned(), |c| c.name.clone()),
                    file: Some(ft.file.clone()),
                    expression: "*".to_owned(),
                    kind,
                    truncated: star.truncated,
                    depth,
                    sources: info_sources,
                    inner_steps: star.inner_steps.clone(),
                    unresolved: info_unresolved,
                    clauses: star.clauses.clone(),
                    branches: star.branches.clone(),
                    counts_rows_of: Vec::new(),
                }
            } else {
                unresolved_step(
                    table_id,
                    column,
                    Some(ft.file.clone()),
                    depth,
                    info_sources,
                    format!("column '{column}' not found in query"),
                )
            }
        }
    }
}

fn unresolved_step(
    table_id: &str,
    column: &str,
    file: Option<String>,
    depth: usize,
    sources: Vec<ColumnRef>,
    reason: String,
) -> TraceStep {
    TraceStep {
        table: table_id.to_owned(),
        column: column.to_owned(),
        file,
        expression: String::new(),
        kind: TransformKind::Unresolved,
        truncated: false,
        depth,
        sources,
        inner_steps: Vec::new(),
        unresolved: vec![reason],
        clauses: Vec::new(),
        branches: Vec::new(),
        counts_rows_of: Vec::new(),
    }
}

fn find_table<'a>(graph: &'a LineageGraph, id: &str) -> Option<&'a TableInfo> {
    graph.table(id).or_else(|| {
        graph
            .tables()
            .values()
            .find(|t| t.id.eq_ignore_ascii_case(id))
    })
}

pub(crate) fn find_column<'a>(table: &'a TableInfo, column: &str) -> Option<&'a ColumnInfo> {
    table.columns.iter().find(|c| c.name == column).or_else(|| {
        table
            .columns
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(column))
    })
}

pub(crate) fn lookup_graph_schema(
    tables: &BTreeMap<String, TableInfo>,
    catalog: Option<&str>,
    db: Option<&str>,
    table: &str,
) -> Option<TableSchema> {
    let get = |key: &str| {
        let info = tables.get(key)?;
        info.file.as_ref()?;
        if info.error.is_some() {
            return None;
        }
        let has_star = info.columns.iter().any(|c| analyze::is_star(&c.name));
        let columns = info
            .columns
            .iter()
            .filter(|c| !analyze::is_star(&c.name))
            .map(|c| (c.name.clone(), None))
            .collect();
        Some(TableSchema {
            columns,
            complete: !has_star,
        })
    };
    if let (Some(cat), Some(d)) = (catalog, db)
        && let Some(s) = get(&format!("{cat}.{d}.{table}").to_lowercase())
    {
        return Some(s);
    }
    if let Some(d) = db
        && let Some(s) = get(&format!("{d}.{table}").to_lowercase())
    {
        return Some(s);
    }
    if catalog.is_none() && db.is_none() {
        return get(&table.to_lowercase());
    }
    None
}

fn analyze_file_trace(
    graph: &LineageGraph,
    table_id: &str,
    dialect: &Dialect,
) -> Result<Option<FileTrace>, String> {
    let Some((rel, abs)) = graph.sql_file(table_id) else {
        return Ok(None);
    };
    let Some(sql) = meta::read_capped(abs, MAX_FILE_BYTES)? else {
        return Err(format!("missing sql file: {rel}"));
    };
    match catch_unwind(AssertUnwindSafe(|| {
        let (ast, statements) = dialect
            .parse(&sql, ParserOptions::default())
            .map_err(|e| e.to_string())?;
        let stmt = analyze::defining(&ast, &statements, table_id)?.stmt;
        let mut pl = partial_lineage_of(ast, stmt, dialect, |cat, db, tbl| {
            lookup_graph_schema(graph.tables(), cat, db, tbl)
        })
        .map_err(|e| e.to_string())?;
        let cols = pl
            .columns
            .iter()
            .map(|col| {
                let mut state = WalkState {
                    inner_steps: Vec::new(),
                    kind: TransformKind::Copy,
                    truncated: false,
                    visited: HashSet::new(),
                    selects: Vec::new(),
                    branches: Vec::new(),
                    counted: Vec::new(),
                    in_branch: false,
                };
                walk_node(
                    &mut pl.graph.ast,
                    &pl.graph.nodes,
                    dialect,
                    col.node,
                    Some(&col.name),
                    0,
                    &mut state,
                );
                let ast = &mut pl.graph.ast;
                let mut clauses = Vec::new();
                let mut seen = HashMap::new();
                for &select in &state.selects {
                    usage::clauses_of(ast, dialect, select, &mut seen, "", &mut clauses);
                }
                let branches = state
                    .branches
                    .iter()
                    .map(|&(select, expr)| {
                        let mut clauses = Vec::new();
                        let mut seen = HashMap::new();
                        usage::clauses_of(ast, dialect, select, &mut seen, "", &mut clauses);
                        Branch {
                            from: usage::tables_of(ast, select),
                            expression: node_sql(ast, expr, dialect).0,
                            clauses,
                        }
                    })
                    .collect();
                let mut counts_rows_of = Vec::new();
                for &select in &state.counted {
                    let mut tables = usage::tables_of(ast, select);
                    if tables.is_empty() {
                        tables.push("unknown".to_owned());
                    }
                    counts_rows_of.extend(tables);
                }
                counts_rows_of.sort();
                counts_rows_of.dedup();
                let mut unresolved = Vec::new();
                let mut seen_gap = HashSet::new();
                for gap in &col.unresolved {
                    let msg = gap.to_string();
                    if seen_gap.insert(msg.clone()) {
                        unresolved.push(msg);
                    }
                }
                let mut sources = Vec::new();
                let mut seen_src = HashSet::new();
                for src in &col.sources {
                    let src_table = analyze::resolve_table_id(
                        src.catalog.as_deref(),
                        src.db.as_deref(),
                        &src.table,
                        |id| graph.has_file(id),
                    );
                    if seen_src.insert((src_table.clone(), src.column.clone())) {
                        sources.push(ColumnRef {
                            table: src_table,
                            column: src.column.clone(),
                        });
                    }
                }
                let kind = if !unresolved.is_empty()
                    || state.inner_steps.is_empty()
                    || (sources.is_empty() && state.kind == TransformKind::Copy)
                {
                    TransformKind::Unresolved
                } else {
                    state.kind
                };
                let expression = state
                    .inner_steps
                    .first()
                    .map_or_else(String::new, |s| s.expression.clone());
                ColTransform {
                    name: col.name.clone(),
                    expression,
                    kind,
                    truncated: state.truncated,
                    inner_steps: state.inner_steps,
                    sources,
                    unresolved,
                    clauses,
                    branches,
                    counts_rows_of,
                }
            })
            .collect();
        Ok(Some(FileTrace {
            file: rel.to_owned(),
            cols,
        }))
    })) {
        Ok(res) => res,
        Err(payload) => Err(format!("panic: {}", analyze::panic_message(payload))),
    }
}

struct WalkState {
    inner_steps: Vec<InnerStep>,
    kind: TransformKind,
    truncated: bool,
    visited: HashSet<usize>,
    /// The selects the column passes through, outside set operations.
    selects: Vec<NodeId>,
    /// The select and projection of each operand of a set operation.
    branches: Vec<(NodeId, NodeId)>,
    /// The selects which count rows for the column.
    counted: Vec<NodeId>,
    in_branch: bool,
}

fn walk_node(
    ast: &mut Ast,
    nodes: &[Node],
    dialect: &Dialect,
    idx: usize,
    expected: Option<&str>,
    depth: usize,
    state: &mut WalkState,
) {
    if depth >= MAX_TRACE_DEPTH {
        state.truncated = true;
        return;
    }
    if !state.visited.insert(idx) {
        return;
    }
    let Some(node) = nodes.get(idx) else {
        state.kind = state.kind.combine(TransformKind::Unresolved);
        return;
    };
    let expr = node.expression;
    if ast.is(expr, Kind::Table) {
        return;
    }
    if ast.is(expr, Kind::Placeholder) {
        state.kind = state.kind.combine(TransformKind::Unresolved);
        return;
    }
    let is_set_op = ast.is(expr, Kind::SetOperation);
    if ast.is(node.source, Kind::Select) {
        if !state.in_branch && !state.selects.contains(&node.source) {
            state.selects.push(node.source);
        }
        if counts_rows(ast, expr) {
            state.counted.push(node.source);
        }
    }
    let node_kind = classify_node(ast, expr, &node.name, expected);
    state.kind = state.kind.combine(node_kind);
    let (sql, expr_trunc) = node_sql(ast, expr, dialect);
    state.truncated |= expr_trunc;
    if state.inner_steps.len() < MAX_INNER_STEPS {
        state.inner_steps.push(InnerStep {
            name: node.name.clone(),
            expression: sql,
            kind: node_kind,
            truncated: expr_trunc,
        });
    } else {
        state.truncated = true;
    }
    let child_expected = if is_set_op {
        expected.or(Some(node.name.as_str()))
    } else {
        None
    };
    for &child in &node.downstream {
        if is_set_op
            && let Some(operand) = nodes.get(child)
            && ast.is(operand.source, Kind::Select)
        {
            state.branches.push((operand.source, operand.expression));
        }
        let outer = state.in_branch;
        state.in_branch |= is_set_op;
        walk_node(ast, nodes, dialect, child, child_expected, depth + 1, state);
        state.in_branch = outer;
    }
}

/// Whether `expr` holds a `COUNT(*)` or a count of a constant.
fn counts_rows(ast: &Ast, expr: NodeId) -> bool {
    ast.walk_pruned(expr, true, |n| {
        n != expr && ast.is_any(n, &[Kind::Select, Kind::SetOperation])
    })
    .any(|n| {
        ast.is(n, Kind::Count)
            && ast
                .child(n, "this")
                .is_some_and(|t| ast.is_any(t, &[Kind::Star, Kind::Literal]))
    })
}

fn classify_node(
    ast: &Ast,
    expr: NodeId,
    node_name: &str,
    expected: Option<&str>,
) -> TransformKind {
    if ast.is_any(expr, &[Kind::SetOperation, Kind::Select]) {
        return TransformKind::Copy;
    }
    if ast.is_any(expr, &[Kind::Star, Kind::Placeholder]) {
        return TransformKind::Unresolved;
    }
    if has_aggregate(ast, expr) {
        return TransformKind::Aggregation;
    }
    let inner = ast.unalias(expr);
    if ast.is(inner, Kind::Column) {
        let col_name = ast.name(inner);
        if col_name.is_empty() || col_name == "*" {
            return TransformKind::Unresolved;
        }
        let target = short_name(expected.unwrap_or(node_name));
        if !col_name.eq_ignore_ascii_case(target)
            || !short_name(node_name).eq_ignore_ascii_case(target)
        {
            TransformKind::Rename
        } else {
            TransformKind::Copy
        }
    } else {
        TransformKind::Calculation
    }
}

fn short_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn has_aggregate(ast: &Ast, node: NodeId) -> bool {
    ast.walk_pruned(node, true, |n| {
        n != node && ast.is_any(n, &[Kind::Select, Kind::SetOperation])
    })
    .any(|at| ast.is(at, Kind::AggFunc) && !is_over_window(ast, at))
}

fn is_over_window(ast: &Ast, agg: NodeId) -> bool {
    let mut call = agg;
    while let Some(parent) = ast[call].parent
        && ast.child(parent, "this") == Some(call)
    {
        if ast.is(parent, Kind::Window) {
            return true;
        }
        if !ast.is_any(
            parent,
            &[
                Kind::Filter,
                Kind::IgnoreNulls,
                Kind::RespectNulls,
                Kind::WithinGroup,
            ],
        ) {
            break;
        }
        call = parent;
    }
    false
}

fn node_sql(ast: &mut Ast, expr: NodeId, dialect: &Dialect) -> (String, bool) {
    if ast.is(expr, Kind::SetOperation) {
        return (format_set_op(ast, expr), false);
    }
    if ast.is_any(expr, &[Kind::Select, Kind::Star]) {
        return ("*".to_owned(), false);
    }
    if ast.is_any(expr, &[Kind::Table, Kind::Placeholder]) {
        return (String::new(), false);
    }
    let mut opts = GeneratorOptions::default();
    opts.comments = false;
    let raw = dialect.generate(ast, expr, opts).unwrap_or_default();
    let (capped, truncated) = truncate_utf8(&raw, MAX_EXPR_BYTES);
    (capped.to_owned(), truncated)
}

fn format_set_op(ast: &Ast, expr: NodeId) -> String {
    let op = ast[expr].kind.info().name.to_uppercase();
    if matches!(ast.get(expr, "distinct"), Value::Bool(false)) {
        format!("{op} ALL")
    } else {
        op
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "ferrosql-lineage-trace-{name}-{}-{stamp}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, rel: &str, sql: &str) {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, sql).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rename_and_copy_and_calculation_and_consumers() {
        let dir = TempDir::new("rename");
        dir.write(
            "marts/orders.sql",
            "CREATE OR REPLACE VIEW marts.orders AS \
             SELECT id AS order_id, id, amount * 2 AS doubled, \
                    SUM(amount) OVER (ORDER BY id) AS running \
             FROM raw.orders;",
        );
        let (graph, _) = analyze::analyze(&dir.0).unwrap();

        let renamed = graph.trace("marts.orders", "order_id").unwrap();
        assert_eq!(renamed.steps[0].kind, TransformKind::Rename);
        assert!(renamed.steps[0].expression.contains("order_id"));
        assert_eq!(renamed.steps[0].file.as_deref(), Some("marts/orders.sql"));
        assert_eq!(renamed.steps[1].table, "raw.orders");
        assert_eq!(renamed.steps[1].column, "id");
        assert!(renamed.steps[1].file.is_none());

        let copied = graph.trace("marts.orders", "id").unwrap();
        assert_eq!(copied.steps[0].kind, TransformKind::Copy);

        let calc = graph.trace("marts.orders", "doubled").unwrap();
        assert_eq!(calc.steps[0].kind, TransformKind::Calculation);

        let win = graph.trace("marts.orders", "running").unwrap();
        assert_eq!(win.steps[0].kind, TransformKind::Calculation);

        let src = graph.trace("raw.orders", "id").unwrap();
        assert!(src.consumers.len() >= 2);
        assert!(src.consumers.iter().any(|c| c.table == "marts.orders"
            && c.column == "order_id"
            && c.kind == TransformKind::Rename));
        assert!(src.consumers.iter().any(|c| c.table == "marts.orders"
            && c.column == "id"
            && c.kind == TransformKind::Copy));

        assert!(matches!(
            graph.trace("missing.tbl", "id"),
            Err(TraceError::TableNotFound(_))
        ));
        assert!(matches!(
            graph.trace("marts.orders", "missing_col"),
            Err(TraceError::ColumnNotFound { .. })
        ));
    }

    #[test]
    fn aggregation_through_cte() {
        let dir = TempDir::new("agg-cte");
        dir.write(
            "marts/totals.sql",
            "CREATE OR REPLACE VIEW marts.totals AS \
             WITH base AS (SELECT amount AS amt FROM raw.orders) \
             SELECT SUM(amt) AS total FROM base;",
        );
        dir.write(
            "marts/summary.sql",
            "CREATE OR REPLACE VIEW marts.summary AS \
             WITH agg AS (SELECT SUM(amount) AS total FROM raw.orders) \
             SELECT total AS revenue FROM agg;",
        );
        let (graph, _) = analyze::analyze(&dir.0).unwrap();

        let t = graph.trace("marts.totals", "total").unwrap();
        assert_eq!(t.steps[0].kind, TransformKind::Aggregation);
        assert!(t.steps[0].expression.to_uppercase().contains("SUM"));
        assert!(t.steps[0].inner_steps.len() >= 2);
        assert_eq!(t.steps[1].table, "raw.orders");
        assert_eq!(t.steps[1].column, "amount");

        let s = graph.trace("marts.summary", "revenue").unwrap();
        assert_eq!(s.steps[0].kind, TransformKind::Aggregation);
        assert!(
            s.steps[0]
                .inner_steps
                .iter()
                .any(|st| st.kind == TransformKind::Aggregation)
        );
    }

    #[test]
    fn union_branches() {
        let dir = TempDir::new("union");
        dir.write(
            "marts/renamed_union.sql",
            "CREATE OR REPLACE VIEW marts.renamed_union AS \
             SELECT a FROM raw.t1 UNION ALL SELECT b FROM raw.t2;",
        );
        dir.write(
            "marts/same_union.sql",
            "CREATE OR REPLACE VIEW marts.same_union AS \
             SELECT a FROM raw.t1 UNION ALL SELECT a FROM raw.t2;",
        );
        let (graph, _) = analyze::analyze(&dir.0).unwrap();

        let renamed = graph.trace("marts.renamed_union", "a").unwrap();
        assert_eq!(renamed.steps[0].kind, TransformKind::Rename);
        assert_eq!(renamed.steps[0].expression, "UNION ALL");
        assert_eq!(renamed.steps[0].sources.len(), 2);
        assert!(renamed.steps[0].inner_steps.len() >= 3);

        let same = graph.trace("marts.same_union", "a").unwrap();
        assert_eq!(same.steps[0].kind, TransformKind::Copy);
        assert_eq!(same.steps[0].expression, "UNION ALL");
    }

    #[test]
    fn select_star_known_and_unknown() {
        let dir = TempDir::new("star");
        dir.write(
            "marts/star_unknown.sql",
            "CREATE OR REPLACE VIEW marts.star_unknown AS SELECT * FROM raw.events;",
        );
        dir.write(
            "marts/star_pass.sql",
            "CREATE OR REPLACE VIEW marts.star_pass AS SELECT id FROM marts.star_unknown;",
        );
        dir.write(
            "stg/events.sql",
            "CREATE OR REPLACE VIEW stg.events AS SELECT id, amount FROM raw.events;",
        );
        dir.write(
            "marts/star_known.sql",
            "CREATE OR REPLACE VIEW marts.star_known AS SELECT * FROM stg.events;",
        );
        let (graph, _) = analyze::analyze(&dir.0).unwrap();

        let unknown = graph.trace("marts.star_unknown", "*").unwrap();
        assert_eq!(unknown.steps[0].kind, TransformKind::Unresolved);
        assert_eq!(unknown.steps[0].expression, "*");
        assert!(!unknown.steps[0].unresolved.is_empty());

        let pass = graph.trace("marts.star_pass", "id").unwrap();
        assert_eq!(pass.steps[0].kind, TransformKind::Copy);
        assert_eq!(pass.steps[1].table, "marts.star_unknown");
        assert_eq!(pass.steps[1].column, "id");
        assert_eq!(pass.steps[1].expression, "*");
        assert_eq!(pass.steps[1].kind, TransformKind::Copy);

        let known = graph.trace("marts.star_known", "id").unwrap();
        assert_eq!(known.steps[0].kind, TransformKind::Copy);
        assert_eq!(known.steps[0].expression, "*");
        assert_eq!(known.steps[1].table, "stg.events");
        assert_eq!(known.steps[1].column, "id");
        assert_eq!(known.steps[2].table, "raw.events");
        assert_eq!(known.steps[2].column, "id");
    }
}
