//! What a query does with tables and columns besides writing them to its output: the clauses which
//! apply to it, and the columns it reads in WHERE, JOIN, GROUP BY, window and similar positions.
//!
//! All of it is computed on demand, so the folder scan does no extra work.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use ferrosql::ast::{Ast, Kind, NodeId, Value};
use ferrosql::dialects::Dialect;
use ferrosql::generator::GeneratorOptions;
use ferrosql::parser::ParserOptions;
use ferrosql::partial_lineage::partial_lineage_of;
use serde::Serialize;

use crate::analyze::{self, ColumnInfo, LineageGraph};
use crate::mcp::truncate_utf8;
use crate::meta;
use crate::notebook::NotebookPlace;
use crate::trace::{MAX_EXPR_BYTES, lookup_graph_schema};
use crate::writes::{self, Effect};

pub const MAX_USES: usize = 64;

/// A place a column is read outside of the output of the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UsedBy {
    pub table: String,
    pub file: String,
    pub clause: &'static str,
    pub expression: String,
    /// The cell of a notebook, from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cell: Option<usize>,
}

/// A place which may read the column, but that cannot be determined.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UsedByUnknown {
    pub table: String,
    pub file: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expression: String,
    pub reason: String,
    /// The cell of a notebook, from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cell: Option<usize>,
}

