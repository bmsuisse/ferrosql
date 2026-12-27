use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde::Deserialize;

use crate::{analyze, meta};

const DETAIL_CONCURRENCY: usize = 4;
const MAX_POLLS: usize = 60;
const POLL_DELAY: Duration = Duration::from_millis(500);
const META_FILE: &str = meta::GENERATED_FILE;

const DUCKDB_QUERY: &str = "\
SELECT database_name, schema_name, table_name AS name, estimated_size AS rows, false AS is_view \
FROM duckdb_tables() WHERE NOT internal \
UNION ALL \
SELECT database_name, schema_name, view_name AS name, NULL AS rows, true AS is_view \
FROM duckdb_views() WHERE NOT internal";

pub trait Runner: Sync {
    fn run(&self, program: &str, args: &[&str]) -> Result<String, String>;
}

pub struct CliRunner;

impl Runner for CliRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .map_err(|e| format!("failed to run {program}: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let msg = stderr.trim();
            return Err(if msg.is_empty() {
                format!("{program} exited with {}", output.status)
            } else {
                format!("{program}: {msg}")
            });
        }
        String::from_utf8(output.stdout)
            .map_err(|e| format!("{program} produced invalid UTF-8: {e}"))
    }
}

struct TableUpdate {
    values: BTreeMap<String, toml::Value>,
    last_altered: Option<String>,
}

#[derive(Deserialize)]
struct DuckRow {
    #[serde(default)]
    database_name: Option<String>,
    #[serde(default)]
    schema_name: Option<String>,
    name: String,
    #[serde(default)]
    rows: Option<u64>,
    #[serde(default)]
    is_view: bool,
}

#[derive(Deserialize)]
struct StatementResponse {
    #[serde(default)]
    statement_id: Option<String>,
    status: StatementStatus,
    #[serde(default)]
    manifest: Option<StatementManifest>,
    #[serde(default)]
    result: Option<StatementResult>,
}

#[derive(Deserialize)]
struct StatementStatus {
    state: String,
    #[serde(default)]
    error: Option<StatementError>,
}

#[derive(Deserialize)]
struct StatementError {
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct StatementManifest {
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    total_chunk_count: Option<u64>,
    #[serde(default)]
    schema: Option<StatementSchema>,
}

#[derive(Deserialize)]
struct StatementSchema {
    #[serde(default)]
    columns: Option<Vec<StatementColumn>>,
}

#[derive(Deserialize)]
struct StatementColumn {
    name: String,
}

#[derive(Deserialize)]
struct StatementResult {
    #[serde(default)]
    next_chunk_index: Option<u64>,
    #[serde(default)]
    data_array: Option<Vec<Vec<serde_json::Value>>>,
}

struct QueryResult {
    columns: Vec<String>,
    rows: Vec<Vec<serde_json::Value>>,
}

struct DetailTarget {
    id: String,
    catalog: String,
    schema: String,
    table: String,
    last_altered: Option<String>,
}

pub fn run(folder: &Path, database: &str, warehouse: Option<&str>) -> Result<(), String> {
    run_with_runner(folder, database, warehouse, &CliRunner, POLL_DELAY)
}

pub fn run_with_runner(
    folder: &Path,
    database: &str,
    warehouse: Option<&str>,
    runner: &dyn Runner,
    poll_delay: Duration,
) -> Result<(), String> {
    let folder = std::fs::canonicalize(folder)
        .map_err(|e| format!("invalid folder {}: {e}", folder.display()))?;
    if !folder.is_dir() {
        return Err(format!("folder is not a directory: {}", folder.display()));
    }

    let (graph, _) = analyze::analyze(&folder)?;
    let table_ids: Vec<String> = graph.summaries().into_iter().map(|s| s.id).collect();

    // only the generated file is written; the user's own files are never touched
    let meta_path = folder.join(META_FILE);
    if meta_path.is_symlink() {
        return Err(format!("{META_FILE}: refusing to use a symlink"));
    }
    let mut root = match meta::read_capped(&meta_path, meta::MAX_META_BYTES)? {
        Some(text) => toml::from_str::<toml::Table>(text.strip_prefix('\u{feff}').unwrap_or(&text))
            .map_err(|e| format!("{META_FILE}: {e}"))?,
        None => toml::Table::new(),
    };

    let mut failed = 0;
    let updates = if database.eq_ignore_ascii_case("databricks") {
        let env_wh = std::env::var("DATABRICKS_WAREHOUSE_ID").ok();
        let wh = warehouse
            .or(env_wh.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing --warehouse or DATABRICKS_WAREHOUSE_ID".to_owned())?;
        if wh.chars().any(char::is_control) {
            return Err("invalid warehouse id".to_owned());
        }
        let (updates, errors) = sync_databricks(&table_ids, &root, wh, runner, poll_delay)?;
        failed = errors;
        updates
    } else {
        sync_duckdb(&table_ids, database, runner)?
    };

    apply_updates(&mut root, &updates);

    let out = toml::to_string_pretty(&root).map_err(|e| format!("failed to format TOML: {e}"))?;
    let tmp_path = folder.join(".lineage.meta.generated.toml.tmp");
    // the scanned folder may hold a symlink under this name, which a plain write would follow
    let _ = std::fs::remove_file(&tmp_path);
    std::fs::File::create_new(&tmp_path)
        .and_then(|mut file| {
            if let Ok(old) = std::fs::metadata(&meta_path) {
                file.set_permissions(old.permissions())?;
            }
            file.write_all(out.as_bytes())
        })
        .map_err(|e| format!("failed to write {}: {e}", tmp_path.display()))?;
    if let Err(e) = std::fs::rename(&tmp_path, &meta_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed to write {}: {e}", meta_path.display()));
    }
    println!(
        "updated {} tables in {}",
        updates.len(),
        meta::printable(&meta_path.display().to_string())
    );
    if failed > 0 {
        return Err(format!(
            "partial sync: {failed} catalogs or tables could not be read, their entries are unchanged"
        ));
    }
    Ok(())
}

fn validate_ident(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("empty identifier".to_owned());
    }
    if name.chars().any(|c| c == '`' || c.is_control()) {
        return Err(format!("invalid identifier: {name:?}"));
    }
    Ok(())
}

fn quote_ident(name: &str) -> Result<String, String> {
    validate_ident(name)?;
    Ok(format!("`{name}`"))
}

fn validate_statement_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!("invalid statement_id: {id:?}"));
    }
    Ok(())
}

