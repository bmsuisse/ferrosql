use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use ferrosql::partial_lineage::TableSchema;
use serde::Serialize;

use crate::analyze::{self, Coverage, LineageGraph};
use crate::mcp::truncate_utf8;
use crate::notebook::NotebookPlace;
use crate::trace::find_column;
use crate::usage::{self, UsedBy, UsedByUnknown};

const MAX_SQL_CACHE_BYTES: u64 = 1024 * 1024;
const MAX_SNIPPET_BYTES: usize = 220;
const MAX_HUBS: usize = 10;
const MAX_ERROR_TABLES: usize = 50;

pub(crate) struct CachedSqlFile {
    pub(crate) table: String,
    pub(crate) file: String,
    pub(crate) text: String,
    pub(crate) ascii_lower: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct SearchTableHit {
    pub id: String,
    pub layer: String,
    pub columns: usize,
    pub unresolved: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct SearchColumnHit {
    pub table: String,
    pub column: String,
    pub layer: String,
}

#[derive(Clone, Serialize)]
pub struct SearchSqlHit {
    pub table: String,
    pub file: String,
    pub line: usize,
    pub snippet: String,
}

#[derive(Clone, Serialize)]
pub struct SearchResponse {
    pub query: String,
    pub tables: Vec<SearchTableHit>,
    pub columns: Vec<SearchColumnHit>,
    pub sql: Vec<SearchSqlHit>,
    /// All matches, of which the lists may hold only a page.
    pub total_tables: usize,
    pub total_columns: usize,
    pub total_sql: usize,
    pub offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub truncated: bool,
}

/// Keeps the `limit` entries from `offset` on.
pub(crate) fn page<T>(list: &mut Vec<T>, offset: usize, limit: usize) {
    list.drain(..offset.min(list.len()));
    list.truncate(limit);
}

/// Where the next page starts, if a list does not reach its total: `(entries, total)` of each.
pub(crate) fn next_offset(offset: usize, lists: &[(usize, usize)]) -> Option<usize> {
    lists
        .iter()
        .map(|&(len, total)| (offset.saturating_add(len), total))
        .filter(|(end, total)| end < total)
        .map(|(end, _)| end)
        .min()
}

impl SearchResponse {
    /// Sets `next_offset` and `truncated` after matches were left out.
    pub(crate) fn mark_page(&mut self) {
        self.next_offset = next_offset(
            self.offset,
            &[
                (self.tables.len(), self.total_tables),
                (self.columns.len(), self.total_columns),
                (self.sql.len(), self.total_sql),
            ],
        );
        self.truncated = self.next_offset.is_some() || self.offset > 0;
    }
}

#[derive(Clone, Serialize)]
pub struct ImpactTable {
    pub id: String,
    pub layer: String,
    pub depth: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct ImpactColumn {
    pub table: String,
    pub column: String,
    pub depth: usize,
}

#[derive(Clone, Serialize)]
pub struct ImpactResponse {
    pub table: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    pub affected_tables: Vec<ImpactTable>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub affected_columns: Vec<ImpactColumn>,
    /// All affected tables and columns, of which the lists may hold only a page.
    pub total_tables: usize,
    pub total_columns: usize,
    pub total_used_by: usize,
    pub total_used_by_unknown: usize,
    pub offset: usize,
    /// Where the next page starts, if the lists do not reach the totals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub used_by: Vec<UsedBy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub used_by_unknown: Vec<UsedByUnknown>,
    pub truncated: bool,
    pub coverage: Coverage,
}

pub const MAX_IMPACT_ENTRIES: usize = 500;

impl ImpactResponse {
    /// Keeps `limit` (1 to [`MAX_IMPACT_ENTRIES`]) entries of each list from `offset` on.
    pub fn page(&mut self, offset: usize, limit: usize) {
        let limit = limit.clamp(1, MAX_IMPACT_ENTRIES);
        self.offset = offset;
        page(&mut self.affected_tables, offset, limit);
        page(&mut self.affected_columns, offset, limit);
        page(&mut self.used_by, offset, limit);
        page(&mut self.used_by_unknown, offset, limit);
        self.mark_page();
    }

    /// Sets `next_offset` and `truncated` after entries were left out.
    pub(crate) fn mark_page(&mut self) {
        self.next_offset = next_offset(
            self.offset,
            &[
                (self.affected_tables.len(), self.total_tables),
                (self.affected_columns.len(), self.total_columns),
                (self.used_by.len(), self.total_used_by),
                (self.used_by_unknown.len(), self.total_used_by_unknown),
            ],
        );
        self.truncated |= self.next_offset.is_some() || self.offset > 0;
    }
}

#[derive(Clone, Serialize)]
pub struct LayerCount {
    pub layer: String,
    pub count: usize,
}

#[derive(Clone, Serialize)]
pub struct HubTable {
    pub id: String,
    pub layer: String,
    pub count: usize,
}

#[derive(Clone, Serialize)]
pub struct ErrorTable {
    pub id: String,
    pub layer: String,
    pub error: String,
}

#[derive(Clone, Serialize)]
pub struct AmbiguousName {
    pub name: String,
    /// The tables of the files it may mean.
    pub tables: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct WriteGap {
    pub table: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub reason: String,
}

#[derive(Clone, Serialize)]
pub struct CodebaseSummary {
    pub tables: usize,
    pub edges: usize,
    pub columns: usize,
    pub unresolved: usize,
    pub errors: usize,
    pub sources: usize,
    pub leaves: usize,
    pub by_layer: Vec<LayerCount>,
    pub top_upstream: Vec<HubTable>,
    pub top_downstream: Vec<HubTable>,
    pub error_tables: Vec<ErrorTable>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ambiguous_names: Vec<AmbiguousName>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub write_gaps: Vec<WriteGap>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hook_files: Vec<String>,
    /// Notebooks which are not read, and the places of notebooks which may read any table.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notebook_gaps: Vec<NotebookPlace>,
    pub coverage: Coverage,
    /// Into `error_tables`, `ambiguous_names`, `write_gaps`, `hook_files` and `notebook_gaps`.
    pub offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
}

impl CodebaseSummary {
    /// Keeps a page of `error_tables`, `ambiguous_names`, `write_gaps`, `hook_files` and
    /// `notebook_gaps` from `offset` on.
    pub fn page(&mut self, offset: usize) {
        self.offset = offset;
        page(&mut self.error_tables, offset, MAX_ERROR_TABLES);
        page(&mut self.ambiguous_names, offset, MAX_ERROR_TABLES);
        page(&mut self.write_gaps, offset, MAX_ERROR_TABLES);
        page(&mut self.hook_files, offset, MAX_ERROR_TABLES);
        page(&mut self.notebook_gaps, offset, MAX_ERROR_TABLES);
        self.mark_page();
    }

    pub(crate) fn mark_page(&mut self) {
        self.next_offset = next_offset(
            self.offset,
            &[
                (self.error_tables.len(), self.errors),
                (self.ambiguous_names.len(), self.coverage.ambiguous_names),
                (self.write_gaps.len(), self.coverage.write_gaps),
                (self.hook_files.len(), self.coverage.hook_files),
                (self.notebook_gaps.len(), self.coverage.notebook_gaps),
            ],
        );
    }
}

pub(crate) fn load_sql_cache(graph: &LineageGraph) -> Vec<CachedSqlFile> {
    let mut files: Vec<_> = graph
        .tables()
        .keys()
        .filter_map(|id| {
            let (rel, abs) = graph.sql_file(id)?;
            Some((id.clone(), rel.to_owned(), abs.to_path_buf()))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    analyze::par_map(&files, analyze::WORKER_STACK_BYTES, |(table, file, abs)| {
        let meta = std::fs::metadata(abs).ok()?;
        if meta.len() > MAX_SQL_CACHE_BYTES {
            return None;
        }
        let text = std::fs::read_to_string(abs).ok()?;
        let ascii_lower = text.is_ascii().then(|| text.to_ascii_lowercase());
        Some(CachedSqlFile {
            table: table.clone(),
            file: file.clone(),
            text,
            ascii_lower,
        })
    })
    .into_iter()
    .flatten()
    .collect()
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    let nb = needle_lower.as_bytes();
    if nb.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let hb = haystack.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        let first_lo = nb[0];
        let first_hi = first_lo.to_ascii_uppercase();
        let rest = &nb[1..];
        let limit = hb.len() - nb.len();
        let mut i = 0;
        while i <= limit {
            let b = hb[i];
            if (b == first_lo || b == first_hi)
                && hb[i + 1..i + nb.len()].eq_ignore_ascii_case(rest)
            {
                return true;
            }
            i += 1;
        }
        false
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

fn sql_hit(entry: &CachedSqlFile, line: usize, text: &str) -> SearchSqlHit {
    SearchSqlHit {
        table: entry.table.clone(),
        file: entry.file.clone(),
        line,
        snippet: truncate_utf8(text.trim(), MAX_SNIPPET_BYTES).0.to_owned(),
    }
}

/// Counts one match, and builds it only if it is on the page.
fn keep<T>(
    list: &mut Vec<T>,
    total: &mut usize,
    (offset, limit): (usize, usize),
    hit: impl FnOnce() -> T,
) {
    if *total >= offset && list.len() < limit {
        list.push(hit());
    }
    *total += 1;
}

pub(crate) fn search(
    graph: &LineageGraph,
    query: &str,
    offset: usize,
    limit: usize,
) -> SearchResponse {
    let trimmed = query.trim();
    let mut found = SearchResponse {
        query: trimmed.to_owned(),
        tables: Vec::new(),
        columns: Vec::new(),
        sql: Vec::new(),
        total_tables: 0,
        total_columns: 0,
        total_sql: 0,
        offset,
        next_offset: None,
        truncated: false,
    };
    if trimmed.is_empty() {
        return found;
    }
    let needle = trimmed.to_lowercase();
    let needle_ascii = needle.is_ascii();
    let has_newline = needle.contains('\n');
    // a page of nothing would never move on
    let page = (offset, limit.max(1));

    for info in graph.tables().values() {
        let id_match = contains_ci(&info.id, &needle);
        let layer_match = !id_match && contains_ci(&info.layer, &needle);
        if id_match || layer_match {
            keep(&mut found.tables, &mut found.total_tables, page, || {
                SearchTableHit {
                    id: info.id.clone(),
                    layer: info.layer.clone(),
                    columns: info.columns.len(),
                    unresolved: info
                        .columns
                        .iter()
                        .filter(|c| !c.unresolved.is_empty())
                        .count(),
                    error: info.error.clone(),
                }
            });
        }
        for col in &info.columns {
            if contains_ci(&col.name, &needle) {
                keep(&mut found.columns, &mut found.total_columns, page, || {
                    SearchColumnHit {
                        table: info.id.clone(),
                        column: col.name.clone(),
                        layer: info.layer.clone(),
                    }
                });
            }
        }
    }

    if !has_newline {
        let cached = graph.sql_cache();
        for entry in cached {
            if needle_ascii && let Some(lower) = entry.ascii_lower.as_deref() {
                let mut search_from = 0usize;
                let mut line_no = 1usize;
                let mut line_start = 0usize;
                let bytes = lower.as_bytes();
                while let Some(rel_pos) = lower[search_from..].find(&needle) {
                    let match_pos = search_from + rel_pos;
                    let between = &bytes[line_start..match_pos];
                    if let Some(last_nl) = between.iter().rposition(|&b| b == b'\n') {
                        line_no += between.iter().filter(|&&b| b == b'\n').count();
                        line_start += last_nl + 1;
                    }
                    let line_end = bytes[match_pos..]
                        .iter()
                        .position(|&b| b == b'\n')
                        .map_or(bytes.len(), |p| match_pos + p);
                    let raw_line = &entry.text[line_start..line_end];
                    let raw_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                    keep(&mut found.sql, &mut found.total_sql, page, || {
                        sql_hit(entry, line_no, raw_line)
                    });
                    if line_end >= bytes.len() {
                        break;
                    }
                    line_start = line_end + 1;
                    line_no += 1;
                    search_from = line_start;
                }
            } else {
                for (idx, line) in entry.text.lines().enumerate() {
                    if contains_ci(line, &needle) {
                        keep(&mut found.sql, &mut found.total_sql, page, || {
                            sql_hit(entry, idx + 1, line)
                        });
                    }
                }
            }
        }
    }

    found.mark_page();
    found
}

pub(crate) fn impact(
    graph: &LineageGraph,
    table: &str,
    column: Option<&str>,
    max_depth: usize,
) -> Option<ImpactResponse> {
    let info = graph.table(table)?;
    let depth_cap = max_depth.clamp(1, 32);

    let mut seen_tables = HashSet::new();
    seen_tables.insert(info.id.clone());
    let mut queue = VecDeque::new();
    queue.push_back((info.id.clone(), 0_usize));
    let mut affected_tables = Vec::new();
    let mut truncated = false;

    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= depth_cap {
            if !graph.direct_downstream(&cur).is_empty() {
                truncated = true;
            }
            continue;
        }
        for next in graph.direct_downstream(&cur) {
            if !seen_tables.insert(next.clone()) {
                continue;
            }
            let next_info = graph.table(next);
            affected_tables.push(ImpactTable {
                id: next.clone(),
                layer: next_info.map_or_else(|| "unknown".to_owned(), |t| t.layer.clone()),
                depth: depth + 1,
                file: next_info.and_then(|t| t.file.clone()),
            });
            queue.push_back((next.clone(), depth + 1));
        }
    }
    affected_tables.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.id.cmp(&b.id)));

    let mut affected_columns = Vec::new();
    let mut used_by = Vec::new();
    let mut used_by_unknown = Vec::new();
    let mut global_unknown = Vec::new();
    let mut col_name_out = None;

    if let Some(col_raw) = column {
        let col = find_column(info, col_raw)
            .map(|c| c.name.clone())
            .or_else(|| usage::unlisted_column(graph, &info.id, col_raw).map(|c| c.name))?;
        col_name_out = Some(col.clone());

        let rev = graph.rev_columns();

        let mut seen_cols = HashSet::new();
        seen_cols.insert((info.id.clone(), col.to_lowercase()));
        let mut cqueue = VecDeque::new();
        cqueue.push_back((info.id.clone(), col.clone(), 0_usize));
        while let Some((cur_table, cur_col, depth)) = cqueue.pop_front() {
            if depth >= depth_cap {
                truncated = true;
                continue;
            }
            let Some(nexts) = rev.get(&(cur_table, cur_col.to_lowercase())) else {
                continue;
            };
            for (nt, nc) in nexts {
                if !seen_cols.insert((nt.clone(), nc.to_lowercase())) {
                    continue;
                }
                affected_columns.push(ImpactColumn {
                    table: nt.clone(),
                    column: nc.clone(),
                    depth: depth + 1,
                });
                cqueue.push_back((nt.clone(), nc.clone(), depth + 1));
            }
        }
        affected_columns.sort_by(|a, b| {
            a.depth
                .cmp(&b.depth)
                .then_with(|| a.table.cmp(&b.table))
                .then_with(|| a.column.cmp(&b.column))
        });

        (used_by, used_by_unknown, global_unknown) =
            usage::all_used_by_split(graph, &info.id, &col);
    }

    let key = |u: &UsedByUnknown| (u.table.clone(), u.reason.clone(), u.file.clone(), u.cell);
    let mut listed: HashSet<_> = used_by_unknown.iter().map(key).collect();
    let mut shown = HashSet::new();
    let ids = std::iter::once(&info.id).chain(affected_tables.iter().map(|t| &t.id));
    for id in ids {
        let mut found = usage::unlinked_unknown(graph, id);
        for place in graph.notebooks_reading(id) {
            // a notebook which names a table reads it; of a column that is not known
            if column.is_none() && place.reason.is_empty() {
                if shown.insert((&place.file, place.cell, &place.expression)) {
                    used_by.push(UsedBy {
                        table: String::new(),
                        file: place.file.clone(),
                        clause: "notebook",
                        expression: place.expression.clone(),
                        cell: place.cell,
                    });
                }
            } else {
                found.push(usage::notebook_unknown(place));
            }
        }
        for found in found {
            if listed.insert(key(&found)) {
                used_by_unknown.push(found);
            }
        }
    }
    // Keep repo-wide unknowns after all table/column-specific entries so caps never hide specifics.
    if column.is_none() {
        for found in graph.notebook_gaps().iter().map(usage::notebook_unknown) {
            if listed.insert(key(&found)) {
                used_by_unknown.push(found);
            }
        }
    } else {
        for found in global_unknown {
            if listed.insert(key(&found)) {
                used_by_unknown.push(found);
            }
        }
    }

    let item_unresolved = match col_name_out.as_deref() {
        Some(col_name) => find_column(info, col_name).is_some_and(|c| !c.unresolved.is_empty()),
        None => info.error.is_some() || info.columns.iter().any(|c| !c.unresolved.is_empty()),
    };
    let mut coverage = graph.coverage();
    coverage.complete = coverage.complete && !item_unresolved && used_by_unknown.is_empty();

    Some(ImpactResponse {
        table: info.id.clone(),
        column: col_name_out,
        total_tables: affected_tables.len(),
        total_columns: affected_columns.len(),
        total_used_by: used_by.len(),
        total_used_by_unknown: used_by_unknown.len(),
        offset: 0,
        next_offset: None,
        affected_tables,
        affected_columns,
        used_by,
        used_by_unknown,
        truncated,
        coverage,
    })
}

pub(crate) fn codebase_summary(graph: &LineageGraph) -> CodebaseSummary {
    let tables_map = graph.tables();
    let edges = graph.edges();
    let mut columns = 0_usize;
    let mut unresolved = 0_usize;
    let mut errors = 0_usize;
    let mut by_layer: BTreeMap<String, usize> = BTreeMap::new();
    let mut in_deg: HashMap<&str, usize> = HashMap::new();
    let mut out_deg: HashMap<&str, usize> = HashMap::new();
    let mut error_tables = Vec::new();

    for (from, to) in &edges {
        *out_deg.entry(*from).or_default() += 1;
        *in_deg.entry(*to).or_default() += 1;
    }

    let mut sources = 0_usize;
    let mut leaves = 0_usize;
    for info in tables_map.values() {
        columns += info.columns.len();
        unresolved += info
            .columns
            .iter()
            .filter(|c| !c.unresolved.is_empty())
            .count();
        *by_layer.entry(info.layer.clone()).or_default() += 1;
        if in_deg.get(info.id.as_str()).copied().unwrap_or(0) == 0 {
            sources += 1;
        }
        if out_deg.get(info.id.as_str()).copied().unwrap_or(0) == 0 {
            leaves += 1;
        }
    }

    for (id, _, why) in graph.error_tables() {
        let Some(info) = tables_map.get(id) else {
            continue;
        };
        errors += 1;
        let err = crate::meta::strip_ansi(info.error.as_deref().unwrap_or(why));
        error_tables.push(ErrorTable {
            id: info.id.clone(),
            layer: info.layer.clone(),
            error: truncate_utf8(&err, MAX_SNIPPET_BYTES).0.to_owned(),
        });
    }

    let mut top_upstream: Vec<HubTable> = in_deg
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(id, count)| HubTable {
            id: id.to_owned(),
            layer: tables_map
                .get(id)
                .map_or_else(|| "unknown".to_owned(), |t| t.layer.clone()),
            count,
        })
        .collect();
    top_upstream.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.id.cmp(&b.id)));
    top_upstream.truncate(MAX_HUBS);

    let mut top_downstream: Vec<HubTable> = out_deg
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(id, count)| HubTable {
            id: id.to_owned(),
            layer: tables_map
                .get(id)
                .map_or_else(|| "unknown".to_owned(), |t| t.layer.clone()),
            count,
        })
        .collect();
    top_downstream.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.id.cmp(&b.id)));
    top_downstream.truncate(MAX_HUBS);

    let mut layers: Vec<LayerCount> = by_layer
        .into_iter()
        .map(|(layer, count)| LayerCount { layer, count })
        .collect();
    layers.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.layer.cmp(&b.layer)));

    let mut write_gaps: Vec<WriteGap> = graph
        .write_gaps()
        .iter()
        .map(|(table, reason)| WriteGap {
            table: table.clone(),
            file: graph.sql_file(table).map(|(rel, _)| rel.to_owned()),
            reason: reason.clone(),
        })
        .collect();
    write_gaps.sort_by(|a, b| a.table.cmp(&b.table));

    CodebaseSummary {
        tables: tables_map.len(),
        edges: edges.len(),
        columns,
        unresolved,
        errors,
        sources,
        leaves,
        by_layer: layers,
        top_upstream,
        top_downstream,
        error_tables,
        ambiguous_names: graph
            .ambiguous()
            .iter()
            .map(|(name, tables)| AmbiguousName {
                name: name.clone(),
                tables: tables.clone(),
            })
            .collect(),
        write_gaps,
        hook_files: graph.hook_files().to_vec(),
        notebook_gaps: graph.notebook_gaps().to_vec(),
        coverage: graph.coverage(),
        offset: 0,
        next_offset: None,
    }
}

pub(crate) fn schemas(graph: &LineageGraph) -> Vec<(String, TableSchema)> {
    graph
        .tables()
        .values()
        .filter(|t| !graph.is_function_file(&t.id))
        .map(|t| {
            let names = t.columns.iter().map(|c| c.name.as_str());
            let schema = analyze::table_schema(names, t.file.is_some() && t.error.is_none());
            (t.id.clone(), schema)
        })
        .collect()
}