#[derive(Default)]
pub(crate) struct FileUsage {
    /// `(source table, source column, clause, expression, in the query of the table)`
    uses: Vec<(String, String, &'static str, String, bool)>,
    /// `(column name, expression, reason)`
    unknown: Vec<(String, String, String)>,
    /// `(source table, expression, reason)`: any column of the table may be read.
    whole: Vec<(String, String, &'static str)>,
    failed: Option<String>,
}

/// The columns of a source table are only those which reach an output. This is a column for one
/// which is read elsewhere, or may be.
pub(crate) fn unlisted_column(
    graph: &LineageGraph,
    table: &str,
    column: &str,
) -> Option<ColumnInfo> {
    if graph.table(table)?.file.is_some() {
        return None;
    }
    let (used, unknown, _) = used_by(graph, table, column);
    // a file which failed says nothing about this column
    let read = !used.is_empty() || unknown.iter().any(|u| !u.expression.is_empty());
    read.then(|| ColumnInfo {
        name: column.to_lowercase(),
        sources: Vec::new(),
        unresolved: graph.write_gap(table).cloned().into_iter().collect(),
    })
}

/// [`all_used_by`] cut to [`MAX_USES`] each, and whether either list was cut.
pub(crate) fn used_by(
    graph: &LineageGraph,
    table: &str,
    column: &str,
) -> (Vec<UsedBy>, Vec<UsedByUnknown>, bool) {
    let (mut used, mut unknown) = all_used_by(graph, table, column);
    let cut = used.len() > MAX_USES || unknown.len() > MAX_USES;
    used.truncate(MAX_USES);
    unknown.truncate(MAX_USES);
    (used, unknown, cut)
}

/// The places `column` of `table` is read outside the output of a file, and those which may read it.
pub(crate) fn all_used_by(
    graph: &LineageGraph,
    table: &str,
    column: &str,
) -> (Vec<UsedBy>, Vec<UsedByUnknown>) {
    let (used, mut specific, global) = all_used_by_split(graph, table, column);
    specific.extend(global);
    (used, specific)
}

/// Like [`all_used_by`], keeping table/column-specific unknowns separate from global repo-wide gaps.
pub(crate) fn all_used_by_split(
    graph: &LineageGraph,
    table: &str,
    column: &str,
) -> (Vec<UsedBy>, Vec<UsedByUnknown>, Vec<UsedByUnknown>) {
    let mut used = Vec::new();
    let mut unknown = Vec::new();
    let readers: BTreeSet<&String> = graph
        .direct_downstream(table)
        .iter()
        .chain(graph.mentioned_by(table))
        .collect();
    for reader in readers {
        let Some(info) = graph.table(reader) else {
            continue;
        };
        let Some(file) = info.file.clone() else {
            continue;
        };
        let usage = file_usage(graph, reader);
        if usage.failed.is_some() {
            continue;
        }
        let in_output = info.columns.iter().any(|c| {
            c.sources
                .iter()
                .any(|s| s.table == table && s.column.eq_ignore_ascii_case(column))
        });
        for (source, name, clause, expression, defines) in &usage.uses {
            // a projection of a CTE or subquery is news only if it does not reach the output
            if source == table
                && name.eq_ignore_ascii_case(column)
                && !(*defines && *clause == "select" && in_output)
            {
                used.push(UsedBy {
                    cell: None,
                    table: reader.clone(),
                    file: file.clone(),
                    clause,
                    expression: expression.clone(),
                });
            }
        }
        // a `*` which could not be expanded passes on columns nobody has named yet
        let star = !in_output
            && info.columns.iter().any(|c| {
                analyze::is_star(&c.name)
                    && (c.sources.is_empty() || c.sources.iter().any(|s| s.table == table))
            });
        if star {
            unknown.push(UsedByUnknown {
                cell: None,
                table: reader.clone(),
                file: file.clone(),
                expression: "*".to_owned(),
                reason: "`*` may pass on the column".to_owned(),
            });
        }
        for (source, expression, reason) in &usage.whole {
            if source == table {
                unknown.push(UsedByUnknown {
                    cell: None,
                    table: reader.clone(),
                    file: file.clone(),
                    expression: expression.clone(),
                    reason: (*reason).to_owned(),
                });
            }
        }
        for (name, expression, reason) in &usage.unknown {
            if name == "*" || name.eq_ignore_ascii_case(column) {
                unknown.push(UsedByUnknown {
                    cell: None,
                    table: reader.clone(),
                    file: file.clone(),
                    expression: expression.clone(),
                    reason: reason.clone(),
                });
            }
        }
    }
    let (specific, global) = table_unknown_split(graph, table);
    unknown.extend(specific);
    (used, unknown, global)
}

/// What may read any column of `table`: it is the same for every column, and has no expression.
/// Table-specific unknowns come before repo-wide error tables and notebook gaps so caps never hide them.
pub(crate) fn table_unknown(graph: &LineageGraph, table: &str) -> Vec<UsedByUnknown> {
    let (mut specific, global) = table_unknown_split(graph, table);
    specific.extend(global);
    specific
}

pub(crate) fn table_unknown_split(
    graph: &LineageGraph,
    table: &str,
) -> (Vec<UsedByUnknown>, Vec<UsedByUnknown>) {
    let mut specific = Vec::new();
    let mut global = Vec::new();
    let file_of = |id: &str| graph.table(id).and_then(|t| t.file.clone());
    let readers: BTreeSet<&String> = graph
        .direct_downstream(table)
        .iter()
        .chain(graph.mentioned_by(table))
        .collect();
    let mut failed = HashSet::new();
    for reader in readers {
        let Some(file) = file_of(reader) else {
            continue;
        };
        // a file which is not analyzed is listed below, with why
        if graph.error_tables().iter().any(|(id, ..)| id == reader) {
            continue;
        }
        if let Some(reason) = &file_usage(graph, reader).failed {
            failed.insert(reader.as_str());
            specific.push(UsedByUnknown {
                cell: None,
                table: reader.clone(),
                file,
                expression: String::new(),
                reason: reason.clone(),
            });
        }
    }
    specific.extend(unlinked_unknown(graph, table));
    for file in graph.hooks_naming(table) {
        specific.push(UsedByUnknown {
            cell: None,
            table: String::new(),
            file: file.clone(),
            expression: String::new(),
            reason: "a pre or post run file names the table".to_owned(),
        });
    }
    for (reader, name) in graph.mentioned_as_other(table) {
        if let Some(file) = file_of(reader) {
            specific.push(UsedByUnknown {
                cell: None,
                table: reader.clone(),
                file,
                expression: String::new(),
                reason: format!("reads {name}, which may be this table"),
            });
        }
    }
    specific.extend(graph.notebooks_reading(table).iter().map(notebook_unknown));
    for (id, file, why) in graph.error_tables() {
        if id == table || failed.contains(id.as_str()) {
            continue;
        }
        global.push(UsedByUnknown {
            cell: None,
            table: id.clone(),
            file: file.clone().unwrap_or_default(),
            expression: String::new(),
            reason: why.clone(),
        });
    }
    global.extend(graph.notebook_gaps().iter().map(notebook_unknown));
    (specific, global)
}

/// A notebook as what may read a column: which columns it reads is not followed. A notebook is
/// no table, and the entry has no expression, as none of those which hold for every column.
pub(crate) fn notebook_unknown(place: &NotebookPlace) -> UsedByUnknown {
    let reason = match place.reason.as_str() {
        "" => "a notebook reads the table; its columns are not followed",
        reason => reason,
    };
    UsedByUnknown {
        table: String::new(),
        file: place.file.clone(),
        expression: String::new(),
        reason: reason.to_owned(),
        cell: place.cell,
    }
}

/// The consumers whose reads of `table` cannot be followed by column: those not linked because a
/// name may mean several things, and the callers of a function which reads it.
pub(crate) fn unlinked_unknown(graph: &LineageGraph, table: &str) -> Vec<UsedByUnknown> {
    let mut unknown = Vec::new();
    let mut push = |id: &str, reason: String| {
        if let Some(file) = graph.table(id).and_then(|t| t.file.clone()) {
            unknown.push(UsedByUnknown {
                cell: None,
                table: id.to_owned(),
                file,
                expression: String::new(),
                reason,
            });
        }
    };
    for file in graph.named_by(table) {
        push(file, format!("another statement of the file names {table}"));
    }
    let mut functions: Vec<&String> = graph.function_readers(table).collect();
    let mut seen: HashSet<&String> = functions.iter().copied().collect();
    while let Some(function) = functions.pop() {
        for caller in graph.callers(function) {
            if seen.insert(caller) {
                push(
                    caller,
                    format!("calls {function}, which depends on {table}"),
                );
                functions.push(caller);
            }
        }
    }
    for (name, files) in graph.ambiguous() {
        if analyze::names_table(table, name) {
            for id in files {
                push(id, format!("may be the file of {name}"));
            }
        } else if files.iter().any(|id| id == table) {
            let other = graph.mentioned_as_other(name).into_iter().map(|(f, _)| f);
            for reader in graph.mentioned_by(name).chain(other) {
                push(reader, format!("reads {name}, which may be this table"));
            }
        }
    }
    unknown
}

fn file_usage(graph: &LineageGraph, id: &str) -> Arc<FileUsage> {
    let cache = || {
        graph
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some(found) = cache().get(id) {
        return Arc::clone(found);
    }
    let usage = catch_unwind(AssertUnwindSafe(|| analyze_usage(graph, id)))
        .unwrap_or_else(|p| Err(format!("panic: {}", analyze::panic_message(p))))
        .unwrap_or_else(|reason| FileUsage {
            failed: Some(reason),
            ..FileUsage::default()
        });
    let usage = Arc::new(usage);
    cache().insert(id.to_owned(), Arc::clone(&usage));
    usage
}

/// A column read by a select, and the clause which reads it.
struct Read {
    column: NodeId,
    clause: &'static str,
    expression: String,
    /// The name is also the alias of a projection, which may be meant instead.
    alias: bool,
    /// Read by the query which defines the table.
    defines: bool,
    /// USING with several tables before it.
    ambiguous: bool,
}

/// The names a column reference may read: `c.f` is the field `f` of the column `c` as well as the
/// column `f` of `c`.
fn names_of(ast: &Ast, column: NodeId) -> impl Iterator<Item = String> + '_ {
    ["this", "table", "db", "catalog"]
        .into_iter()
        .map(move |part| ast.text(column, part).to_owned())
        .filter(|name| !name.is_empty())
}

/// `select` and the queries around it whose sources it can name.
fn enclosing(ast: &Ast, select: NodeId) -> Vec<NodeId> {
    let mut found = vec![select];
    let mut at = select;
    while let Some(parent) = ast[at].parent {
        // a CTE and a table of FROM see nothing outside, except a LATERAL one
        if ast.is(parent, Kind::CTE)
            || (ast.is_any(parent, &[Kind::From, Kind::Join])
                && ast.child(parent, "this") == Some(at)
                && !ast.is(at, Kind::Lateral))
        {
            break;
        }
        if ast.is(parent, Kind::Select) {
            found.push(parent);
        }
        at = parent;
    }
    found
}

/// Whether an unqualified `name` in `select` may also mean a column of an enclosing query.
fn may_be_outer(graph: &LineageGraph, ast: &Ast, select: NodeId, name: &str) -> bool {
    let outer = enclosing(ast, select);
    if !outer
        .iter()
        .skip(1)
        .any(|&n| sources(ast, n).next().is_some())
    {
        return false;
    }
    // certain only if a source of the inner select is known to have the column
    !sources(ast, select).any(|source| {
        if !ast.is(source, Kind::Table) || cte_of(ast, source).is_some() {
            return false;
        }
        let part = |key| Some(ast.text(source, key)).filter(|p| !p.is_empty());
        let id = analyze::resolve_table_id(part("catalog"), part("db"), ast.name(source), |id| {
            graph.has_file(id)
        });
        graph.table(&id).is_some_and(|t| {
            t.file.is_some() && t.columns.iter().any(|c| c.name.eq_ignore_ascii_case(name))
        })
    })
}

fn analyze_usage(graph: &LineageGraph, id: &str) -> Result<FileUsage, String> {
    let (_, abs) = graph.sql_file(id).ok_or("sql file not found")?;
    let sql = meta::read_capped(abs, 1 << 20)?.ok_or("missing sql file")?;
    let dialect = Dialect::get_or_raise(graph.dialect()).map_err(|e| e.to_string())?;
    let (mut ast, statements) = dialect
        .parse(&sql, ParserOptions::default())
        .map(|parsed| analyze::with_selects(parsed, &dialect))
        .map_err(|e| meta::strip_ansi(&e.to_string()))?;
    // a file without a defining query is reported as failed, unless it only creates functions
    let defining = if graph.is_function_file(id) {
        None
    } else {
        Some(analyze::defining(&ast, &statements, id)?.stmt)
    };
    let statements: Vec<NodeId> = statements
        .iter()
        .flatten()
        .copied()
        .filter(|&s| !ast.is(s, Kind::Semicolon))
        .collect();

    let mut usage = FileUsage::default();
    // every column reference of every statement ends up here or in `usage.unknown`
    let mut accounted = HashSet::new();
    // the columns each select has to resolve
    let mut wanted: BTreeMap<NodeId, Vec<Read>> = BTreeMap::new();
    for &stmt in &statements {
        let selects: Vec<NodeId> = ast
            .walk(stmt, true)
            .filter(|&n| ast.is(n, Kind::Select))
            .collect();
        for select in selects {
            for read in reads_of(&mut ast, &dialect, select, &mut accounted) {
                accounted.insert(read.column);
                let mut read = read;
                read.defines = defining == Some(stmt);
                let db = ast.text(read.column, "db").to_owned();
                if read.ambiguous {
                    usage.unknown.push((
                        ast.name(read.column).to_owned(),
                        read.expression,
                        "may be a column of any table before the USING".to_owned(),
                    ));
                    continue;
                }
                let qualifier = ast.text(read.column, "table").to_owned();
                if qualifier.is_empty() && may_be_outer(graph, &ast, select, ast.name(read.column))
                {
                    usage.unknown.push((
                        ast.name(read.column).to_owned(),
                        read.expression,
                        "may be a column of the subquery or of the query around it".to_owned(),
                    ));
                    continue;
                }
                // a correlated subquery reads from the select which defines the qualifier
                let owner = enclosing(&ast, select)
                    .into_iter()
                    .find(|&n| {
                        !qualifier.is_empty()
                            && sources(&ast, n).any(|s| {
                                ast.alias_or_name(s).eq_ignore_ascii_case(&qualifier)
                                    && (db.is_empty()
                                        || ast.text(s, "db").eq_ignore_ascii_case(&db))
                            })
                    })
                    .unwrap_or(select);
                wanted.entry(owner).or_default().push(read);
            }
        }
        // ORDER BY of a UNION names its output
        for set in ast.walk(stmt, true) {
            if ast.is(set, Kind::SetOperation)
                && let Some(order) = ast.child(set, "order")
            {
                accounted.extend(
                    in_scope(&ast, order, Kind::Column)
                        .into_iter()
                        .filter(|&c| ast.text(c, "table").is_empty()),
                );
            }
        }
    }

    // a recursive CTE reads itself, not the table of its name
    let recursive: Vec<String> = statements
        .iter()
        .flat_map(|&s| ast.walk(s, true))
        .filter(|&n| matches!(ast.get(n, "recursive"), Value::Bool(true)))
        .flat_map(|with| list(&ast, with, "expressions"))
        .map(|cte| ast.alias(cte).to_lowercase())
        .collect();
    let mut temporary: Vec<String> = statements
        .iter()
        .copied()
        .filter(|&s| ast.is(s, Kind::Cache) || writes::is_temporary(&ast, s))
        .filter_map(|s| ast.child(s, "this"))
        .filter_map(|t| writes::table_name(&ast, t))
        .collect();
    temporary.extend(recursive);
    let mut seen = HashSet::new();
    // ponytail: one copy of the tree per select, quadratic for a file of hundreds of CTEs
    for (select, reads) in wanted {
        let mut probe = ast.clone();
        let projections: Vec<Value> = reads
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let column = probe.copy(r.column);
                let alias = probe.create(
                    Kind::Identifier,
                    [("this", Value::Str(format!("_u{i}").into()))],
                );
                Value::Node(probe.create(
                    Kind::Alias,
                    [("this", Value::Node(column)), ("alias", Value::Node(alias))],
                ))
            })
            .collect();
        let ctes = visible_ctes(&ast, select);
        let query = probe.copy(select);
        for key in [
            "where", "group", "having", "qualify", "order", "limit", "offset", "windows",
            "distinct", "with_",
        ] {
            probe.set(query, key, Value::None);
        }
        probe.set(query, "expressions", Value::List(projections));
        if !ctes.is_empty() {
            let ctes = ctes.iter().map(|&c| Value::Node(probe.copy(c))).collect();
            let with = probe.create(Kind::With, [("expressions", Value::List(ctes))]);
            probe.set(query, "with_", Value::Node(with));
        }
        let found = partial_lineage_of(probe, query, &dialect, |cat, db, table| {
            lookup_graph_schema(graph.tables(), cat, db, table)
        });
        let found = match found {
            Ok(found) if found.columns.len() == reads.len() => found,
            other => {
                let reason = other.err().map_or_else(
                    || "columns not resolved".to_owned(),
                    |e| meta::strip_ansi(&e.to_string()),
                );
                for r in reads {
                    for name in names_of(&ast, r.column) {
                        usage
                            .unknown
                            .push((name, r.expression.clone(), reason.clone()));
                    }
                }
                continue;
            }
        };
        for (read, out) in reads.iter().zip(found.columns) {
            let name = ast.name(read.column).to_owned();
            // never silent: a read which leads nowhere is one nobody can rule out
            if out.sources.is_empty() && out.unresolved.is_empty() {
                for name in names_of(&ast, read.column) {
                    usage.unknown.push((
                        name,
                        read.expression.clone(),
                        "the column could not be traced to a table".to_owned(),
                    ));
                }
            }
            for src in out.sources {
                let table = analyze::resolve_table_id(
                    src.catalog.as_deref(),
                    src.db.as_deref(),
                    &src.table,
                    |id| graph.has_file(id),
                );
                // a name which is also a projection alias is a column only if the table has it
                let known = graph.table(&table).is_some_and(|t| {
                    t.file.is_some()
                        && t.columns
                            .iter()
                            .any(|c| c.name.eq_ignore_ascii_case(&src.column))
                });
                // HAVING takes the alias before the column
                if read.alias && (!known || read.clause == "having") {
                    usage.unknown.push((
                        name.clone(),
                        read.expression.clone(),
                        format!("may be the alias '{name}' or a column of {table}"),
                    ));
                    continue;
                }
                if temporary
                    .iter()
                    .any(|t| writes::same_write_target(t, &table))
                {
                    usage.whole.push((
                        table,
                        read.expression.clone(),
                        "may be a temporary or recursive table of the file",
                    ));
                    continue;
                }
                let key = (
                    table,
                    src.column,
                    read.clause,
                    read.expression.clone(),
                    read.defines,
                );
                if seen.insert(key.clone()) {
                    usage.uses.push(key);
                }
            }
            if !out.unresolved.is_empty() {
                for name in names_of(&ast, read.column) {
                    for gap in &out.unresolved {
                        usage.unknown.push((
                            name.clone(),
                            read.expression.clone(),
                            gap.to_string(),
                        ));
                    }
                }
            }
        }
    }