fn split_table_parts(table: &str) -> Result<Vec<&str>, String> {
    let parts: Vec<&str> = table.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return Err(format!("invalid table name: {table}"));
    }
    for part in &parts {
        validate_ident(part)?;
    }
    Ok(parts)
}

fn sync_duckdb(
    table_ids: &[String],
    database: &str,
    runner: &dyn Runner,
) -> Result<BTreeMap<String, TableUpdate>, String> {
    let stdout = runner.run(
        "duckdb",
        &["-json", "-readonly", database, "-c", DUCKDB_QUERY],
    )?;
    let trimmed = stdout.trim();
    let rows: Vec<DuckRow> = if trimmed.is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(trimmed).map_err(|e| format!("duckdb JSON parse error: {e}"))?
    };

    let mut by_full: BTreeMap<String, &DuckRow> = BTreeMap::new();
    let mut by_schema_table: BTreeMap<String, Option<&DuckRow>> = BTreeMap::new();
    let mut by_name: BTreeMap<String, Option<&DuckRow>> = BTreeMap::new();

    for row in &rows {
        let name = row.name.to_lowercase();
        if let Some(schema) = &row.schema_name {
            let schema_lower = schema.to_lowercase();
            let st = format!("{schema_lower}.{name}");
            if let Some(db) = &row.database_name {
                by_full.insert(format!("{}.{st}", db.to_lowercase()), row);
            }
            insert_unique(&mut by_schema_table, st, row);
        }
        insert_unique(&mut by_name, name, row);
    }

    let mut updates = BTreeMap::new();
    for id in table_ids {
        let key = id.to_lowercase();
        let matched = by_full
            .get(&key)
            .copied()
            .or_else(|| by_schema_table.get(&key).copied().flatten())
            .or_else(|| by_name.get(&key).copied().flatten());
        let Some(row) = matched else {
            continue;
        };
        let mut values = BTreeMap::new();
        if row.is_view {
            values.insert("view".to_owned(), toml::Value::Boolean(true));
        } else if let Some(n) = row.rows {
            let n = i64::try_from(n).unwrap_or(i64::MAX);
            values.insert("rows".to_owned(), toml::Value::Integer(n));
        } else {
            continue;
        }
        updates.insert(
            id.clone(),
            TableUpdate {
                values,
                last_altered: None,
            },
        );
    }
    Ok(updates)
}

