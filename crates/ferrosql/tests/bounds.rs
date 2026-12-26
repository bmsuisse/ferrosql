//! No input makes an analysis take memory or work out of proportion. An allocator which counts
//! bounds both without a clock: lists which are copied or built too often show in the total.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use ferrosql::blocks::{NotPhysical, QueryBlocks, query_blocks, render_physical};
use ferrosql::check::check;
use ferrosql::dialects::Dialect;
use ferrosql::facts::query_facts;
use ferrosql::join_lineage::join_lineage;
use ferrosql::output_schema::output_schema;
use ferrosql::partial_lineage::{SourceColumn, TableSchema, partial_lineage};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static TOTAL: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to `System` unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        TOTAL.fetch_add(layout.size(), Relaxed);
        let live = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(live, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

const MB: usize = 1 << 20;

fn list(n: usize, item: impl Fn(usize) -> String) -> String {
    (0..n).map(item).collect::<Vec<_>>().join(", ")
}

/// Each CTE is a self join of the one before, so a `*` doubles at each level.
fn doubling(levels: usize, select: &str) -> String {
    let next = |i| format!("c{} AS (SELECT * FROM c{i} x JOIN c{i} y ON 1 = 1)", i + 1);
    let ctes = list(levels, next);
    format!("WITH c0 AS (SELECT a FROM s.t), {ctes} SELECT {select} FROM c{levels}")
}

/// `n` copies of `leaf`, a power of two, in a tree of little depth.
fn balanced(n: usize, leaf: &str, operator: &str) -> String {
    if n == 1 {
        return leaf.to_owned();
    }
    let half = balanced(n / 2, leaf, operator);
    format!("({half}) {operator} ({half})")
}

/// Every condition and projection over physical columns.
fn render_all(found: &QueryBlocks) -> Vec<Result<String, NotPhysical>> {
    let name = |c: &SourceColumn| Some(format!("{}.{}", c.table, c.column));
    let blocks = found.blocks.iter().enumerate();
    let nodes = blocks.flat_map(|(i, block)| {
        let conditions = block.where_.iter().map(|c| c.node);
        let nodes = conditions.chain(block.projections.iter().map(|p| p.node));
        nodes.map(move |node| (i, node))
    });
    nodes
        .map(|(i, node)| render_physical(found, i, node, name))
        .collect()
}

fn joins(n: usize) -> String {
    (0..n).map(|i| format!(" JOIN s.t{i} ON 1 = 1")).collect()
}

// One test, as the counters are for the whole process
#[test]
fn memory_and_work_are_bounded() {
    a_large_warehouse_query_is_analyzed();
    what_is_cut_short_says_so();
    let wide = list(20_000, |i| format!("x{i}"));
    let lateral = list(8_000, |i| format!("a{i} + 1 AS a{}", i + 1));
    let semi: String = (0..400)
        .map(|i| format!(" LEFT SEMI JOIN s.t{i} ON t.a = t{i}.a"))
        .collect();
    let structs = list(100, |i| {
        format!(
            "c{} AS (SELECT struct(s AS l, s AS r) AS s FROM c{i})",
            i + 1
        )
    });
    let inputs = [
        ("doubling star", doubling(25, "*")),
        ("doubling name", doubling(25, "k")),
        ("deep doubling", doubling(120, "*")),
        ("candidates", {
            let columns = list(20_000, |_| "a".to_owned());
            format!("SELECT {columns} FROM s.t{}", joins(999))
        }),
        ("wide", format!("SELECT {wide} FROM s.t")),
        (
            "lateral aliases",
            format!("SELECT x AS a0, {lateral} FROM s.t"),
        ),
        (
            "wide CTE",
            format!("WITH c AS (SELECT {wide} FROM s.t) SELECT {wide} FROM c"),
        ),
        (
            "wide union",
            format!("SELECT {wide} FROM s.t UNION ALL SELECT {wide} FROM s.t"),
        ),
        ("stars", {
            let stars = list(5_000, |_| "*".to_owned());
            format!("SELECT {stars} FROM s.t{}", joins(999))
        }),
        ("semi joins", {
            let columns = list(5_000, |_| "a".to_owned());
            format!("SELECT {columns} FROM s.t{semi}")
        }),
        (
            "struct types",
            format!("WITH c0 AS (SELECT struct(1 AS f) AS s), {structs} SELECT s FROM c100"),
        ),
        ("long name of operands", {
            let operands = balanced(4_096, "SELECT 1", "UNION ALL");
            format!("SELECT * FROM ({operands}) AS {}", "n".repeat(400_000))
        }),
        ("readers", {
            let readers = balanced(8_192, "SELECT 1 FROM c", "UNION ALL");
            format!("WITH c AS (SELECT 1 FROM s.t{}) {readers}", joins(990))
        }),
        ("merged keys", {
            let keys: String = (0..999).map(|i| format!(" JOIN t{i} USING (k)")).collect();
            let condition = balanced(8_192, "k = 1", "AND");
            format!("SELECT 1 FROM t{keys} WHERE {condition}")
        }),
        ("long table name", {
            let columns = list(30_000, |_| "a.x".to_owned());
            let table = "n".repeat(400_000);
            format!("SELECT 1 FROM {table} AS a WHERE a.y IN ({columns})")
        }),
        ("nested conditions", {
            let columns = list(20_000, |i| format!("x{i}"));
            let open = "SELECT 1 FROM t WHERE y IN (".repeat(100);
            format!("{open}SELECT f({columns}) FROM t{}", ")".repeat(100))
        }),
        ("group keys", {
            let columns = list(20_000, |i| format!("1 AS a{i}"));
            let keys = list(20_000, |i| format!("a{i}"));
            format!("SELECT {columns} FROM t{} GROUP BY {keys}", joins(999))
        }),
        ("lambdas", {
            let parameters = list(20_000, |i| format!("p{i}"));
            let columns = list(20_000, |i| format!("x{i}"));
            format!("SELECT 1 FROM s.t WHERE exists(a, ({parameters}) -> f({columns}) > 0)")
        }),
        ("wide union of one column", {
            let operands = balanced(4_096, "SELECT k FROM s.t", "UNION ALL");
            let columns = list(20_000, |_| "k".to_owned());
            format!("WITH c AS ({operands}) SELECT {columns} FROM c")
        }),
        ("tokens", format!("SELECT 1{}", "<1".repeat(520_000))),
    ];
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let none = |_: Option<&str>, _: Option<&str>, _: &str| None;
    for (name, sql) in &inputs {
        let run = |what: &str, call: &dyn Fn()| {
            let (live, total) = (LIVE.load(Relaxed), TOTAL.load(Relaxed));
            PEAK.store(live, Relaxed);
            call();
            let peak = (PEAK.load(Relaxed) - live) / MB;
            let total = (TOTAL.load(Relaxed) - total) / MB;
            println!("{name}, {what}: {peak} MB at once, {total} MB in all");
            assert!(peak < 400, "{name}, {what}: {peak} MB at once");
            // ponytail: the port of `qualify_columns` copies the select list for each column, up to a
            // limit on their number; lower this if it is made linear
            let most = if what == "output_schema" {
                15_000
            } else {
                3_000
            };
            assert!(total < most, "{name}, {what}: {total} MB in all");
        };
        // An error is as good as a result
        run("partial_lineage", &|| {
            drop(partial_lineage(sql, &dialect, none))
        });
        run("query_facts", &|| drop(query_facts(sql, &dialect, none)));
        run("check", &|| drop(check(sql, &dialect, &[], none)));
        run("output_schema", &|| {
            drop(output_schema(sql, &dialect, none))
        });
        run("query_blocks", &|| {
            if let Ok(found) = query_blocks(sql, &dialect, none) {
                render_all(&found);
            }
        });
        let create = format!("CREATE TABLE s.z AS {sql}");
        run("join_lineage", &|| {
            drop(join_lineage(&[&create], &dialect, none))
        });
    }
}

fn what_is_cut_short_says_so() {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let none = |_: Option<&str>, _: Option<&str>, _: &str| None;
    for select in ["*", "a"] {
        let sql = doubling(25, select);
        assert!(partial_lineage(&sql, &dialect, none).is_err());
        let facts = query_facts(&sql, &dialect, none).unwrap();
        let columns = &facts.statements[0].columns;
        assert!(!columns.is_empty() && columns.iter().all(|c| !c.complete));
        let found = check(&sql, &dialect, &[], none);
        assert!(found.iter().any(|d| d.message == "the query is too large"));
        let found = query_blocks(&sql, &dialect, none).unwrap();
        assert!(found.blocks.iter().all(|b| !b.unresolved.is_empty()));
        assert!(found.blocks[0].relations.iter().all(|r| !r.complete));
    }
    let columns = list(20, |_| "a.x".to_owned());
    let table = "n".repeat(300_000);
    let sql = format!("SELECT 1 FROM {table} AS a WHERE a.x IN (1) AND f({columns})");
    let found = query_blocks(&sql, &dialect, none).unwrap();
    let rendered = render_all(&found);
    assert_eq!(rendered[0], Ok(format!("{table}.x IN (1)")));
    assert_eq!(rendered[1], Err(NotPhysical::TooLarge));
}

/// 60 joined tables of 300 columns each, through two layers of CTEs: far below the limits.
fn a_large_warehouse_query_is_analyzed() {
    let schema = |_: Option<&str>, _: Option<&str>, _: &str| {
        let columns = (0..300).map(|i| (format!("c{i}"), Some("int".to_owned())));
        Some(TableSchema {
            columns: columns.collect(),
            complete: true,
        })
    };
    let sources = list(60, |i| {
        format!("r{i} AS (SELECT * FROM s.src{i} WHERE c1 > 0)")
    });
    let joined: String = (1..60)
        .map(|i| format!(" LEFT JOIN r{i} ON r0.c1 = r{i}.c1"))
        .collect();
    let columns = list(60, |i| format!("r{i}.c{i} AS x{i}"));
    let sql =
        format!("WITH {sources}, m AS (SELECT r0.*, {columns} FROM r0{joined}) SELECT * FROM m");
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let found = partial_lineage(&sql, &dialect, schema).unwrap();
    assert_eq!(found.columns.len(), 360);
    assert!(
        found
            .columns
            .iter()
            .all(|c| c.is_complete() && c.sources.len() == 1)
    );
    assert_eq!(check(&sql, &dialect, &[], schema), []);
    let typed = output_schema(&sql, &dialect, schema).unwrap();
    assert!(
        typed
            .columns
            .iter()
            .all(|c| c.data_type.as_deref() == Some("INT"))
    );
}