    for &stmt in &statements {
        let nodes: Vec<NodeId> = ast.walk(stmt, true).collect();
        for node in nodes {
            // constructs which read columns nothing names
            let all = if ast.is(node, Kind::Pivot) {
                Some("PIVOT and UNPIVOT read columns they do not name")
            } else if ast.is(node, Kind::Join)
                && ast.text(node, "method").eq_ignore_ascii_case("natural")
            {
                Some("NATURAL JOIN joins on columns it does not name")
            } else {
                None
            };
            if let Some(reason) = all {
                let shown = ast[node].parent.unwrap_or(node);
                let expression = sql_of(&mut ast, &dialect, shown);
                usage
                    .unknown
                    .push(("*".to_owned(), expression, reason.to_owned()));
            }
            if ast.is(node, Kind::Column) && !accounted.contains(&node) {
                let shown = ast[node].parent.unwrap_or(node);
                let expression = sql_of(&mut ast, &dialect, shown);
                let names: Vec<String> = names_of(&ast, node).collect();
                for name in names {
                    usage.unknown.push((
                        name,
                        expression.clone(),
                        "read in a position which is not followed".to_owned(),
                    ));
                }
            }
        }
    }
    for (node, reason) in whole_rows(&ast, &statements) {
        let shown = ast[node].parent.unwrap_or(node);
        let table = if ast.is(node, Kind::Table) {
            writes::table_name(&ast, node)
        } else {
            None
        };
        let expression = sql_of(&mut ast, &dialect, shown);
        usage.whole.extend(table.map(|t| {
            let table = resolved(graph, &ast, node).unwrap_or(t);
            (table, expression, reason)
        }));
    }
    for &stmt in &statements {
        if let Effect::Unknown(names) = writes::effect(&ast, stmt) {
            let expression = sql_of(&mut ast, &dialect, stmt);
            for name in names {
                usage.whole.push((
                    name,
                    expression.clone(),
                    "a statement which is not understood names the table",
                ));
            }
        }
    }
    let mut once = HashSet::new();
    usage
        .whole
        .retain(|u| once.insert((u.0.clone(), u.1.clone())));
    let mut once = HashSet::new();
    usage.unknown.retain(|u| once.insert(u.clone()));
    Ok(usage)
}