fn insert_unique<'a>(
    map: &mut BTreeMap<String, Option<&'a DuckRow>>,
    key: String,
    row: &'a DuckRow,
) {
    match map.get_mut(&key) {
        Some(slot) => *slot = None,
        None => {
            map.insert(key, Some(row));
        }
    }
}

fn sync_databricks(
    table_ids: &[String],
    root: &toml::Table,
    warehouse_id: &str,
    runner: &dyn Runner,
    poll_delay: Duration,
) -> Result<(BTreeMap<String, TableUpdate>, usize), String> {
    let mut failed = 0;
    let mut by_catalog: BTreeMap<String, BTreeMap<String, (String, String, String)>> =
        BTreeMap::new();
    for id in table_ids {
        let parts = match split_table_parts(id) {
            Ok(p) if p.len() == 3 => p,
            Ok(_) => {
                eprintln!(
                    "lineage meta: skipping {}: Databricks requires catalog.schema.table",
                    meta::printable(id)
                );
                continue;
            }
            Err(err) => {
                skipped(id, &err);
                continue;
            }
        };
        by_catalog
            .entry(parts[0].to_lowercase())
            .or_default()
            .insert(
                id.to_lowercase(),
                (
                    parts[0].to_owned(),
                    parts[1].to_owned(),
                    parts[2].to_owned(),
                ),
            );
    }

    let mut updates = BTreeMap::new();
    let mut detail_targets = Vec::new();

    for (catalog, wanted) in &by_catalog {
        let quoted = match quote_ident(catalog) {
            Ok(q) => q,
            Err(err) => {
                skipped(catalog, &err);
                failed += 1;
                continue;
            }
        };
        let query = format!(
            "SELECT table_schema, table_name, table_type, last_altered FROM {quoted}.information_schema.tables"
        );
        let res = match run_statement(runner, warehouse_id, &query, poll_delay) {
            Ok(r) => r,
            Err(err) => {
                skipped(catalog, &err);
                failed += 1;
                continue;
            }
        };
        let (Some(schema_idx), Some(name_idx), Some(type_idx)) = (
            find_col(&res.columns, "table_schema"),
            find_col(&res.columns, "table_name"),
            find_col(&res.columns, "table_type"),
        ) else {
            skipped(catalog, "missing information_schema columns");
            failed += 1;
            continue;
        };
        let altered_idx = find_col(&res.columns, "last_altered");

        for row in &res.rows {
            let (Some(schema), Some(name), Some(table_type)) = (
                row.get(schema_idx).and_then(parse_str_cell),
                row.get(name_idx).and_then(parse_str_cell),
                row.get(type_idx).and_then(parse_str_cell),
            ) else {
                continue;
            };
            let key = format!("{catalog}.{schema}.{name}").to_lowercase();
            let Some((orig_cat, orig_schema, orig_table)) = wanted.get(&key) else {
                continue;
            };
            if table_type.to_ascii_uppercase().contains("VIEW") {
                let mut values = BTreeMap::new();
                values.insert("view".to_owned(), toml::Value::Boolean(true));
                updates.insert(
                    key,
                    TableUpdate {
                        values,
                        last_altered: None,
                    },
                );
                continue;
            }
            let last_altered = altered_idx
                .and_then(|i| row.get(i))
                .and_then(parse_str_cell);
            let prev_altered = last_altered_of(root, &key);
            if last_altered.is_some() && prev_altered == last_altered {
                continue;
            }
            detail_targets.push(DetailTarget {
                id: key,
                catalog: orig_cat.clone(),
                schema: orig_schema.clone(),
                table: orig_table.clone(),
                last_altered,
            });
        }
    }

    let mut details = fetch_details(runner, warehouse_id, &detail_targets, poll_delay);
    details.sort_by(|a, b| a.0.cmp(&b.0));
    for (id, res) in details {
        match res {
            Ok(update) => {
                if !update.values.is_empty() {
                    updates.insert(id, update);
                }
            }
            Err(err) => {
                skipped(&id, &err);
                failed += 1;
            }
        }
    }
    Ok((updates, failed))
}

