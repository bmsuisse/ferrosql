//! Allocation snapshot gate: verifies exact `(allocs, bytes)` per representative SQL case.
//!
//! Run:    cargo test --release -p ferrosql-core --test alloc_snapshot
//! Update: cargo test --release -p ferrosql-core --test alloc_snapshot -- --update

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::hint::black_box;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::lineage::{self, lineage};
use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
use ferrosql_core::optimizer::{self, optimize};
use ferrosql_core::parser::ParserOptions;
use ferrosql_core::transpile;

static N: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

struct CountingAlloc;

fn add(bytes: usize) {
    N.fetch_add(1, Relaxed);
    BYTES.fetch_add(bytes, Relaxed);
}

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        add(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        add(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

const SNAPSHOT_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/data/alloc_snapshot.json"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Counts {
    allocs: usize,
    bytes: usize,
}

enum Op {
    Tokenize,
    Parse,
    Generate,
    Transpile(&'static str),
    Optimize,
    Lineage(&'static str),
}

const CASES: &[(&str, Op, &str, &str)] = &[
    (
        "tokenize_postgres",
        Op::Tokenize,
        "postgres",
        "SELECT u.id, u.email, COUNT(o.id) AS order_count FROM public.users u \
         LEFT JOIN public.orders o ON o.user_id = u.id WHERE u.created_at >= DATE '2025-01-01' \
         GROUP BY u.id, u.email",
    ),
    (
        "tokenize_tsql",
        Op::Tokenize,
        "tsql",
        "SELECT TOP 10 [u].[id], ISNULL([u].[name], 'anon') AS [name] \
         FROM [dbo].[users] AS [u] WHERE [u].[active] = 1 ORDER BY [u].[id] DESC",
    ),
    (
        "parse_duckdb",
        Op::Parse,
        "duckdb",
        "WITH recent AS (SELECT user_id, amount FROM orders WHERE status = 'paid') \
         SELECT r.user_id, SUM(r.amount) AS total, \
         ROW_NUMBER() OVER (ORDER BY SUM(r.amount) DESC) AS rn FROM recent r GROUP BY r.user_id",
    ),
    (
        "parse_bigquery",
        Op::Parse,
        "bigquery",
        "SELECT u.id, ARRAY_AGG(o.item ORDER BY o.created_at DESC LIMIT 5) AS items \
         FROM `proj.ds.users` u JOIN `proj.ds.orders` o ON u.id = o.user_id \
         WHERE o.status IN ('open', 'shipped') GROUP BY u.id",
    ),
    (
        "generate_base",
        Op::Generate,
        "",
        "SELECT a, b + 1 AS c FROM t WHERE a > 10 AND b IS NOT NULL ORDER BY c DESC LIMIT 20",
    ),
    (
        "generate_spark",
        Op::Generate,
        "spark",
        "SELECT u.id, COLLECT_LIST(o.item) AS items, COALESCE(SUM(o.amount), 0) AS total \
         FROM db.users u LEFT JOIN db.orders o ON u.id = o.user_id GROUP BY u.id",
    ),
    (
        "transpile_pg_to_duckdb",
        Op::Transpile("duckdb"),
        "postgres",
        "SELECT id, name, COALESCE(score, 0) AS score, created_at::DATE AS dt \
         FROM users WHERE active = TRUE AND tags IS NOT NULL",
    ),
    (
        "transpile_tsql_to_bq",
        Op::Transpile("bigquery"),
        "tsql",
        "SELECT TOP 25 u.id, ISNULL(u.name, 'unknown') AS name, o.amount \
         FROM users u INNER JOIN orders o ON u.id = o.user_id WHERE o.amount > 100",
    ),
    (
        "optimize_base",
        Op::Optimize,
        "",
        "SELECT x.a, y.b FROM (SELECT a, id FROM orders WHERE status = 'paid') AS x \
         JOIN (SELECT b, id FROM users WHERE active = TRUE) AS y ON x.id = y.id WHERE x.a > 10",
    ),
    (
        "optimize_postgres",
        Op::Optimize,
        "postgres",
        "WITH paid AS (SELECT user_id, amount FROM orders WHERE status = 'paid') \
         SELECT u.id, SUM(p.amount) AS total FROM users u JOIN paid p ON u.id = p.user_id \
         GROUP BY u.id",
    ),
    (
        "lineage_duckdb",
        Op::Lineage("total"),
        "duckdb",
        "WITH paid AS (SELECT user_id, amount FROM orders WHERE status = 'paid') \
         SELECT u.id, SUM(p.amount) AS total FROM users u JOIN paid p ON u.id = p.user_id \
         GROUP BY u.id",
    ),
    (
        "lineage_spark",
        Op::Lineage("net_amount"),
        "spark",
        "SELECT u.id, o.amount * 2 AS net_amount FROM users u \
         JOIN orders o ON u.id = o.user_id WHERE o.status = 'paid'",
    ),
];

enum Prepared {
    Tokenize(Dialect, &'static str),
    Parse(Dialect, &'static str),
    Generate(Dialect, Ast, NodeId),
    Transpile(&'static str, &'static str, &'static str),
    Optimize(Dialect, Ast, NodeId, MappingSchema),
    Lineage(Dialect, &'static str, &'static str, MappingSchema),
}

fn build_schema(dialect: &Dialect) -> Result<MappingSchema, SqlglotError> {
    let orders = Mapping::from_iter([
        ("id", "INT".into()),
        ("a", "INT".into()),
        ("user_id", "INT".into()),
        ("amount", "DOUBLE".into()),
        ("status", "VARCHAR".into()),
    ]);
    let users = Mapping::from_iter([
        ("id", "INT".into()),
        ("b", "INT".into()),
        ("name", "VARCHAR".into()),
        ("active", "BOOLEAN".into()),
    ]);
    let tables = Mapping::from_iter([("orders", orders), ("users", users)]);
    MappingSchema::from_mapping(tables, dialect.clone(), true)
}

fn prepare(op: &Op, name: &'static str, sql: &'static str) -> Result<Prepared, SqlglotError> {
    let d = Dialect::get_or_raise(name)?;
    Ok(match op {
        Op::Tokenize => Prepared::Tokenize(d, sql),
        Op::Parse => Prepared::Parse(d, sql),
        Op::Generate => {
            let (ast, root) = d.parse_one(sql, ParserOptions::default())?;
            Prepared::Generate(d, ast, root)
        }
        Op::Transpile(write) => Prepared::Transpile(name, write, sql),
        Op::Optimize => {
            let (ast, root) = d.parse_one(sql, ParserOptions::default())?;
            Prepared::Optimize(d.clone(), ast, root, build_schema(&d)?)
        }
        Op::Lineage(col) => Prepared::Lineage(d.clone(), col, sql, build_schema(&d)?),
    })
}

fn measure(run: impl FnOnce() -> Result<(), SqlglotError>) -> Result<Counts, SqlglotError> {
    let (n0, b0) = (N.load(Relaxed), BYTES.load(Relaxed));
    run()?;
    Ok(Counts {
        allocs: N.load(Relaxed) - n0,
        bytes: BYTES.load(Relaxed) - b0,
    })
}

fn run_once(case: &mut Prepared) -> Result<Counts, SqlglotError> {
    match case {
        Prepared::Tokenize(d, sql) => measure(|| {
            let _ = black_box(d.tokenize(sql)?);
            Ok(())
        }),
        Prepared::Parse(d, sql) => measure(|| {
            let _ = black_box(d.parse(sql, ParserOptions::default())?);
            Ok(())
        }),
        Prepared::Generate(d, base, root) => {
            let mut ast = base.clone();
            measure(|| {
                let _ = black_box(d.generate(&mut ast, *root, GeneratorOptions::default())?);
                Ok(())
            })
        }
        Prepared::Transpile(r, w, sql) => measure(|| {
            let (po, go) = (ParserOptions::default(), GeneratorOptions::default());
            let _ = black_box(transpile(sql, r, w, po, go)?);
            Ok(())
        }),
        Prepared::Optimize(d, base, root, schema) => {
            let mut ast = base.clone();
            measure(|| {
                let opts = optimizer::Options::default();
                let _ = black_box(optimize(&mut ast, *root, d, schema, opts)?);
                Ok(())
            })
        }
        Prepared::Lineage(d, col, sql, schema) => measure(|| {
            let _ = black_box(lineage(
                Some(*col),
                sql,
                schema,
                d,
                lineage::Options::default(),
            )?);
            Ok(())
        }),
    }
}

fn format_snapshot(entries: &BTreeMap<String, Counts>) -> String {
    let mut out = String::from("{\n");
    for (i, (id, c)) in entries.iter().enumerate() {
        let comma = if i + 1 < entries.len() { "," } else { "" };
        let _ = writeln!(
            out,
            "  \"{id}\": {{ \"allocs\": {}, \"bytes\": {} }}{comma}",
            c.allocs, c.bytes
        );
    }
    out.push_str("}\n");
    out
}

fn trim_char(s: &str, c: char) -> Result<&str, String> {
    s.trim_start()
        .strip_prefix(c)
        .ok_or_else(|| format!("expected '{c}' near {s:?}"))
}

fn take_str(s: &str) -> Result<(&str, &str), String> {
    let s = trim_char(s, '"')?;
    let end = s.find('"').ok_or("unterminated string")?;
    if s[..end].contains('\\') {
        return Err("unsupported escape in string".to_owned());
    }
    Ok((&s[..end], &s[end + 1..]))
}

fn take_usize(s: &str) -> Result<(usize, &str), String> {
    let s = s.trim_start();
    let end = s.bytes().take_while(u8::is_ascii_digit).count();
    let n = s[..end]
        .parse()
        .map_err(|_| format!("expected integer near {s:?}"))?;
    Ok((n, &s[end..]))
}

fn parse_snapshot(input: &str) -> Result<BTreeMap<String, Counts>, String> {
    let (mut s, mut map) = (trim_char(input, '{')?, BTreeMap::new());
    if !s.trim_start().starts_with('}') {
        loop {
            let (key, rest) = take_str(s)?;
            s = trim_char(trim_char(rest, ':')?, '{')?;
            let (mut allocs, mut bytes) = (None, None);
            if !s.trim_start().starts_with('}') {
                loop {
                    let (field, rest) = take_str(s)?;
                    let (val, rest) = take_usize(trim_char(rest, ':')?)?;
                    match field {
                        "allocs" if allocs.is_none() => allocs = Some(val),
                        "bytes" if bytes.is_none() => bytes = Some(val),
                        _ => return Err(format!("unexpected field '{field}'")),
                    }
                    s = rest.trim_start();
                    if let Some(next) = s.strip_prefix(',') {
                        s = next;
                    } else {
                        break;
                    }
                }
            }
            let counts = Counts {
                allocs: allocs.ok_or("missing 'allocs'")?,
                bytes: bytes.ok_or("missing 'bytes'")?,
            };
            if map.insert(key.to_owned(), counts).is_some() {
                return Err(format!("duplicate case '{key}'"));
            }
            s = trim_char(s, '}')?.trim_start();
            if let Some(next) = s.strip_prefix(',') {
                s = next;
            } else {
                break;
            }
        }
    }
    if !trim_char(s, '}')?.trim_start().is_empty() {
        return Err("trailing characters after JSON object".to_owned());
    }
    Ok(map)
}

fn run() -> Result<ExitCode, String> {
    if cfg!(debug_assertions) {
        eprintln!("alloc_snapshot: skipped in debug build (run with --release)");
        return Ok(ExitCode::SUCCESS);
    }

    let update = env::args().skip(1).any(|arg| arg == "--update");
    let mut prepared = Vec::with_capacity(CASES.len());
    for &(id, ref op, dialect, sql) in CASES {
        let p = prepare(op, dialect, sql).map_err(|e| format!("{id}: prepare failed: {e}"))?;
        prepared.push((id, p));
    }
    // Warm up every case once so lazy OnceLock and tokenizer caches are excluded.
    for (id, case) in &mut prepared {
        let _ = run_once(case).map_err(|e| format!("{id}: warmup failed: {e}"))?;
    }
    let mut actual = BTreeMap::new();
    for (id, case) in &mut prepared {
        let counts = run_once(case).map_err(|e| format!("{id}: measure failed: {e}"))?;
        actual.insert((*id).to_owned(), counts);
    }

    let path = Path::new(SNAPSHOT_PATH);
    if update {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::write(path, format_snapshot(&actual))
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        println!(
            "alloc_snapshot: updated {} ({} cases)",
            path.display(),
            actual.len()
        );
        return Ok(ExitCode::SUCCESS);
    }

    let text = fs::read_to_string(path)
        .map_err(|e| format!("read {}: {e} (run with --update)", path.display()))?;
    let expected = parse_snapshot(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;

    let mut mismatches = 0usize;
    for (id, exp) in &expected {
        match actual.get(id) {
            Some(act) if act == exp => {}
            Some(act) => {
                mismatches += 1;
                eprintln!(
                    "DIFF {id}: allocs {} -> {} ({:+}), bytes {} -> {} ({:+})",
                    exp.allocs,
                    act.allocs,
                    act.allocs as i128 - exp.allocs as i128,
                    exp.bytes,
                    act.bytes,
                    act.bytes as i128 - exp.bytes as i128,
                );
            }
            None => {
                mismatches += 1;
                eprintln!(
                    "MISSING {id}: expected allocs={}, bytes={}",
                    exp.allocs, exp.bytes
                );
            }
        }
    }
    for (id, act) in &actual {
        if !expected.contains_key(id) {
            mismatches += 1;
            eprintln!("EXTRA {id}: got allocs={}, bytes={}", act.allocs, act.bytes);
        }
    }
    if mismatches > 0 {
        eprintln!("alloc_snapshot: {mismatches} mismatch(es) (run with --update to refresh)");
        return Ok(ExitCode::FAILURE);
    }
    println!("alloc_snapshot: ok ({} cases match)", actual.len());
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("alloc_snapshot: {err}");
            ExitCode::FAILURE
        }
    }
}