/// The id of the table a table node names.
fn resolved(graph: &LineageGraph, ast: &Ast, table: NodeId) -> Option<String> {
    let read = analyze::raw_read(ast, table);
    (!read.table.is_empty()).then(|| read.resolve(|id| graph.has_file(id)))
}

/// The table nodes of which any column may be read, though none is named: those under a `*`,
/// those used as a row value, and those in a position which is not known to name its columns.
fn whole_rows(ast: &Ast, statements: &[NodeId]) -> Vec<(NodeId, &'static str)> {
    let base = |s: NodeId| ast.is(s, Kind::Table) && cte_of(ast, s).is_none();
    let selects = |node: NodeId| {
        std::iter::successors(ast[node].parent, |&n| ast[n].parent)
            .filter(|&n| ast.is(n, Kind::Select))
    };
    let mut out = Vec::new();
    for &stmt in statements {
        // statements which read no rows
        if ast.is_any(
            stmt,
            &[
                Kind::Describe,
                Kind::Grant,
                Kind::Revoke,
                Kind::Comment,
                Kind::Analyze,
                Kind::TruncateTable,
                Kind::Drop,
                Kind::Refresh,
                Kind::Use,
                Kind::Uncache,
                Kind::Show,
                Kind::Optimize,
            ],
        ) {
            continue;
        }
        let tables: Vec<NodeId> = ast
            .walk(stmt, true)
            .filter(|&n| ast.is(n, Kind::Table) && base(n))
            .collect();
        for node in ast.walk(stmt, true) {
            let is_star = |n: NodeId| ast.is(n, Kind::Star);
            let column = ast.is(node, Kind::Column);
            let qualified_star = column && ast.child(node, "this").is_some_and(is_star);
            let bare_star = is_star(node)
                && !ast[node]
                    .parent
                    .is_some_and(|p| ast.is_any(p, &[Kind::Count, Kind::Column]));
            let order_all = ast.is(node, Kind::Order)
                && list(ast, node, "expressions").into_iter().any(|o| {
                    ast.child(o, "this").is_some_and(|v| {
                        ast.is(v, Kind::Var) && ast.text(v, "this").eq_ignore_ascii_case("all")
                    })
                });
            if qualified_star || bare_star || order_all {
                let qualifier = if qualified_star {
                    ast.text(node, "table")
                } else {
                    ""
                };
                let named = selects(node).find_map(|s| {
                    let found: Vec<NodeId> = sources(ast, s)
                        .filter(|&t| {
                            qualifier.is_empty()
                                || ast.alias_or_name(t).eq_ignore_ascii_case(qualifier)
                        })
                        .collect();
                    (!found.is_empty()).then_some(found)
                });
                let reason = "a `*` may read the column";
                // a CTE or subquery passes on only what its own query names or stars
                match named {
                    Some(found) => {
                        out.extend(found.into_iter().filter(|&t| base(t)).map(|t| (t, reason)))
                    }
                    None => out.extend(tables.iter().map(|&t| (t, reason))),
                }
            } else if column {
                // `to_json(s)` and `to_json(m.s)` pass the whole row of the source `s`
                let (name, db) = (ast.name(node), ast.text(node, "table"));
                for s in selects(node) {
                    out.extend(
                        sources(ast, s)
                            .filter(|&t| {
                                base(t)
                                    && ast.alias_or_name(t).eq_ignore_ascii_case(name)
                                    && (db.is_empty() || ast.text(t, "db").eq_ignore_ascii_case(db))
                            })
                            .map(|t| (t, "may pass the whole row, with the column")),
                    );
                }
            }
        }
        let unknown = matches!(writes::effect(ast, stmt), Effect::Unknown(_));
        for &table in &tables {
            let Some(parent) = ast[table].parent else {
                continue;
            };
            let source = ast.is_any(parent, &[Kind::From, Kind::Join])
                && ast.child(parent, "this") == Some(table);
            // the table a statement writes, and the source of a MERGE, whose columns are named
            let written = |node: NodeId, parent: NodeId| {
                ast.is_any(
                    parent,
                    &[
                        Kind::Insert,
                        Kind::Merge,
                        Kind::Update,
                        Kind::Delete,
                        Kind::Create,
                        Kind::Copy,
                        Kind::Cache,
                    ],
                ) && (ast.child(parent, "this") == Some(node)
                    || (ast.is(parent, Kind::Merge) && ast.child(parent, "using") == Some(node)))
            };
            let target = written(table, parent)
                || (ast.is(parent, Kind::Schema)
                    && ast[parent].parent.is_some_and(|p| written(parent, p)));
            // REPLACE USING matches rows by columns of the target
            let holder = if ast.is(parent, Kind::Schema) {
                ast[parent].parent.unwrap_or(parent)
            } else {
                parent
            };
            let keyed = ast.is(holder, Kind::Insert) && !list(ast, holder, "using").is_empty();
            if unknown || keyed || !(source || target) {
                out.push((table, "read in a way which names no columns"));
            }
        }
    }
    out
}