fn fetch_details(
    runner: &dyn Runner,
    warehouse_id: &str,
    targets: &[DetailTarget],
    poll_delay: Duration,
) -> Vec<(String, Result<TableUpdate, String>)> {
    if targets.is_empty() {
        return Vec::new();
    }
    let workers = DETAIL_CONCURRENCY.min(targets.len());
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(targets.len()));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(target) = targets.get(idx) else {
                        break;
                    };
                    let res = fetch_one_detail(runner, warehouse_id, target, poll_delay);
                    if let Ok(mut guard) = results.lock() {
                        guard.push((target.id.clone(), res));
                    }
                }
            });
        }
    });
    results.into_inner().unwrap_or_default()
}

fn fetch_one_detail(
    runner: &dyn Runner,
    warehouse_id: &str,
    target: &DetailTarget,
    poll_delay: Duration,
) -> Result<TableUpdate, String> {
    let stmt = format!(
        "DESCRIBE DETAIL {}.{}.{}",
        quote_ident(&target.catalog)?,
        quote_ident(&target.schema)?,
        quote_ident(&target.table)?
    );
    let res = run_statement(runner, warehouse_id, &stmt, poll_delay)?;
    let row = res
        .rows
        .first()
        .ok_or_else(|| "empty DESCRIBE DETAIL result".to_owned())?;
    let mut values = BTreeMap::new();
    if let Some(bytes) = find_col(&res.columns, "sizeInBytes")
        .and_then(|i| row.get(i))
        .and_then(parse_u64_cell)
    {
        values.insert("size".to_owned(), toml::Value::String(format_bytes(bytes)));
    }
    if let Some(files) = find_col(&res.columns, "numFiles")
        .and_then(|i| row.get(i))
        .and_then(parse_u64_cell)
    {
        let n = i64::try_from(files).unwrap_or(i64::MAX);
        values.insert("files".to_owned(), toml::Value::Integer(n));
    }
    Ok(TableUpdate {
        values,
        last_altered: target.last_altered.clone(),
    })
}

fn run_statement(
    runner: &dyn Runner,
    warehouse_id: &str,
    sql: &str,
    poll_delay: Duration,
) -> Result<QueryResult, String> {
    let body = serde_json::json!({
        "warehouse_id": warehouse_id,
        "statement": sql,
        "wait_timeout": "30s",
    })
    .to_string();
    let mut raw = runner.run(
        "databricks",
        &["api", "post", "/api/2.0/sql/statements", "--json", &body],
    )?;
    for _ in 0..MAX_POLLS {
        let resp: StatementResponse =
            serde_json::from_str(&raw).map_err(|e| format!("databricks JSON parse error: {e}"))?;
        match resp.status.state.as_str() {
            "SUCCEEDED" => {
                // only the first chunk is read, so anything more is a failure, not a small table list
                let partial = resp
                    .manifest
                    .as_ref()
                    .is_some_and(|m| m.truncated || m.total_chunk_count.is_some_and(|n| n > 1))
                    || resp
                        .result
                        .as_ref()
                        .is_some_and(|r| r.next_chunk_index.is_some());
                if partial {
                    return Err("the result is partial (truncated or in several chunks)".to_owned());
                }
                let columns = resp
                    .manifest
                    .and_then(|m| m.schema)
                    .and_then(|s| s.columns)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| c.name)
                    .collect();
                let rows = resp.result.and_then(|r| r.data_array).unwrap_or_default();
                return Ok(QueryResult { columns, rows });
            }
            "PENDING" | "RUNNING" => {
                let stmt_id = resp
                    .statement_id
                    .as_deref()
                    .ok_or_else(|| "missing statement_id for polling".to_owned())?;
                validate_statement_id(stmt_id)?;
                if !poll_delay.is_zero() {
                    std::thread::sleep(poll_delay);
                }
                let path = format!("/api/2.0/sql/statements/{stmt_id}");
                raw = runner.run("databricks", &["api", "get", &path])?;
            }
            other => {
                let msg = resp
                    .status
                    .error
                    .and_then(|e| e.message)
                    .unwrap_or_else(|| format!("statement state: {other}"));
                return Err(msg);
            }
        }
    }
    Err("statement timed out while polling".to_owned())
}

fn find_col(columns: &[String], name: &str) -> Option<usize> {
    columns.iter().position(|c| c.eq_ignore_ascii_case(name))
}

