use std::collections::BTreeMap;
use std::io::{ErrorKind, Read};
use std::path::Path;

use serde::Serialize;

pub(crate) const MAX_META_BYTES: u64 = 10 * 1024 * 1024;
pub const MANAGED_KEY: &str = "_managed";
/// Framework-injected metadata columns declared per table or glob pattern in `lineage.meta.*`.
pub const COLUMNS_KEY: &str = "_columns";
/// Written by `ferrosql-lineage meta`; the user's meta files override it.
pub const GENERATED_FILE: &str = "lineage.meta.generated.toml";

const UNITS: &[(&str, f64, MetaKind)] = &[
    ("KB", 1_024.0, MetaKind::Bytes),
    ("MB", 1_024.0 * 1_024.0, MetaKind::Bytes),
    ("GB", 1_024.0 * 1_024.0 * 1_024.0, MetaKind::Bytes),
    ("TB", 1_024.0 * 1_024.0 * 1_024.0 * 1_024.0, MetaKind::Bytes),
    ("ms", 1.0, MetaKind::Duration),
    ("s", 1_000.0, MetaKind::Duration),
    ("m", 60_000.0, MetaKind::Duration),
    ("h", 3_600_000.0, MetaKind::Duration),
    ("K", 1_000.0, MetaKind::Count),
    ("M", 1_000_000.0, MetaKind::Count),
    ("B", 1_000_000_000.0, MetaKind::Count),
    ("G", 1_000_000_000.0, MetaKind::Count),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MetaKind {
    Count,
    Bytes,
    Duration,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum MetaValue {
    Number { value: f64, unit: MetaKind },
    Flag(bool),
    Text(String),
}

pub fn is_valid_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub fn parse_value(raw: &str) -> MetaValue {
    let trimmed = raw.trim();
    parse_number(trimmed).unwrap_or_else(|| MetaValue::Text(trimmed.to_owned()))
}

fn parse_number(s: &str) -> Option<MetaValue> {
    let split = s
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b'.')
        .count();
    let num_str = &s[..split];
    if num_str.is_empty() {
        return None;
    }
    let num: f64 = num_str.parse().ok()?;
    if !num.is_finite() {
        return None;
    }
    let unit_str = s[split..].trim();
    if unit_str.is_empty() {
        return Some(MetaValue::Number {
            value: num,
            unit: MetaKind::Count,
        });
    }
    let &(_, factor, unit) = UNITS.iter().find(|&&(u, _, _)| u == unit_str)?;
    let value = num * factor;
    value
        .is_finite()
        .then_some(MetaValue::Number { value, unit })
}

pub fn parse_sql_comments(sql: &str) -> BTreeMap<String, MetaValue> {
    let mut out = BTreeMap::new();
    for line in sql.lines() {
        let Some(rest) = line.trim_start().strip_prefix("--") else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('@') else {
            continue;
        };
        let key_end = rest
            .bytes()
            .take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
            .count();
        let key = &rest[..key_end];
        if !is_valid_key(key) {
            continue;
        }
        let after = rest[key_end..].trim_start();
        if after.is_empty() {
            out.insert(key.to_owned(), MetaValue::Flag(true));
        } else if let Some(val) = after.strip_prefix(':') {
            let val = val.trim();
            if !val.is_empty() {
                out.insert(key.to_owned(), parse_value(val));
            }
        }
    }
    out
}

pub fn load(root: &Path) -> BTreeMap<String, BTreeMap<String, MetaValue>> {
    let mut out = BTreeMap::new();
    // later files win, so the user's files override what `meta` generated
    load_file(root, GENERATED_FILE, parse_toml, &mut out);
    load_file(root, "lineage.meta.json", parse_json, &mut out);
    load_file(root, "lineage.meta.toml", parse_toml, &mut out);
    out
}

fn load_file(
    root: &Path,
    name: &str,
    parse: fn(&str) -> BTreeMap<String, BTreeMap<String, MetaValue>>,
    out: &mut BTreeMap<String, BTreeMap<String, MetaValue>>,
) {
    let path = root.join(name);
    // a link could bring a file from outside the folder into the answers
    if path.is_symlink() {
        eprintln!("{name}: refusing to read a symlink");
        return;
    }
    match read_capped(&path, MAX_META_BYTES) {
        Ok(Some(content)) => {
            for (table, vals) in parse(&content) {
                out.entry(table).or_default().extend(vals);
            }
        }
        Ok(None) => {}
        Err(err) => eprintln!("{name}: {}", printable(&err)),
    }
}

type ColumnRules = Vec<(String, Vec<String>)>;

/// Framework-injected columns (e.g. SCD2 `__is_current`) matched against table IDs by glob pattern.
#[derive(Clone, Debug, Default)]
pub struct ExtraColumns {
    rules: ColumnRules,
}

impl ExtraColumns {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Returns deduplicated (case-insensitive) extra columns declared for `table_id`.
    pub fn matching(&self, table_id: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (pattern, cols) in &self.rules {
            if pattern_matches(pattern, table_id) {
                for col in cols {
                    if !out.iter().any(|c: &String| c.eq_ignore_ascii_case(col)) {
                        out.push(col.clone());
                    }
                }
            }
        }
        out
    }
}

/// Case-insensitive glob match supporting `*` (0+ chars) and `?` (any 1 char).
pub fn pattern_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let (mut pi, mut ti) = (0_usize, 0_usize);
    let mut star: Option<usize> = None;
    let mut match_ti = 0_usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            match_ti = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn load_extra_columns(root: &Path) -> ExtraColumns {
    let mut rules: Vec<(String, Vec<String>)> = Vec::new();
    load_columns_file(root, "lineage.meta.json", parse_columns_json, &mut rules);
    load_columns_file(root, "lineage.meta.toml", parse_columns_toml, &mut rules);
    ExtraColumns { rules }
}

fn load_columns_file(
    root: &Path,
    name: &str,
    parse: fn(&str) -> ColumnRules,
    out: &mut ColumnRules,
) {
    let path = root.join(name);
    if path.is_symlink() {
        return;
    }
    if let Ok(Some(content)) = read_capped(&path, MAX_META_BYTES) {
        for (pattern, cols) in parse(&content) {
            if let Some((_, existing)) = out.iter_mut().find(|(p, _)| *p == pattern) {
                for col in cols {
                    if !existing.iter().any(|c| c.eq_ignore_ascii_case(&col)) {
                        existing.push(col);
                    }
                }
            } else {
                out.push((pattern, cols));
            }
        }
    }
}

fn parse_columns_toml(input: &str) -> Vec<(String, Vec<String>)> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let Ok(table) = toml::from_str::<toml::Table>(input) else {
        return Vec::new();
    };
    let Some(toml::Value::Table(cols_table)) = table.get(COLUMNS_KEY) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_columns_map(
        "",
        cols_table,
        toml::Value::as_table,
        |v| {
            v.as_array().map(|arr| {
                arr.iter()
                    .filter_map(|item| item.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
        },
        &mut out,
    );
    out
}

fn parse_columns_json(input: &str) -> Vec<(String, Vec<String>)> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let Ok(value) = serde_json::from_str::<serde_json::Value>(input) else {
        return Vec::new();
    };
    let Some(cols_obj) = value
        .as_object()
        .and_then(|o| o.get(COLUMNS_KEY)?.as_object())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_columns_map(
        "",
        cols_obj,
        serde_json::Value::as_object,
        |v| {
            v.as_array().map(|arr| {
                arr.iter()
                    .filter_map(|item| item.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
        },
        &mut out,
    );
    out
}

fn collect_columns_map<'a, V: 'a, M>(
    prefix: &str,
    map: &'a M,
    as_map: fn(&'a V) -> Option<&'a M>,
    as_list: fn(&'a V) -> Option<Vec<String>>,
    out: &mut Vec<(String, Vec<String>)>,
) where
    &'a M: IntoIterator<Item = (&'a String, &'a V)>,
{
    for (k, v) in map {
        let key = join_prefix(prefix, k);
        if let Some(sub) = as_map(v) {
            collect_columns_map(&key, sub, as_map, as_list, out);
        } else if let Some(cols) = as_list(v) {
            let mut deduped: Vec<String> = Vec::new();
            for col in cols {
                if !deduped.iter().any(|c| c.eq_ignore_ascii_case(&col)) {
                    deduped.push(col);
                }
            }
            if !deduped.is_empty() {
                out.push((key.to_lowercase(), deduped));
            }
        }
    }
}

/// Remove ANSI CSI, OSC, and 2-byte escape sequences while keeping UTF-8 text and newlines intact.
pub(crate) fn strip_ansi(text: &str) -> String {
    if !text.as_bytes().contains(&0x1b) {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        let Some(&next) = bytes.get(i) else {
            break;
        };
        match next {
            // CSI: ESC [ params intermediates final
            b'[' => {
                i += 1;
                while i < bytes.len() && (0x30..=0x3F).contains(&bytes[i]) {
                    i += 1;
                }
                while i < bytes.len() && (0x20..=0x2F).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() && (0x40..=0x7E).contains(&bytes[i]) {
                    i += 1;
                }
            }
            // OSC: ESC ] ... (BEL or ESC \)
            b']' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            0x40..=0x7E => {
                i += 1;
            }
            _ => {}
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// `text` without the control characters which could drive the terminal it is printed to.
pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() && c != '\n' { '?' } else { c })
        .collect()
}

pub(crate) fn read_capped(path: &Path, max_bytes: u64) -> Result<Option<String>, String> {
    // opening a FIFO blocks until somebody writes to it
    if std::fs::metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err("not a regular file".to_owned());
    }
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to open: {e}")),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat: {e}"))?;
    if meta.len() > max_bytes {
        return Err(format!("file exceeds {max_bytes} byte limit"));
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read: {e}"))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("file exceeds {max_bytes} byte limit"));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| format!("invalid UTF-8: {e}"))
}

pub fn parse_toml(input: &str) -> BTreeMap<String, BTreeMap<String, MetaValue>> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let table: toml::Table = match toml::from_str(input) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("lineage.meta.toml: {}", printable(&err.to_string()));
            return BTreeMap::new();
        }
    };
    let mut out = BTreeMap::new();
    let mut warn = None;
    collect_meta_map(
        "",
        &table,
        "table",
        toml::Value::as_table,
        toml_to_meta,
        &mut out,
        &mut warn,
    );
    if let Some(msg) = warn {
        eprintln!("lineage.meta.toml: {}", printable(&msg));
    }
    out
}

fn collect_meta_map<'a, V: 'a, M>(
    prefix: &str,
    map: &'a M,
    kind: &str,
    as_map: fn(&'a V) -> Option<&'a M>,
    to_meta: fn(&'a V) -> Option<Option<MetaValue>>,
    out: &mut BTreeMap<String, BTreeMap<String, MetaValue>>,
    warn: &mut Option<String>,
) where
    &'a M: IntoIterator<Item = (&'a String, &'a V)>,
{
    let mut values = map.into_iter().peekable();
    if prefix.is_empty() || (values.peek().is_some() && values.all(|(_, v)| as_map(v).is_some())) {
        for (k, v) in map {
            if prefix.is_empty() && (k == MANAGED_KEY || k == COLUMNS_KEY) {
                continue;
            }
            if let Some(sub) = as_map(v) {
                let next = join_prefix(prefix, k);
                collect_meta_map(&next, sub, kind, as_map, to_meta, out, warn);
            } else if warn.is_none() {
                *warn = Some(format!("expected {kind} for '{k}'"));
            }
        }
        return;
    }

    let table_id = prefix.to_lowercase();
    let entry = out.entry(table_id.clone()).or_default();
    for (k, v) in map {
        if !is_valid_key(k) {
            if warn.is_none() {
                *warn = Some(format!("ignoring invalid key '{k}' on '{prefix}'"));
            }
            continue;
        }
        match to_meta(v) {
            Some(Some(val)) => {
                entry.insert(k.clone(), val);
            }
            Some(None) => {}
            None => {
                if warn.is_none() {
                    *warn = Some(format!("invalid value for '{prefix}.{k}'"));
                }
            }
        }
    }
    if entry.is_empty() {
        out.remove(&table_id);
    }
}

fn toml_to_meta(v: &toml::Value) -> Option<Option<MetaValue>> {
    match v {
        toml::Value::String(s) => Some(parse_non_empty(s)),
        toml::Value::Boolean(b) => Some(Some(MetaValue::Flag(*b))),
        toml::Value::Integer(n) => Some(Some(MetaValue::Number {
            value: *n as f64,
            unit: MetaKind::Count,
        })),
        toml::Value::Float(f) => f.is_finite().then_some(Some(MetaValue::Number {
            value: *f,
            unit: MetaKind::Count,
        })),
        toml::Value::Datetime(dt) => Some(Some(MetaValue::Text(dt.to_string()))),
        toml::Value::Array(_) | toml::Value::Table(_) => None,
    }
}

pub fn parse_json(input: &str) -> BTreeMap<String, BTreeMap<String, MetaValue>> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let value: serde_json::Value = match serde_json::from_str(input) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("lineage.meta.json: {}", printable(&err.to_string()));
            return BTreeMap::new();
        }
    };
    let Some(obj) = value.as_object() else {
        eprintln!("lineage.meta.json: root must be an object");
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    let mut warn = None;
    collect_meta_map(
        "",
        obj,
        "object",
        serde_json::Value::as_object,
        json_to_meta,
        &mut out,
        &mut warn,
    );
    if let Some(msg) = warn {
        eprintln!("lineage.meta.json: {}", printable(&msg));
    }
    out
}

fn json_to_meta(v: &serde_json::Value) -> Option<Option<MetaValue>> {
    match v {
        serde_json::Value::Null => Some(None),
        serde_json::Value::String(s) => Some(parse_non_empty(s)),
        serde_json::Value::Bool(b) => Some(Some(MetaValue::Flag(*b))),
        serde_json::Value::Number(n) => n.as_f64().filter(|f| f.is_finite()).map(|value| {
            Some(MetaValue::Number {
                value,
                unit: MetaKind::Count,
            })
        }),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => None,
    }
}

fn parse_non_empty(s: &str) -> Option<MetaValue> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| parse_value(trimmed))
}

fn join_prefix(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn num(value: f64, unit: MetaKind) -> MetaValue {
        MetaValue::Number { value, unit }
    }

    #[test]
    fn parse_comments_and_units() {
        let sql = "\
-- @rows: 1.5M
-- @kcount: 4K
-- @bcount: 2B
-- @gcount: 3G
-- @plain: 42
-- @size: 120MB
-- @kb: 8KB
-- @gb: 2GB
-- @tb: 1TB
-- @runtime: 45s
-- @mins: 2.5m
-- @hrs: 2h
-- @millis: 150ms
-- @owner: data-team
-- @mixed: 12.5 foo
-- @hot
--   @pinned
-- @bad-key: 1
-- @Upper: 1
-- @1abc: 1
-- @empty:
-- @note extra words
-- regular comment
SELECT 1;
";
        let meta = parse_sql_comments(sql);
        assert_eq!(meta.get("rows"), Some(&num(1_500_000.0, MetaKind::Count)));
        assert_eq!(meta.get("kcount"), Some(&num(4_000.0, MetaKind::Count)));
        assert_eq!(
            meta.get("bcount"),
            Some(&num(2_000_000_000.0, MetaKind::Count))
        );
        assert_eq!(
            meta.get("gcount"),
            Some(&num(3_000_000_000.0, MetaKind::Count))
        );
        assert_eq!(meta.get("plain"), Some(&num(42.0, MetaKind::Count)));
        assert_eq!(
            meta.get("size"),
            Some(&num(120.0 * 1_024.0 * 1_024.0, MetaKind::Bytes))
        );
        assert_eq!(meta.get("kb"), Some(&num(8.0 * 1_024.0, MetaKind::Bytes)));
        assert_eq!(
            meta.get("gb"),
            Some(&num(2.0 * 1_024.0 * 1_024.0 * 1_024.0, MetaKind::Bytes))
        );
        assert_eq!(
            meta.get("tb"),
            Some(&num(1_024.0 * 1_024.0 * 1_024.0 * 1_024.0, MetaKind::Bytes))
        );
        assert_eq!(
            meta.get("runtime"),
            Some(&num(45_000.0, MetaKind::Duration))
        );
        assert_eq!(meta.get("mins"), Some(&num(150_000.0, MetaKind::Duration)));
        assert_eq!(meta.get("hrs"), Some(&num(7_200_000.0, MetaKind::Duration)));
        assert_eq!(meta.get("millis"), Some(&num(150.0, MetaKind::Duration)));
        assert_eq!(
            meta.get("owner"),
            Some(&MetaValue::Text("data-team".into()))
        );
        assert_eq!(meta.get("mixed"), Some(&MetaValue::Text("12.5 foo".into())));
        assert_eq!(meta.get("hot"), Some(&MetaValue::Flag(true)));
        assert_eq!(meta.get("pinned"), Some(&MetaValue::Flag(true)));
        assert!(!meta.contains_key("bad"));
        assert!(!meta.contains_key("Upper"));
        assert!(!meta.contains_key("1abc"));
        assert!(!meta.contains_key("empty"));
        assert!(!meta.contains_key("note"));
    }

    #[test]
    fn parse_toml_and_json_formats() {
        let toml_input = "\
[\"marts.orders\"]
rows = \"2M\"
size = \"64MB\"
files = 12
runtime = \"3.5s\"
view = true
stale = false
owner = \"core\"
empty = \"   \"
BadKey = 1

[raw.orders]
rows = 500
ratio = 1.5

[_managed.\"marts.orders\"]
keys = [\"view\"]
";
        let parsed = parse_toml(toml_input);
        assert_eq!(parsed.len(), 2);
        assert!(!parsed.contains_key("_managed"));
        let orders = &parsed["marts.orders"];
        assert_eq!(orders.get("rows"), Some(&num(2_000_000.0, MetaKind::Count)));
        assert_eq!(
            orders.get("size"),
            Some(&num(64.0 * 1_024.0 * 1_024.0, MetaKind::Bytes))
        );
        assert_eq!(orders.get("files"), Some(&num(12.0, MetaKind::Count)));
        assert_eq!(
            orders.get("runtime"),
            Some(&num(3_500.0, MetaKind::Duration))
        );
        assert_eq!(orders.get("view"), Some(&MetaValue::Flag(true)));
        assert_eq!(orders.get("stale"), Some(&MetaValue::Flag(false)));
        assert_eq!(orders.get("owner"), Some(&MetaValue::Text("core".into())));
        assert!(!orders.contains_key("empty"));
        assert!(!orders.contains_key("BadKey"));

        let raw = &parsed["raw.orders"];
        assert_eq!(raw.get("rows"), Some(&num(500.0, MetaKind::Count)));
        assert_eq!(raw.get("ratio"), Some(&num(1.5, MetaKind::Count)));

        let json_input = r#"{
            "marts.orders": { "rows": "3K", "hot": true, "note": null, "bad": [1, 2] },
            "raw": { "events": { "size": "2GB", "files": 4 } },
            "_managed": { "ignored": { "keys": ["rows"] } }
        }"#;
        let jp = parse_json(json_input);
        assert_eq!(jp.len(), 2);
        assert_eq!(
            jp["marts.orders"].get("rows"),
            Some(&num(3_000.0, MetaKind::Count))
        );
        assert_eq!(jp["marts.orders"].get("hot"), Some(&MetaValue::Flag(true)));
        assert!(!jp["marts.orders"].contains_key("note"));
        assert!(!jp["marts.orders"].contains_key("bad"));
        assert_eq!(
            jp["raw.events"].get("size"),
            Some(&num(2.0 * 1_024.0 * 1_024.0 * 1_024.0, MetaKind::Bytes))
        );
        assert_eq!(
            jp["raw.events"].get("files"),
            Some(&num(4.0, MetaKind::Count))
        );
    }

    #[test]
    fn bad_files_do_not_panic() {
        assert!(parse_toml("[unclosed").is_empty());
        assert!(parse_toml("top = 1").is_empty());
        assert!(parse_json("{bad").is_empty());
        assert!(parse_json("[1, 2, 3]").is_empty());
        assert!(parse_json(r#"{"a": 1}"#).is_empty());
    }

    #[test]
    fn meta_files_override_sql_comments_and_apply_to_sources() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ferrosql-lineage-meta-test-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("marts")).unwrap();
        std::fs::write(
            dir.join("marts/orders.sql"),
            "\
-- @rows: 100K
-- @owner: sql-team
-- @hot
CREATE OR REPLACE VIEW marts.orders AS
SELECT id, amount FROM raw.orders;
",
        )
        .unwrap();
        std::fs::write(
            dir.join("lineage.meta.json"),
            r#"{"marts.orders":{"rows":"1M","owner":"json-team"},"raw.orders":{"rows":"5M"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("lineage.meta.toml"),
            "\
[\"marts.orders\"]
rows = \"2.5M\"
size = \"64MB\"

[raw.orders]
rows = \"10M\"
size = \"512MB\"
",
        )
        .unwrap();

        let (graph, _) = crate::analyze::analyze(&dir).unwrap();
        let summaries: BTreeMap<String, _> = graph
            .summaries()
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();

        let orders = &summaries["marts.orders"].meta;
        assert_eq!(orders.get("rows"), Some(&num(2_500_000.0, MetaKind::Count)));
        assert_eq!(
            orders.get("size"),
            Some(&num(64.0 * 1_024.0 * 1_024.0, MetaKind::Bytes))
        );
        assert_eq!(
            orders.get("owner"),
            Some(&MetaValue::Text("json-team".into()))
        );
        assert_eq!(orders.get("hot"), Some(&MetaValue::Flag(true)));

        let raw = &summaries["raw.orders"].meta;
        assert_eq!(raw.get("rows"), Some(&num(10_000_000.0, MetaKind::Count)));
        assert_eq!(
            raw.get("size"),
            Some(&num(512.0 * 1_024.0 * 1_024.0, MetaKind::Bytes))
        );

        let toml_path = dir.join("lineage.meta.toml");
        assert!(read_capped(&toml_path, 4).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_ansi_removes_sgr_and_preserves_utf8() {
        let input = "Expecting ). Line 381, Col: 24.\n ... lambda \x1b[4mx\x1b[0m:x is not null — café \x1b]0;title\x07ok";
        assert_eq!(
            strip_ansi(input),
            "Expecting ). Line 381, Col: 24.\n ... lambda x:x is not null — café ok"
        );
        assert_eq!(strip_ansi("plain text\nline 2"), "plain text\nline 2");
        assert_eq!(
            strip_ansi("a\x1b]8;;https://x\x1b\\link\x1b]8;;\x1b\\b"),
            "alinkb"
        );
        assert_eq!(strip_ansi("end\x1b"), "end");
    }

    #[test]
    fn extra_columns_patterns_from_toml_and_json() {
        assert!(pattern_matches("transf.scd2_*", "transf.scd2_article"));
        assert!(pattern_matches("TRANSF.SCD2_*", "transf.scd2_x"));
        assert!(pattern_matches("*.scd2_?", "core.scd2_a"));
        assert!(!pattern_matches("*.scd2_?", "core.scd2_ab"));
        assert!(!pattern_matches("transf.scd2_*", "core.scd2_article"));

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ferrosql-lineage-extra-cols-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("lineage.meta.json"),
            r#"{"_columns": {"*.dim_*": ["__loaded_at"], "transf.scd2_*": ["__is_current"]}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("lineage.meta.toml"),
            "\
[_columns]
\"transf.scd2_*\" = [\"__is_current\", \"__valid_from\", \"  __VALID_FROM  \", \"\"]

[_columns.core]
\"fact_?\" = [\"__batch_id\"]

[marts.orders]
rows = \"10K\"
",
        )
        .unwrap();

        let meta = load(&dir);
        assert_eq!(meta.len(), 1);
        assert!(meta.contains_key("marts.orders"));

        let extra = load_extra_columns(&dir);
        assert_eq!(
            extra.matching("transf.scd2_article"),
            vec!["__is_current", "__valid_from"]
        );
        assert_eq!(extra.matching("core.dim_customer"), vec!["__loaded_at"]);
        assert_eq!(extra.matching("core.fact_1"), vec!["__batch_id"]);
        assert!(extra.matching("core.fact_12").is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