/// The columns `select` reads. Those which name the output only are added to `accounted`.
fn reads_of(
    ast: &mut Ast,
    dialect: &Dialect,
    select: NodeId,
    accounted: &mut HashSet<NodeId>,
) -> Vec<Read> {
    let aliases: HashSet<String> = ast
        .expressions(select)
        .iter()
        .filter_map(Value::as_node)
        // `x AS x` names the column itself
        .filter(|&p| {
            ast.is(p, Kind::Alias) && !ast.alias(p).eq_ignore_ascii_case(ast.name(ast.unalias(p)))
        })
        .map(|p| ast.alias(p).to_lowercase())
        .collect();
    let mut places: Vec<(&'static str, NodeId, Vec<NodeId>)> = Vec::new();
    for join in list(ast, select, "joins") {
        if let Some(on) = ast.child(join, "on") {
            places.push(("join", join, vec![on]));
        }
    }
    for (key, clause) in [
        ("where", "where"),
        ("group", "group by"),
        ("having", "having"),
        ("qualify", "qualify"),
        ("order", "order by"),
        ("sort", "sort by"),
        ("cluster", "cluster by"),
        ("distribute", "distribute by"),
        ("distinct", "distinct"),
    ] {
        if let Some(node) = ast.child(select, key) {
            places.push((clause, node, vec![node]));
        }
    }
    for node in list(ast, select, "laterals") {
        places.push(("lateral view", node, vec![node]));
    }
    let projections: Vec<NodeId> = ast
        .expressions(select)
        .iter()
        .filter_map(Value::as_node)
        .collect();
    let windows = projections
        .iter()
        .copied()
        .chain(ast.child(select, "qualify"))
        .chain(list(ast, select, "windows"))
        .flat_map(|n| in_scope(ast, n, Kind::Window))
        .chain(list(ast, select, "windows"));
    for window in windows.collect::<BTreeSet<_>>() {
        let mut parts = list(ast, window, "partition_by");
        parts.extend(ast.child(window, "order"));
        places.push(("window", window, parts));
    }
    // those which reach the output are left out again by `used_by`
    for p in projections {
        places.push(("select", p, vec![p]));
    }

    let mut out = Vec::new();
    for (clause, shown, parts) in places {
        let expression = sql_of(ast, dialect, shown);
        let columns: Vec<NodeId> = parts
            .iter()
            .flat_map(|&p| in_scope(ast, p, Kind::Column))
            .collect();
        for column in columns {
            if ast
                .child(column, "this")
                .is_some_and(|t| ast.is(t, Kind::Star))
            {
                accounted.insert(column);
                continue;
            }
            let unqualified = ast.text(column, "table").is_empty();
            let alias = unqualified && aliases.contains(&ast.name(column).to_lowercase());
            // these mean the alias before the column
            if alias
                && matches!(
                    clause,
                    "order by" | "sort by" | "cluster by" | "distribute by"
                )
            {
                accounted.insert(column);
                continue;
            }
            out.push(Read {
                column,
                clause,
                expression: expression.clone(),
                alias: alias
                    && matches!(
                        clause,
                        "where" | "group by" | "having" | "qualify" | "select"
                    ),
                defines: false,
                ambiguous: false,
            });
        }
    }
    // USING names a column of both sides
    let joins = list(ast, select, "joins");
    for (i, &join) in joins.iter().enumerate() {
        let using = list(ast, join, "using");
        if using.is_empty() {
            continue;
        }
        let expression = sql_of(ast, dialect, join);
        // the FROM, the joins before and this one
        let tables: Vec<String> = sources(ast, select)
            .take(i + 2)
            .map(|s| ast.alias_or_name(s).to_owned())
            .collect();
        for ident in using {
            let name = ast.name(ident).to_owned();
            for (j, table) in tables.iter().enumerate() {
                let this = ast.create(
                    Kind::Identifier,
                    [("this", Value::Str(name.clone().into()))],
                );
                let table = ast.create(
                    Kind::Identifier,
                    [("this", Value::Str(table.clone().into()))],
                );
                let column = ast.create(
                    Kind::Column,
                    [("this", Value::Node(this)), ("table", Value::Node(table))],
                );
                out.push(Read {
                    column,
                    clause: "join",
                    expression: expression.clone(),
                    alias: false,
                    defines: false,
                    ambiguous: i > 0 && j <= i,
                });
            }
        }
    }
    out
}

fn list(ast: &Ast, node: NodeId, key: &str) -> Vec<NodeId> {
    ast.get(node, key)
        .items()
        .iter()
        .filter_map(Value::as_node)
        .collect()
}

/// The nodes of `kind` under `node`, not looking into subqueries.
fn in_scope(ast: &Ast, node: NodeId, kind: Kind) -> Vec<NodeId> {
    ast.walk_pruned(node, true, |n| {
        n != node && ast.is_any(n, &[Kind::Select, Kind::SetOperation])
    })
    .filter(|&n| ast.is(n, kind))
    .collect()
}

/// What `select` reads from: the tables and subqueries of its FROM and joins.
fn sources(ast: &Ast, select: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    ast.child(select, "from_")
        .into_iter()
        .chain(list(ast, select, "joins"))
        .filter_map(|n| ast.child(n, "this"))
}

/// The CTEs `node` can see from the queries around it and itself, outermost first.
fn visible_ctes(ast: &Ast, node: NodeId) -> Vec<NodeId> {
    let mut levels = Vec::new();
    let mut inside = None;
    let mut at = Some(node);
    while let Some(n) = at {
        if let Some(with) = ast.child(n, "with_") {
            let mut ctes = list(ast, with, "expressions");
            // a CTE sees only the ones before it
            if let Some(i) = ctes.iter().position(|&c| Some(c) == inside) {
                let itself = matches!(ast.get(with, "recursive"), Value::Bool(true));
                ctes.truncate(i + usize::from(itself));
            }
            levels.push(ctes);
        }
        if ast.is(n, Kind::CTE) {
            inside = Some(n);
        }
        at = ast[n].parent;
    }
    levels.into_iter().rev().flatten().collect()
}

pub(crate) fn sql_of(ast: &mut Ast, dialect: &Dialect, node: NodeId) -> String {
    let mut opts = GeneratorOptions::default();
    opts.comments = false;
    let raw = dialect.generate(ast, node, opts).unwrap_or_default();
    truncate_utf8(raw.trim(), MAX_EXPR_BYTES).0.to_owned()
}

/// The CTE a table name refers to, if it is one.
pub(crate) fn cte_of(ast: &Ast, table: NodeId) -> Option<NodeId> {
    if !ast.text(table, "db").is_empty() {
        return None;
    }
    let name = ast.name(table);
    visible_ctes(ast, table)
        .into_iter()
        .rev()
        .find(|&c| ast.alias(c).eq_ignore_ascii_case(name))
}

/// The CTEs and subqueries `select` reads from, with their names.
fn inner_queries(ast: &Ast, select: NodeId) -> Vec<(String, NodeId)> {
    sources(ast, select)
        .filter_map(|s| {
            let query = if ast.is(s, Kind::Table) {
                ast.child(cte_of(ast, s)?, "this")?
            } else {
                ast.child(s, "this")?
            };
            Some((ast.alias_or_name(s).to_owned(), query))
        })
        .collect()
}

/// The tables `query` takes its rows from, looking through CTEs and subqueries.
pub(crate) fn tables_of(ast: &Ast, query: NodeId) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut seen = HashSet::new();
    let mut stack = vec![query];
    while let Some(query) = stack.pop() {
        if !seen.insert(query) {
            continue;
        }
        if ast.is(query, Kind::SetOperation) {
            stack.extend(ast.child(query, "this"));
            stack.extend(ast.child(query, "expression"));
            continue;
        }
        for source in sources(ast, query) {
            if !ast.is(source, Kind::Table) {
                stack.extend(ast.child(source, "this"));
            } else if let Some(cte) = cte_of(ast, source) {
                stack.extend(ast.child(cte, "this"));
            } else {
                let name = [
                    ast.text(source, "catalog"),
                    ast.text(source, "db"),
                    ast.name(source),
                ];
                let name: Vec<&str> = name.into_iter().filter(|p| !p.is_empty()).collect();
                out.insert(name.join(".").to_lowercase());
            }
        }
    }
    out.into_iter().collect()
}

/// The JOIN, WHERE, GROUP BY, HAVING and QUALIFY of `select`, then those of the CTEs and
/// subqueries it reads from, each with its name.
pub(crate) fn clauses_of(
    ast: &mut Ast,
    dialect: &Dialect,
    select: NodeId,
    seen: &mut HashMap<NodeId, ()>,
    prefix: &str,
    out: &mut Vec<String>,
) {
    if seen.insert(select, ()).is_some() {
        return;
    }
    if ast.is(select, Kind::SetOperation) {
        for side in ["this", "expression"] {
            if let Some(side) = ast.child(select, side) {
                clauses_of(ast, dialect, side, seen, prefix, out);
            }
        }
        return;
    }
    let mut nodes = list(ast, select, "joins");
    for key in ["where", "group", "having", "qualify"] {
        nodes.extend(ast.child(select, key));
    }
    for node in nodes {
        let text = format!("{prefix}{}", sql_of(ast, dialect, node));
        if !out.contains(&text) {
            out.push(text);
        }
    }
    for (name, query) in inner_queries(ast, select) {
        let prefix = format!("in {name}: ");
        clauses_of(ast, dialect, query, seen, &prefix, out);
    }
}