fn parse_str_cell(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn parse_u64_cell(v: &serde_json::Value) -> Option<u64> {
    match v {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1_024.0;
    const MB: f64 = KB * 1_024.0;
    const GB: f64 = MB * 1_024.0;
    const TB: f64 = GB * 1_024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{}TB", trim_float(b / TB, 2))
    } else if b >= GB {
        format!("{}GB", trim_float(b / GB, 2))
    } else if b >= MB {
        format!("{}MB", trim_float(b / MB, 2))
    } else {
        let decimals = if bytes < 1_024 { 4 } else { 2 };
        format!("{}KB", trim_float(b / KB, decimals))
    }
}

fn trim_float(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        s
    }
}

fn skipped(name: &str, reason: &str) {
    eprintln!(
        "lineage meta: skipping {}: {}",
        meta::printable(name),
        meta::printable(reason)
    );
}

/// Replaces the entry of each updated table; the file belongs to this command.
fn apply_updates(root: &mut toml::Table, updates: &BTreeMap<String, TableUpdate>) {
    let mut managed = match root.remove(meta::MANAGED_KEY) {
        Some(toml::Value::Table(table)) => table,
        _ => toml::Table::new(),
    };
    for (id, update) in updates {
        let values = update.values.clone().into_iter().collect();
        root.insert(id.clone(), toml::Value::Table(values));
        match &update.last_altered {
            Some(altered) => {
                let entry = [("last_altered".to_owned(), altered.clone().into())];
                managed.insert(id.clone(), toml::Value::Table(entry.into_iter().collect()));
            }
            None => {
                managed.remove(id);
            }
        }
    }
    if !managed.is_empty() {
        root.insert(meta::MANAGED_KEY.to_owned(), toml::Value::Table(managed));
    }
}

