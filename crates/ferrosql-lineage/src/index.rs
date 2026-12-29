use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use ferrosql::partial_lineage::TableSchema;
use serde::Serialize;

use crate::analyze::{self, Coverage, LineageGraph};
use crate::mcp::truncate_utf8;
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
    pub truncated: bool,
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
    /// Keeps `limit` (1 to [`MAX_IMPACT_ENTRIES`]) tables and columns from `offset` on.
    pub fn page(&mut self, offset: usize, limit: usize) {
        let limit = limit.clamp(1, MAX_IMPACT_ENTRIES);
        self.offset = offset;
        self.affected_tables = std::mem::take(&mut self.affected_tables)
            .into_iter()
            .skip(offset)
            .take(limit)
            .collect();
        self.affected_columns = std::mem::take(&mut self.affected_columns)
            .into_iter()
            .skip(offset)
            .take(limit)
            .collect();
        self.mark_page();
    }

    /// Sets `next_offset` and `truncated` after entries were left out.
    pub(crate) fn mark_page(&mut self) {
        let offset = self.offset;
        let next = [
            (self.affected_tables.len(), self.total_tables),
            (self.affected_columns.len(), self.total_columns),
        ]
        .into_iter()
        .map(|(len, total)| (offset.saturating_add(len), total))
        .filter(|(end, total)| end < total)
        .map(|(end, _)| end)
        .min();
        self.next_offset = next;
        self.truncated |= next.is_some() || offset > 0;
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
    pub coverage: Coverage,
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

pub(crate) fn search(graph: &LineageGraph, query: &str, limit: usize) -> SearchResponse {
    let trimmed = query.trim();
    if trimmed.is_empty() || limit == 0 {
        return SearchResponse {
            query: trimmed.to_owned(),
            tables: Vec::new(),
            columns: Vec::new(),
            sql: Vec::new(),
            truncated: false,
        };
    }
    let needle = trimmed.to_lowercase();
    let needle_ascii = needle.is_ascii();
    let has_newline = needle.contains('\n');
    let per_bucket = limit;
    let mut tables = Vec::new();
    let mut columns = Vec::new();
    let mut sql = Vec::new();
    let mut truncated = false;

    for info in graph.tables().values() {
        let id_match = contains_ci(&info.id, &needle);
        let layer_match = !id_match && contains_ci(&info.layer, &needle);
        if id_match || layer_match {
            if tables.len() < per_bucket {
                tables.push(SearchTableHit {
                    id: info.id.clone(),
                    layer: info.layer.clone(),
                    columns: info.columns.len(),
                    unresolved: info
                        .columns
                        .iter()
                        .filter(|c| !c.unresolved.is_empty())
                        .count(),
                    error: info.error.clone(),
                });
            } else {
                truncated = true;
            }
        }
        if columns.len() < per_bucket {
            for col in &info.columns {
                if contains_ci(&col.name, &needle) {
                    if columns.len() < per_bucket {
                        columns.push(SearchColumnHit {
                            table: info.id.clone(),
                            column: col.name.clone(),
                            layer: info.layer.clone(),
                        });
                    } else {
                        truncated = true;
                        break;
                    }
                }
            }
        } else {
            truncated = true;
        }
    }

    if !has_newline {
        let cached = graph.sql_cache();
        'outer: for entry in cached {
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
                    if sql.len() < per_bucket {
                        let trimmed_line = raw_line.trim();
                        let snippet = truncate_utf8(trimmed_line, MAX_SNIPPET_BYTES).0;
                        sql.push(SearchSqlHit {
                            table: entry.table.clone(),
                            file: entry.file.clone(),
                            line: line_no,
                            snippet: snippet.to_owned(),
                        });
                    } else {
                        truncated = true;
                        break 'outer;
                    }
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
                        if sql.len() < per_bucket {
                            let trimmed_line = line.trim();
                            let snippet = truncate_utf8(trimmed_line, MAX_SNIPPET_BYTES).0;
                            sql.push(SearchSqlHit {
                                table: entry.table.clone(),
                                file: entry.file.clone(),
                                line: idx + 1,
                                snippet: snippet.to_owned(),
                            });
                        } else {
                            truncated = true;
                            break 'outer;
                        }
                    }
                }
            }
        }
    }

    SearchResponse {
        query: trimmed.to_owned(),
        tables,
        columns,
        sql,
        truncated,
    }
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

        let (ub, ub_unk, cut) = usage::used_by(graph, &info.id, &col);
        used_by = ub;
        used_by_unknown = ub_unk;
        truncated |= cut;
    }

    let mut listed: HashSet<(String, String)> = used_by_unknown
        .iter()
        .map(|u| (u.table.clone(), u.reason.clone()))
        .collect();
    for id in std::iter::once(&info.id).chain(affected_tables.iter().map(|t| &t.id)) {
        for found in usage::unlinked_unknown(graph, id) {
            if listed.insert((found.table.clone(), found.reason.clone())) {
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
        if error_tables.len() < MAX_ERROR_TABLES {
            let err = info.error.as_deref().unwrap_or(why);
            error_tables.push(ErrorTable {
                id: info.id.clone(),
                layer: info.layer.clone(),
                error: truncate_utf8(err, MAX_SNIPPET_BYTES).0.to_owned(),
            });
        }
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
            .take(MAX_ERROR_TABLES)
            .map(|(name, tables)| AmbiguousName {
                name: name.clone(),
                tables: tables.clone(),
            })
            .collect(),
        coverage: graph.coverage(),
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