fn last_altered_of(root: &toml::Table, id: &str) -> Option<String> {
    root.get(meta::MANAGED_KEY)?
        .get(id)?
        .get("last_altered")?
        .as_str()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ferrosql-lineage-sync-{tag}-{}-{stamp}",
            std::process::id()
        ))
    }

    struct FakeRunner<F>(F);

    impl<F> Runner for FakeRunner<F>
    where
        F: Fn(&str, &[&str]) -> Result<String, String> + Sync,
    {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
            (self.0)(program, args)
        }
    }

    #[test]
    fn identifier_validation_and_byte_formatting() {
        assert_eq!(quote_ident("orders").unwrap(), "`orders`");
        assert_eq!(quote_ident("my-table").unwrap(), "`my-table`");
        assert!(quote_ident("").is_err());
        assert!(quote_ident("bad`name").is_err());
        assert!(quote_ident("bad\nname").is_err());
        assert!(quote_ident("bad\0name").is_err());
        assert!(validate_statement_id("abc-123_DEF").is_ok());
        assert!(validate_statement_id("../evil").is_err());
        assert!(validate_statement_id("").is_err());

        for (bytes, expected) in [
            (0_u64, "0KB"),
            (512, "0.5KB"),
            (1_024, "1KB"),
            (1_536, "1.5KB"),
            (1_048_576, "1MB"),
            (1_610_612_736, "1.5GB"),
            (1_099_511_627_776, "1TB"),
        ] {
            let formatted = format_bytes(bytes);
            assert_eq!(formatted, expected);
            assert!(matches!(
                meta::parse_value(&formatted),
                meta::MetaValue::Number {
                    unit: meta::MetaKind::Bytes,
                    ..
                }
            ));
        }
    }

    #[test]
    fn duckdb_sync_writes_views_rows_and_keeps_user_keys() {
        let dir = temp_dir("duckdb");
        std::fs::create_dir_all(dir.join("marts")).unwrap();
        std::fs::write(
            dir.join("marts/orders_v.sql"),
            "CREATE VIEW marts.orders_v AS SELECT id FROM raw.orders;\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("marts/users_v.sql"),
            "CREATE VIEW marts.users_v AS SELECT id FROM raw.users;\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("lineage.meta.toml"),
            "\
# mine
[\"raw.orders\"]
owner = \"team\"
rows = 99
",
        )
        .unwrap();

        let calls = Mutex::new(Vec::<Vec<String>>::new());
        let rows_val = Mutex::new(10_u64);
        let runner = FakeRunner(|prog: &str, args: &[&str]| {
            assert_eq!(prog, "duckdb");
            assert_eq!(args[0], "-json");
            assert_eq!(args[1], "-readonly");
            assert_eq!(args[2], "test.duckdb");
            assert_eq!(args[3], "-c");
            assert_eq!(args[4], DUCKDB_QUERY);
            calls
                .lock()
                .unwrap()
                .push(args.iter().map(|s| (*s).to_owned()).collect());
            let users_rows = *rows_val.lock().unwrap();
            Ok(serde_json::json!([
                {"database_name":"test","schema_name":"raw","name":"orders","rows":500,"is_view":false},
                {"database_name":"test","schema_name":"raw","name":"users","rows":users_rows,"is_view":false},
                {"database_name":"test","schema_name":"marts","name":"orders_v","rows":999,"is_view":true},
                {"database_name":"test","schema_name":"extra","name":"ignored","rows":10,"is_view":false}
            ])
            .to_string())
        });

        run_with_runner(&dir, "test.duckdb", None, &runner, Duration::ZERO).unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1);

        let parsed = meta::load(&dir);
        assert!(!parsed.contains_key("extra.ignored"));
        assert_eq!(
            parsed["raw.orders"].get("owner"),
            Some(&meta::MetaValue::Text("team".into()))
        );
        assert_eq!(
            parsed["raw.orders"].get("rows"),
            Some(&meta::MetaValue::Number {
                value: 99.0,
                unit: meta::MetaKind::Count
            })
        );
        assert_eq!(
            parsed["raw.users"].get("rows"),
            Some(&meta::MetaValue::Number {
                value: 10.0,
                unit: meta::MetaKind::Count
            })
        );
        assert_eq!(
            parsed["marts.orders_v"].get("view"),
            Some(&meta::MetaValue::Flag(true))
        );
        assert!(!parsed["marts.orders_v"].contains_key("rows"));

        *rows_val.lock().unwrap() = 25;
        run_with_runner(&dir, "test.duckdb", None, &runner, Duration::ZERO).unwrap();
        let parsed = meta::load(&dir);
        assert_eq!(
            parsed["raw.orders"].get("rows"),
            Some(&meta::MetaValue::Number {
                value: 99.0,
                unit: meta::MetaKind::Count
            })
        );
        assert_eq!(
            parsed["raw.users"].get("rows"),
            Some(&meta::MetaValue::Number {
                value: 25.0,
                unit: meta::MetaKind::Count
            })
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn databricks_sync_incremental_polling_and_failures() {
        let dir = temp_dir("databricks");
        std::fs::create_dir_all(dir.join("marts")).unwrap();
        std::fs::write(
            dir.join("marts/orders_v.sql"),
            "\
CREATE VIEW cat.marts.orders_v AS
SELECT a.id FROM cat.raw.orders a
JOIN cat.raw.events b ON a.id = b.id
JOIN cat.raw.broken c ON a.id = c.id
JOIN raw.unqualified d ON a.id = d.id;
",
        )
        .unwrap();
        std::fs::write(
            dir.join("lineage.meta.toml"),
            "\
[\"cat.raw.orders\"]
owner = \"core\"

[cat.raw.events]
owner = \"eng\"
",
        )
        .unwrap();

        let phase = Mutex::new(1_u8);
        let polled = Mutex::new(false);
        let detail_calls = Mutex::new(Vec::<String>::new());
        let info_calls = Mutex::new(0_usize);

        let runner = FakeRunner(|prog: &str, args: &[&str]| {
            assert_eq!(prog, "databricks");
            if args.first() == Some(&"api") && args.get(1) == Some(&"get") {
                assert_eq!(args.get(2), Some(&"/api/2.0/sql/statements/stmt-1"));
                *polled.lock().unwrap() = true;
                return Ok(serde_json::json!({
                    "statement_id": "stmt-1",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": {
                        "schema": {
                            "columns": [
                                {"name": "table_schema"},
                                {"name": "table_name"},
                                {"name": "table_type"},
                                {"name": "last_altered"}
                            ]
                        }
                    },
                    "result": {
                        "data_array": [
                            ["raw", "orders", "MANAGED", "2026-01-01T00:00:00Z"],
                            ["raw", "events", "EXTERNAL", "2026-01-01T00:00:00Z"],
                            ["raw", "broken", "MANAGED", "2026-01-01T00:00:00Z"],
                            ["marts", "orders_v", "VIEW", "2026-01-01T00:00:00Z"]
                        ]
                    }
                })
                .to_string());
            }

            assert_eq!(args[0], "api");
            assert_eq!(args[1], "post");
            assert_eq!(args[2], "/api/2.0/sql/statements");
            assert_eq!(args[3], "--json");
            let body: serde_json::Value = serde_json::from_str(args[4]).unwrap();
            assert_eq!(body["warehouse_id"], "wh-1");
            let stmt = body["statement"].as_str().unwrap();
            let cur_phase = *phase.lock().unwrap();

            if stmt.contains("information_schema.tables") {
                *info_calls.lock().unwrap() += 1;
                assert!(stmt.contains("`cat`.information_schema.tables"));
                if cur_phase == 1 {
                    return Ok(serde_json::json!({
                        "statement_id": "stmt-1",
                        "status": { "state": "PENDING" }
                    })
                    .to_string());
                }
                return Ok(serde_json::json!({
                    "statement_id": "stmt-2",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": {
                        "schema": {
                            "columns": [
                                {"name": "table_schema"},
                                {"name": "table_name"},
                                {"name": "table_type"},
                                {"name": "last_altered"}
                            ]
                        }
                    },
                    "result": {
                        "data_array": [
                            ["raw", "orders", "MANAGED", "2026-01-01T00:00:00Z"],
                            ["raw", "events", "VIEW", "2026-02-01T00:00:00Z"],
                            ["raw", "broken", "MANAGED", "2026-01-01T00:00:00Z"],
                            ["marts", "orders_v", "VIEW", "2026-01-01T00:00:00Z"]
                        ]
                    }
                })
                .to_string());
            }

            detail_calls.lock().unwrap().push(stmt.to_owned());
            if stmt.contains("`broken`") {
                return Err("permission denied".to_owned());
            }
            if stmt.contains("`orders`") {
                return Ok(serde_json::json!({
                    "status": { "state": "SUCCEEDED" },
                    "manifest": {
                        "schema": { "columns": [{"name": "sizeInBytes"}, {"name": "numFiles"}] }
                    },
                    "result": { "data_array": [["1048576", "4"]] }
                })
                .to_string());
            }
            if stmt.contains("`events`") {
                return Ok(serde_json::json!({
                    "status": { "state": "SUCCEEDED" },
                    "manifest": {
                        "schema": { "columns": [{"name": "sizeInBytes"}, {"name": "numFiles"}] }
                    },
                    "result": { "data_array": [["2097152", "8"]] }
                })
                .to_string());
            }
            Err(format!("unexpected statement: {stmt}"))
        });

        let partial = run_with_runner(&dir, "databricks", Some("wh-1"), &runner, Duration::ZERO);
        assert!(partial.unwrap_err().starts_with("partial sync: 1 "));
        assert!(*polled.lock().unwrap());
        assert_eq!(*info_calls.lock().unwrap(), 1);
        let first_details = detail_calls.lock().unwrap().clone();
        assert_eq!(first_details.len(), 3);
        assert!(
            first_details
                .iter()
                .all(|s| s.starts_with("DESCRIBE DETAIL `cat`.`raw`."))
        );

        let parsed = meta::load(&dir);
        assert_eq!(
            parsed["cat.raw.orders"].get("owner"),
            Some(&meta::MetaValue::Text("core".into()))
        );
        assert_eq!(
            parsed["cat.raw.orders"].get("size"),
            Some(&meta::MetaValue::Number {
                value: 1_048_576.0,
                unit: meta::MetaKind::Bytes
            })
        );
        assert_eq!(
            parsed["cat.raw.orders"].get("files"),
            Some(&meta::MetaValue::Number {
                value: 4.0,
                unit: meta::MetaKind::Count
            })
        );
        assert_eq!(
            parsed["cat.raw.events"].get("owner"),
            Some(&meta::MetaValue::Text("eng".into()))
        );
        assert_eq!(
            parsed["cat.raw.events"].get("size"),
            Some(&meta::MetaValue::Number {
                value: 2_097_152.0,
                unit: meta::MetaKind::Bytes
            })
        );
        assert_eq!(
            parsed["cat.marts.orders_v"].get("view"),
            Some(&meta::MetaValue::Flag(true))
        );
        assert!(!parsed.contains_key("cat.raw.broken"));

        // Second run: orders unchanged, events became a VIEW (size/files removed).
        *phase.lock().unwrap() = 2;
        detail_calls.lock().unwrap().clear();
        let partial = run_with_runner(&dir, "databricks", Some("wh-1"), &runner, Duration::ZERO);
        assert!(partial.unwrap_err().starts_with("partial sync: 1 "));
        let second_details = detail_calls.lock().unwrap().clone();
        assert_eq!(second_details.len(), 1);
        assert!(second_details[0].contains("`broken`"));

        let parsed = meta::load(&dir);
        assert_eq!(
            parsed["cat.raw.events"].get("view"),
            Some(&meta::MetaValue::Flag(true))
        );
        assert_eq!(
            parsed["cat.raw.events"].get("owner"),
            Some(&meta::MetaValue::Text("eng".into()))
        );
        assert!(!parsed["cat.raw.events"].contains_key("size"));
        assert!(!parsed["cat.raw.events"].contains_key("files"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_partial_statement_result_fails() {
        struct Answer(&'static str);
        impl Runner for Answer {
            fn run(&self, _: &str, _: &[&str]) -> Result<String, String> {
                Ok(self.0.to_owned())
            }
        }
        for partial in [
            r#"{"status":{"state":"SUCCEEDED"},"manifest":{"truncated":true}}"#,
            r#"{"status":{"state":"SUCCEEDED"},"manifest":{"total_chunk_count":2}}"#,
            r#"{"status":{"state":"SUCCEEDED"},"result":{"next_chunk_index":1}}"#,
        ] {
            let found = run_statement(&Answer(partial), "wh", "select 1", Duration::ZERO);
            assert!(found.is_err_and(|e| e.contains("partial")), "{partial}");
        }
    }

    #[test]
    fn a_symlinked_temp_file_is_not_written_through() {
        let dir = temp_dir("symlink");
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join(".lineage.meta.generated.toml.tmp")).unwrap();
        struct NoRows;
        impl Runner for NoRows {
            fn run(&self, _: &str, _: &[&str]) -> Result<String, String> {
                Ok(String::new())
            }
        }
        run_with_runner(&dir, "x.duckdb", None, &NoRows, Duration::ZERO).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert!(dir.join(META_FILE).is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn user_files_are_left_alone_and_links_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("user-file");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("v.sql"), "CREATE VIEW m.v AS SELECT a FROM raw.s").unwrap();
        let user = dir.join("lineage.meta.toml");
        let text = "# keep me\n[\"m.v\"]\nowner = \"me\"\n";
        std::fs::write(&user, text).unwrap();
        std::fs::set_permissions(&user, std::fs::Permissions::from_mode(0o600)).unwrap();
        let runner = FakeRunner(|_: &str, _: &[&str]| {
            Ok(r#"[{"schema_name":"m","name":"v","is_view":true}]"#.to_owned())
        });
        run_with_runner(&dir, "x.duckdb", None, &runner, Duration::ZERO).unwrap();
        assert_eq!(std::fs::read_to_string(&user).unwrap(), text);
        let mode = std::fs::metadata(&user).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(meta::load(&dir)["m.v"].len(), 2);

        let secret = dir.join("secret");
        std::fs::write(&secret, "[\"m.v\"]\ntoken = \"s3cr3t\"\n").unwrap();
        for name in ["lineage.meta.toml", META_FILE] {
            std::fs::remove_file(dir.join(name)).unwrap();
            std::os::unix::fs::symlink(&secret, dir.join(name)).unwrap();
        }
        assert!(meta::load(&dir).is_empty());
        assert!(run_with_runner(&dir, "x.duckdb", None, &runner, Duration::ZERO).is_err());
        assert!(dir.join(META_FILE).is_symlink());

        // a FIFO would block whoever opens it
        std::fs::remove_file(&user).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&user)
                .status()
                .unwrap()
                .success()
        );
        assert!(meta::load(&dir).is_empty());
        assert_eq!(meta::printable("a\u{1b}[2J\rb"), "a?[2J?b");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_existing_toml_is_not_overwritten() {
        let dir = temp_dir("bad-toml");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(META_FILE);
        std::fs::write(&path, "[broken").unwrap();
        let runner = FakeRunner(|_: &str, _: &[&str]| Err("should not be called".to_owned()));
        assert!(run_with_runner(&dir, "x.duckdb", None, &runner, Duration::ZERO).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[broken");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
