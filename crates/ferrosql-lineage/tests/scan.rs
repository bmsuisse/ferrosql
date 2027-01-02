use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use ferrosql_lineage::analyze::analyze;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.0.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(full, content).expect("write sql file");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn scans_arbitrary_layout_and_keeps_duplicates() {
    let dir = TempDir::new("ferrosql-lineage-scan");
    dir.write(
        "root_src.sql",
        "CREATE TABLE raw.orders AS SELECT 1 AS id, 10 AS amount",
    );
    dir.write(
        "silver/core/sales/orders.sql",
        "SELECT id, amount FROM raw.orders",
    );
    dir.write("gold/report.sql", "SELECT id FROM core.sales_orders");
    dir.write(
        "views/v_totals.sql",
        "CREATE VIEW gold.v_totals AS SELECT amount FROM raw.orders",
    );
    dir.write("dup_a/same.sql", "SELECT 1 AS a");
    dir.write("dup_b/same.sql", "SELECT 2 AS b");
    dir.write(".hidden/skip_hidden.sql", "SELECT 1 AS h");
    dir.write("node_modules/skip_nm.sql", "SELECT 1 AS n");
    dir.write("target/skip_target.sql", "SELECT 1 AS t");
    dir.write("setup.pre_run.sql", "SELECT 1 AS p");
    dir.write("teardown.post_run.sql", "SELECT 1 AS q");

    let (graph, summary) = analyze(&dir.0).expect("analyze failed");
    assert_eq!(summary.files, 6);
    assert_eq!(summary.errors, 0);

    let ids: BTreeSet<String> = graph.summaries().into_iter().map(|t| t.id).collect();
    let expected: BTreeSet<String> = [
        "core.sales_orders",
        "gold.v_totals",
        "raw.orders",
        "report",
        "same (dup_a/same)",
        "same (dup_b/same)",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(ids, expected);
    assert_eq!(
        graph.sql_file("same (dup_a/same)").map(|(rel, _)| rel),
        Some("dup_a/same.sql")
    );
    assert_eq!(
        graph.sql_file("same (dup_b/same)").map(|(rel, _)| rel),
        Some("dup_b/same.sql")
    );

    let hood = graph
        .neighborhood("core.sales_orders", 1, 1)
        .expect("missing core.sales_orders");
    let edges: BTreeSet<(&str, &str)> = hood
        .edges
        .iter()
        .map(|e| (e.from.as_str(), e.to.as_str()))
        .collect();
    assert!(edges.contains(&("raw.orders", "core.sales_orders")));
    assert!(edges.contains(&("core.sales_orders", "report")));

    let orders = hood
        .tables
        .iter()
        .find(|t| t.id == "core.sales_orders")
        .expect("missing table info");
    let id_col = orders
        .columns
        .iter()
        .find(|c| c.name == "id")
        .expect("missing id column");
    assert!(
        id_col
            .sources
            .iter()
            .any(|s| s.table == "raw.orders" && s.column == "id")
    );
}

#[test]
fn named_columns_pass_through_a_star_over_an_unknown_table() {
    let dir = TempDir::new("ferrosql-lineage-star");
    dir.write("a.sql", "CREATE TABLE s.a AS SELECT * FROM raw.unknown");
    dir.write("b.sql", "CREATE TABLE s.b AS SELECT * FROM s.a");
    dir.write("c.sql", "CREATE TABLE s.c AS SELECT zz FROM s.b");
    dir.write(
        "d.sql",
        "CREATE TABLE s.d AS SELECT * FROM raw.one UNION ALL SELECT * FROM raw.two",
    );
    dir.write("e.sql", "CREATE TABLE s.e AS SELECT yy FROM s.d");

    let (graph, _) = analyze(&dir.0).expect("analyze failed");
    let column = |table: &str, name: &str| {
        let hood = graph.neighborhood(table, 0, 0).expect("table");
        let table = hood
            .tables
            .into_iter()
            .find(|t| t.id == table)
            .expect("in neighborhood");
        let column = table.columns.into_iter().find(|c| c.name == name);
        let column = column.expect("column");
        let sources: Vec<String> = column
            .sources
            .iter()
            .map(|s| format!("{}.{}", s.table, s.column))
            .collect();
        (sources, column.unresolved.len())
    };
    assert_eq!(column("s.b", "zz"), (vec!["s.a.zz".to_owned()], 0));
    assert_eq!(column("s.a", "zz"), (vec!["raw.unknown.zz".to_owned()], 0));
    assert!(column("raw.unknown", "zz").0.is_empty());
    let both = vec!["raw.one.yy".to_owned(), "raw.two.yy".to_owned()];
    assert_eq!(column("s.d", "yy"), (both, 1));
}

#[test]
fn a_star_that_is_not_plain_is_unresolved_downstream() {
    let cases = [
        "SELECT s.* FROM raw.t",
        "SELECT * EXCEPT (s), s.* FROM raw.t",
        "SELECT * FROM raw.t CROSS JOIN read_files('x')",
        "SELECT * EXCEPT (zz) FROM raw.t",
        "SELECT a.* EXCEPT (zz), b.* FROM raw.t a, raw.u b",
        "SELECT * REPLACE (1 AS zz) FROM raw.t",
        "SELECT * RENAME (a AS zz) FROM raw.t",
        "SELECT * FROM raw.t PIVOT (sum(v) FOR k IN ('yy'))",
        "SELECT * FROM raw.t UNION ALL SELECT aa, bb FROM raw.u",
        "WITH c(p, q) AS (SELECT * FROM raw.t) SELECT * FROM c",
        "not sql at all (",
    ];
    let views = ["CREATE VIEW s.a(p, q) AS SELECT * FROM raw.t".to_owned()];
    let tables = cases.map(|query| format!("CREATE TABLE s.a AS {query}"));
    for (i, sql) in tables.iter().chain(&views).enumerate() {
        let dir = TempDir::new(&format!("ferrosql-lineage-guess-{i}"));
        // an unparsed file has no name of its own, so it takes the file's
        let name = if sql.contains("not sql") {
            "s.a.sql"
        } else {
            "a.sql"
        };
        dir.write(name, sql);
        dir.write("b.sql", "CREATE TABLE s.b AS SELECT zz FROM s.a");
        dir.write("c.sql", "CREATE TABLE s.c AS SELECT zz AS yy FROM s.b");
        let (graph, _) = analyze(&dir.0).expect("analyze failed");
        let hood = graph.neighborhood("s.c", 3, 0).expect("s.c");
        for (table, column) in [("s.b", "zz"), ("s.c", "yy")] {
            let table = hood.tables.iter().find(|t| t.id == table).expect("table");
            let column = table.columns.iter().find(|c| c.name == column);
            assert!(!column.expect("column").unresolved.is_empty(), "{sql}");
        }
    }
}

#[cfg(unix)]
#[test]
fn an_unreadable_subfolder_is_skipped() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("ferrosql-lineage-unreadable");
    dir.write("a.sql", "SELECT 1 AS a");
    dir.write("closed/b.sql", "SELECT 1 AS b");
    let closed = dir.0.join("closed");
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o0)).expect("chmod");
    let result = analyze(&dir.0);
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).expect("chmod");
    assert!(result.expect("analyze failed").1.files >= 1);
}

fn eval_shop() -> ferrosql_lineage::analyze::LineageGraph {
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/lineage/eval_shop");
    analyze(&dir).unwrap().0
}

#[test]
fn used_by_lists_reads_outside_the_output() {
    let graph = eval_shop();
    let status = graph
        .trace("silver.order_lines_enriched", "status")
        .unwrap();
    let files: std::collections::BTreeSet<&str> =
        status.used_by.iter().map(|u| u.file.as_str()).collect();
    assert_eq!(
        files.into_iter().collect::<Vec<_>>(),
        [
            "gold/product_margin.sql",
            "marts/return_rate.sql",
            "silver/all_sales.sql"
        ]
    );
    assert!(status.used_by.iter().all(|u| u.clause == "where"));
    assert!(
        status.used_by_unknown.is_empty(),
        "{:?}",
        status.used_by_unknown
    );

    let reason = graph.trace("bronze.returns", "reason_code").unwrap();
    assert_eq!(reason.used_by.len(), 2, "{:?}", reason.used_by);
    // read through a CTE
    let line = graph.trace("bronze.returns", "line_no").unwrap();
    assert!(
        line.used_by.iter().any(|u| u.clause == "join"),
        "{:?}",
        line.used_by
    );
    assert!(line.used_by.iter().any(|u| u.clause == "group by"));

    let order = graph.trace("silver.customer_sales", "order_date").unwrap();
    assert!(
        order.used_by.iter().any(|u| u.clause == "window"),
        "{:?}",
        order.used_by
    );

    for column in ["email", "signup_date"] {
        let t = graph.trace("bronze.customers", column).unwrap();
        assert!(t.used_by.is_empty() && t.consumers.is_empty(), "{column}");
    }
}

#[test]
fn trace_steps_carry_clauses_branches_and_counts() {
    let graph = eval_shop();
    let active = graph
        .trace("marts.category_report", "active_products")
        .unwrap();
    assert_eq!(active.steps[0].counts_rows_of, ["bronze.products"]);
    assert!(
        active.steps[0]
            .clauses
            .iter()
            .any(|c| c.contains("status = 'active'")),
        "{:?}",
        active.steps[0].clauses
    );

    let net = graph.trace("silver.all_sales", "net_amount").unwrap();
    let branches = &net.steps[0].branches;
    assert_eq!(branches.len(), 2, "{branches:?}");
    assert_eq!(branches[0].from, ["silver.order_lines_enriched"]);
    assert!(
        branches[0]
            .clauses
            .iter()
            .any(|c| c.contains("'cancelled'"))
    );
    assert_eq!(branches[1].from, ["bronze.web_sales"]);
    assert!(branches[1].clauses.is_empty());
    assert!(
        net.steps[0].clauses.is_empty(),
        "{:?}",
        net.steps[0].clauses
    );

    let leaf = net.steps.last().unwrap();
    assert_eq!(leaf.kind, ferrosql_lineage::trace::TransformKind::Source);
}

#[test]
fn used_by_marks_what_cannot_be_determined() {
    let dir = TempDir::new("used-by-unknown");
    dir.write("a.sql", "SELECT x FROM raw.t JOIN raw.u ON k = 1");
    dir.write(
        "b.sql",
        "SELECT x FROM raw.t WHERE EXISTS (SELECT 1 FROM raw.u WHERE u.id = t.id)",
    );
    dir.write(
        "c.sql",
        "SELECT x FROM raw.t WHERE y IN (SELECT y FROM raw.u)",
    );
    dir.write(
        "d.sql",
        "SELECT x AS y, COUNT(*) AS n FROM raw.t GROUP BY y",
    );
    dir.write("e.sql", "SELECT t.x FROM raw.t JOIN raw.u USING (z)");
    dir.write("f.sql", "SELECT t.x FROM raw.t WHERE ((");
    let (graph, _) = analyze(&dir.0).unwrap();
    // read only in a filter, so not a column of the graph
    let column = |table: &str, column: &str| graph.trace(table, column).unwrap();
    // correlated subquery, resolved to the outer table
    assert_eq!(column("raw.t", "id").used_by[0].file, "b.sql");
    // nobody knows the columns of raw.u, so `y` may be of the outer raw.t
    assert!(column("raw.u", "y").used_by.is_empty());
    assert!(!column("raw.u", "y").used_by_unknown.is_empty());
    assert!(
        column("raw.u", "z")
            .used_by
            .iter()
            .any(|u| u.clause == "join")
    );
    // `k` is of raw.t or raw.u, and `y` may be the alias: neither is guessed
    assert!(column("raw.t", "k").used_by.is_empty());
    assert!(!column("raw.t", "k").used_by_unknown.is_empty());
    assert!(
        column("raw.t", "y")
            .used_by
            .iter()
            .all(|u| u.file != "d.sql")
    );
    assert!(
        column("raw.t", "y")
            .used_by_unknown
            .iter()
            .any(|u| u.file == "d.sql")
    );
    assert!(
        column("raw.t", "x")
            .used_by_unknown
            .iter()
            .any(|u| u.file == "f.sql")
    );
    assert!(graph.trace("raw.t", "nope").is_err());
}

const BASE: &str = "create view stg.s as select id, c, k, arr from raw.base";

fn scan(tag: &str, files: &[(&str, &str)]) -> (TempDir, ferrosql_lineage::analyze::LineageGraph) {
    let dir = TempDir::new(&format!("ferrosql-lineage-{tag}"));
    for (path, sql) in files {
        dir.write(path, sql);
    }
    let (graph, _) = analyze(&dir.0).expect("analyze failed");
    (dir, graph)
}

#[test]
fn columns_come_from_the_statement_which_defines_the_table() {
    let create = "create table m.v as select a from raw.s;\n";
    for (tag, rest, incomplete) in [
        ("trailing", "select z as a from raw.u", false),
        ("other", "insert into m.log select z as a from raw.u", false),
        ("insert", "insert into m.v select z from raw.u", true),
        (
            "merge",
            "merge into m.v t using raw.u u on t.id = u.id when matched then update set a = u.z",
            true,
        ),
        ("update", "update v set a = 1", true),
        ("delete", "delete from m.v where a = 1", true),
    ] {
        let (_dir, graph) = scan(
            tag,
            &[
                ("m/v.sql", &format!("{create}{rest}")),
                ("m/w.sql", "create view m.w as select a from m.v"),
            ],
        );
        for (table, depth) in [("m.v", 0), ("m.w", 1)] {
            let trace = graph.trace(table, "a").expect("trace");
            assert_eq!(trace.steps[depth].sources[0].table, "raw.s", "{tag}");
            assert_eq!(
                trace.steps[0].unresolved.is_empty(),
                !incomplete,
                "{tag} {table}: {:?}",
                trace.steps[0].unresolved
            );
        }
    }
    let (_dir, graph) = scan(
        "temp-view",
        &[(
            "m/t.sql",
            "create temporary view tv as select id from raw.s;\ncreate table m.t as select id from tv",
        )],
    );
    let step = &graph.trace("m.t", "id").expect("trace").steps[0];
    assert!(!step.unresolved.is_empty());
}

#[test]
fn a_generator_without_column_names_under_a_star_is_not_certain() {
    for generator in ["posexplode(arr)", "explode(arr)"] {
        let (_dir, graph) = scan(
            "generator",
            &[
                (
                    "a/v.sql",
                    &format!("create view a.v as select * from raw.s lateral view {generator}"),
                ),
                ("b/w.sql", "create view b.w as select col as out from a.v"),
            ],
        );
        let step = &graph.trace("b.w", "out").expect("trace").steps[0];
        assert!(!step.unresolved.is_empty(), "{generator}");
    }
}

#[test]
fn no_read_of_a_column_is_silent() {
    for (tag, reader) in [
        ("distribute", "select id from stg.s distribute by c"),
        ("sort", "select id from stg.s sort by c"),
        ("cluster", "select id from stg.s cluster by c"),
        (
            "unpivot",
            "select id, n from stg.s unpivot (n for m in (c, k))",
        ),
        (
            "pivot",
            "select * from stg.s pivot (sum(k) for c in ('a', 'b'))",
        ),
        (
            "lateral",
            "select s.id from stg.s s, lateral explode(s.c) as t(e)",
        ),
        (
            "correlated",
            "select id from stg.s where exists (select 1 from raw.o o where o.v = c)",
        ),
        ("natural", "select s.id from stg.s s natural join raw.o o"),
        (
            "merge",
            "create table m.t as select id from stg.s;\nmerge into m.t t using stg.s s on t.id = s.c when matched then delete",
        ),
        (
            "temp",
            "create temporary view tv as select id from stg.s where c = 1;\ncreate table m.t as select id from tv",
        ),
        (
            "merge-star",
            "create table m.t as select id from raw.o;\nmerge into m.t t using stg.s s on t.id = s.id when matched then update set *",
        ),
        (
            "insert-star",
            "create table m.t as select id from raw.o;\ninsert into m.log select * from stg.s",
        ),
        ("in-output", "select c from stg.s, raw.o"),
    ] {
        let (_dir, graph) = scan(tag, &[("stg/s.sql", BASE), ("m/r.sql", reader)]);
        let trace = graph.trace("stg.s", "c").expect("trace");
        assert!(
            !(trace.used_by.is_empty()
                && trace.used_by_unknown.is_empty()
                && trace.consumers.is_empty()),
            "{tag}"
        );
    }
}

#[test]
fn a_correlated_column_is_not_credited_to_the_inner_table() {
    let (_dir, graph) = scan(
        "correlated-inner",
        &[
            ("stg/s.sql", BASE),
            (
                "m/r.sql",
                "select id from stg.s where exists (select 1 from raw.o o where o.v = c)",
            ),
        ],
    );
    let inner = graph.trace("raw.o", "c").expect("trace");
    assert!(inner.used_by.is_empty(), "{:?}", inner.used_by);
    assert!(!inner.used_by_unknown.is_empty());
}

#[test]
fn a_cut_used_by_says_so() {
    let readers: Vec<(String, String)> = (0..100)
        .map(|i| {
            (
                format!("r/f{i:03}.sql"),
                format!("create view m.f{i:03} as select id from raw.s where c = {i}"),
            )
        })
        .collect();
    let files: Vec<(&str, &str)> = readers
        .iter()
        .map(|(p, s)| (p.as_str(), s.as_str()))
        .collect();
    let (_dir, graph) = scan("cut", &files);
    let trace = graph.trace("raw.s", "c").expect("trace");
    assert_eq!(trace.used_by.len(), 64);
    assert!(trace.truncated);
}

#[test]
fn a_write_from_another_file_makes_the_table_incomplete() {
    for (tag, target, table) in [
        ("write-file", "m.log", "m.log"),
        ("write-source", "raw.s", "raw.s"),
    ] {
        let (_dir, graph) = scan(
            tag,
            &[
                ("m/log.sql", "create table m.log as select a from raw.s"),
                (
                    "m/w.sql",
                    &format!("create table m.w as select a from {table};\n"),
                ),
                (
                    "m/x.sql",
                    &format!(
                        "create table m.x as select 1 as one;\ninsert into {target} select z from raw.u"
                    ),
                ),
            ],
        );
        for id in [table, "m.w"] {
            let step = &graph.trace(id, "a").expect("trace").steps[0];
            assert!(!step.unresolved.is_empty(), "{tag} {id}");
        }
    }
}

#[test]
fn a_table_is_certain_only_with_one_writer_which_defines_it() {
    const VIEW: &str = "create view m.v as select a from raw.s";
    type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], bool);
    let cases: &[Case] = &[
        ("alone", &[("m/v.sql", VIEW)], true),
        (
            "reads-and-maintenance",
            &[(
                "m/v.sql",
                "drop table if exists m.v; create table m.v as select a from raw.s; optimize m.v; select 1",
            )],
            true,
        ),
        (
            "insert",
            &[
                ("m/v.sql", VIEW),
                ("m/l.sql", "insert into m.v select z as a from raw.u"),
            ],
            false,
        ),
        (
            "merge",
            &[
                ("m/v.sql", VIEW),
                (
                    "m/l.sql",
                    "merge into m.v t using raw.u u on t.a = u.z when matched then delete",
                ),
            ],
            false,
        ),
        (
            "multi-insert",
            &[
                ("m/v.sql", VIEW),
                (
                    "m/l.sql",
                    "from raw.u insert into m.v select z as a insert into m.w select y",
                ),
            ],
            false,
        ),
        (
            "alter",
            &[
                ("m/v.sql", VIEW),
                ("m/l.sql", "alter view m.v as select z as a from raw.u"),
            ],
            false,
        ),
        (
            "unparsable",
            &[
                ("m/v.sql", VIEW),
                ("m/l.sql", "begin insert into m.v select z from raw.u; end"),
            ],
            false,
        ),
        (
            "second-create",
            &[(
                "m/v.sql",
                "create table m.v as select a from raw.s; create table if not exists m.v as select z as a from raw.u",
            )],
            false,
        ),
        (
            "ddl-insert",
            &[(
                "m/v.sql",
                "create table m.v (a int); insert into m.v select z as a from raw.u",
            )],
            true,
        ),
        (
            "ddl-insert-list",
            &[(
                "m/v.sql",
                "create table m.v (a int, b int); insert into m.v (b, a) select y as b, x as a from raw.u",
            )],
            true,
        ),
        (
            "ddl-insert-swapped",
            &[(
                "m/v.sql",
                "create table m.v (a int, b int); insert into m.v (b, a) select x as a, y as b from raw.u",
            )],
            false,
        ),
        (
            "ddl-insert-by-position",
            &[(
                "m/v.sql",
                "create table m.v (a int, b int); insert into m.v select b, a from raw.u",
            )],
            false,
        ),
        (
            "column-list",
            &[(
                "m/v.sql",
                "create view m.v (b, a) as select a, b from raw.s",
            )],
            false,
        ),
        (
            "temp-view",
            &[(
                "m/v.sql",
                "create temp view s as select z as a from raw.u; create table m.v as select a from s",
            )],
            false,
        ),
        (
            "cache",
            &[(
                "m/v.sql",
                "cache table s as select z as a from raw.u; create table m.v as select a from s",
            )],
            false,
        ),
    ];
    for &(tag, files, certain) in cases {
        let (_dir, graph) = scan(&format!("writer-{tag}"), files);
        let step = &graph.trace("m.v", "a").expect(tag).steps[0];
        assert_eq!(
            step.unresolved.is_empty(),
            certain,
            "{tag}: {:?}",
            step.unresolved
        );
    }
}

#[test]
fn a_temporary_view_does_not_name_the_table_of_the_file() {
    let (_dir, graph) = scan(
        "temp-final",
        &[(
            "m/v.sql",
            "create temp view s as select z as a from raw.u; select a as b from s",
        )],
    );
    let step = &graph.trace("v", "b").expect("trace").steps[0];
    assert!(!step.unresolved.is_empty());
}

#[test]
fn a_whole_row_read_is_never_certainly_unused() {
    for (tag, reader) in [
        ("hash", "select id from stg.s where hash(*) = 1"),
        ("count-distinct", "select count(distinct *) n from stg.s"),
        (
            "struct",
            "select sha2(to_json(struct(s.*)), 256) h from stg.s s",
        ),
        ("row", "select to_json(s) h from stg.s s"),
        ("qualified-row", "select to_json(stg.s) h from stg.s"),
        (
            "distinct",
            "with q as (select distinct * from stg.s) select id from q",
        ),
        (
            "except",
            "select id from (select * from stg.s except select * from raw.o) x",
        ),
        ("order-all", "select id from stg.s order by all"),
        ("insert-table", "insert into m.u table stg.s"),
        ("command", "execute immediate 'select c from stg.s'"),
    ] {
        let (_dir, graph) = scan(
            &format!("row-{tag}"),
            &[("stg/s.sql", BASE), ("m/r.sql", reader)],
        );
        let trace = graph.trace("stg.s", "c").expect("trace");
        assert!(!trace.used_by_unknown.is_empty(), "{tag}");
    }
    for clause in ["distribute by", "cluster by"] {
        let (_dir, graph) = scan(
            "row-alias",
            &[
                ("stg/s.sql", BASE),
                ("m/r.sql", &format!("select id as c from stg.s {clause} c")),
            ],
        );
        let trace = graph.trace("stg.s", "c").expect("trace");
        assert!(trace.used_by.is_empty(), "{clause}: {:?}", trace.used_by);
    }
}

#[test]
fn names_and_scopes_are_not_guessed() {
    const VIEW: &str = "create view stg.s as select id, c from raw.base";
    // the column is either traced with a gap or not traced as certain
    for (tag, reader) in [
        ("catalog", "create view m.r as select c from dev.stg.s"),
        ("use", "use schema stg; create view m.r as select c from s"),
        (
            "global-temp",
            "create global temp view t as select c from stg.s; create view m.r as select c from global_temp.t",
        ),
        (
            "cte-scope",
            "create temp view t as select c from stg.s; create view m.r as select c from t where c in (with t as (select 1 as c) select c from t)",
        ),
    ] {
        let (_dir, graph) = scan(
            &format!("name-{tag}"),
            &[("stg/s.sql", VIEW), ("m/r.sql", reader)],
        );
        let step = &graph.trace("m.r", "c").expect(tag).steps[0];
        assert!(!step.unresolved.is_empty(), "{tag}");
    }
    // `c` of the table may be read: not certainly there, and not certainly unused
    for (tag, table, reader) in [
        (
            "lateral",
            "raw.i",
            "select o.id from raw.o o cross join lateral (select v from raw.i i where i.k = o.id and c = 1) q",
        ),
        (
            "exists-on",
            "raw.u",
            "select o.id from stg.s o join raw.p p on o.id = p.id and exists (select 1 from raw.u u where u.v > c)",
        ),
        (
            "using",
            "raw.p",
            "select o.id from raw.o o join raw.p p using (id) join raw.q q using (c)",
        ),
        ("unqualified-name", "stg.s", "select c from s"),
        (
            "replace-using",
            "stg.s",
            "insert into stg.s replace using (c) select * from raw.z",
        ),
        (
            "temp-shadow",
            "stg.s",
            "create temp table s as select 1 as c; select 1 as one from s where c = 1",
        ),
    ] {
        let (_dir, graph) = scan(
            &format!("read-{tag}"),
            &[("stg/s.sql", VIEW), ("m/r.sql", reader)],
        );
        let trace = graph.trace(table, "c").expect(tag);
        assert!(!trace.used_by_unknown.is_empty(), "{tag}");
    }
    // `o.c` in the CTE is a field of its own column `o`, not the `c` of the outer alias `o`
    let (_dir, graph) = scan(
        "read-struct",
        &[
            ("stg/s.sql", VIEW),
            (
                "m/r.sql",
                "with q as (select id from raw.e where o.c > 0) select o.id from stg.s o join q on o.id = q.id",
            ),
        ],
    );
    let trace = graph.trace("stg.s", "c").expect("trace");
    assert!(trace.used_by.is_empty(), "{:?}", trace.used_by);
    // a read by another statement is listed even if the column is also passed on
    let (_dir, graph) = scan(
        "read-insert",
        &[
            ("stg/s.sql", VIEW),
            (
                "m/p.sql",
                "insert into m.audit select max(c) from stg.s; create view m.p as select c from stg.s",
            ),
        ],
    );
    assert!(!graph.trace("stg.s", "c").expect("trace").used_by.is_empty());
    // a column nobody listed is as uncertain as the listed ones
    let (_dir, graph) = scan(
        "unlisted",
        &[(
            "l.sql",
            "insert into events select 1 as id, 2 as sev; create view alerts as select id from events where sev > 1",
        )],
    );
    assert!(
        !graph.trace("events", "sev").expect("trace").steps[0]
            .unresolved
            .is_empty()
    );
    // the alias may be meant in WHERE and is in HAVING
    let (_dir, graph) = scan(
        "alias-where",
        &[("m/r.sql", "select id as c from raw.o where c > 1")],
    );
    let trace = graph.trace("raw.o", "c").expect("trace");
    assert!(trace.used_by.is_empty() && !trace.used_by_unknown.is_empty());
}

#[test]
fn pre_and_post_run_files_are_writers_and_readers() {
    let (_dir, graph) = scan(
        "hooks",
        &[
            ("m/v.sql", "create table m.v as select a from raw.s"),
            (
                "m/v.post_run.sql",
                "insert into m.v select z as a from raw.u",
            ),
        ],
    );
    let trace = graph.trace("m.v", "a").expect("trace");
    assert!(!trace.steps[0].unresolved.is_empty());
    assert!(!trace.used_by_unknown.is_empty());
    assert!(graph.sql_file("v.post_run").is_none());
}

#[test]
fn a_recursive_cte_is_not_the_table_of_its_name() {
    let (_dir, graph) = scan(
        "recursive",
        &[
            (
                "tree.sql",
                "create view tree as select id, lvl from raw.other",
            ),
            (
                "m/h.sql",
                "create view m.h as with recursive tree as (select id, 0 as lvl from raw.nodes union all select n.id, t.lvl + 1 as lvl from raw.nodes n join tree t on n.parent = t.id where t.lvl < 5) select id from tree",
            ),
        ],
    );
    let trace = graph.trace("tree", "lvl").expect("trace");
    assert!(trace.used_by.is_empty(), "{:?}", trace.used_by);
}

#[test]
fn a_two_level_file_is_the_table_which_is_read_by_its_path_name() {
    let (_dir, graph) = scan(
        "by-path",
        &[
            ("gold/core/dim/item.sql", "select id from raw.items"),
            ("export/shop/product.sql", "select id from core.dim_item"),
            (
                "export/shop/feed.sql",
                "select id from main.export.shop_product",
            ),
            // nothing reads export.shop_feed, so the file keeps its name
            ("export/shop/unread.sql", "select id from raw.items"),
        ],
    );
    assert!(graph.sql_file("export.shop_product").is_some());
    assert!(graph.sql_file("unread").is_some());
    assert!(graph.sql_file("core.dim_item").is_some());
    let impact = graph.impact("raw.items", Some("id"), 8).unwrap();
    assert!(impact.coverage.complete);
    assert!(
        impact
            .affected_columns
            .iter()
            .any(|c| c.table == "main.export.shop_product" || c.table == "feed")
    );
}

#[test]
fn a_name_which_may_mean_two_things_links_neither_and_says_so() {
    for files in [
        // two paths give a.b_c_d
        vec![
            ("a/b_c/d.sql", "select id from raw.x"),
            ("a/b/c_d.sql", "select id from raw.x"),
            ("r/reader.sql", "select id from a.b_c_d"),
        ],
        // another file has the name in a catalog
        vec![
            ("a/b_c/d.sql", "select id from raw.x"),
            (
                "r/owner.sql",
                "create view cat.a.b_c_d as select id from raw.x",
            ),
            ("r/reader.sql", "select id from a.b_c_d"),
        ],
        // the file is also read by the name it has
        vec![
            ("a/b_c/d.sql", "select id from raw.x"),
            ("r/other.sql", "select id from d"),
            ("r/reader.sql", "select id from a.b_c_d"),
        ],
    ] {
        let (_dir, graph) = scan("ambiguous", &files);
        assert!(graph.sql_file("a.b_c_d").is_none());
        assert_eq!(graph.coverage().ambiguous_names, 1);
        assert!(!graph.coverage().complete);
        assert_eq!(graph.codebase_summary().ambiguous_names[0].name, "a.b_c_d");
        let reader = graph.trace("reader", "id").unwrap();
        assert!(!reader.steps[0].unresolved.is_empty());
        let impact = graph.impact("raw.x", None, 8).unwrap();
        assert!(!impact.coverage.complete);
        assert!(impact.used_by_unknown.iter().any(|u| u.table == "reader"));
    }
}

#[test]
fn a_file_which_only_creates_a_function_is_no_error() {
    let (_dir, graph) = scan(
        "functions",
        &[
            ("m/item.sql", "select id from raw.items"),
            (
                "fn/double.sql",
                "create or replace function udf_double(x int) returns int return x * 2",
            ),
            (
                "fn/top.sql",
                "drop function if exists f; create function f() returns int \
                 return (select max(id) from raw.items where qty > 0)",
            ),
            // read by its name, so it is not the function file of that name
            ("m/named.sql", "select id from double"),
        ],
    );
    assert_eq!(graph.codebase_summary().errors, 0);
    assert!(graph.coverage().complete);
    assert!(graph.sql_file("double").is_none());
    let id = graph.trace("raw.items", "id").unwrap();
    assert!(id.used_by_unknown.is_empty());
    assert!(id.used_by.iter().any(|u| u.table == "top"));
    let qty = graph.trace("raw.items", "qty").unwrap();
    assert_eq!(qty.used_by[0].clause, "where");
    let impact = graph.impact("raw.items", None, 8).unwrap();
    assert!(impact.affected_tables.iter().any(|t| t.id == "top"));
}

#[test]
fn the_callers_of_a_function_which_reads_a_table_are_its_consumers() {
    let (_dir, graph) = scan(
        "function-callers",
        &[
            (
                "fn/top.sql",
                "create function s.top_id() returns int return (select max(id) from raw.items)",
            ),
            (
                "fn/next.sql",
                "create function next_id() returns int return s.top_id() + 1",
            ),
            ("m/a.sql", "select s.top_id() as t from raw.other"),
            ("m/b.sql", "select next_id() as n from raw.other"),
            ("m/c.sql", "select t from a"),
            // a function which has the name of a built-in one
            (
                "fn/upper.sql",
                "create function s.upper(x string) returns string \
                 return (select max(name) from raw.items where name = x)",
            ),
            ("m/d.sql", "select s.upper(name) as u from raw.other"),
        ],
    );
    let impact = graph.impact("raw.items", Some("id"), 8).unwrap();
    assert!(!impact.coverage.complete);
    for id in ["a", "b", "c", "d", "next", "top", "upper"] {
        assert!(impact.affected_tables.iter().any(|t| t.id == id), "{id}");
    }
    let seen = graph.trace("raw.items", "id").unwrap();
    for id in ["a", "b", "next"] {
        assert!(seen.used_by_unknown.iter().any(|u| u.table == id), "{id}");
    }
    let through = graph.trace("c", "t").unwrap();
    assert!(!through.steps[0].unresolved.is_empty());
}

#[test]
fn a_function_file_which_may_read_unseen_is_still_an_error() {
    for body in [
        "create function f() returns int language sql as 'select count(*) from raw.items'",
        "create function f(x int) returns int language python as $$\nfrom math import sqrt\nreturn x\n$$",
        "create function f() returns int language python as $$\nreturn spark.table('t')\n$$",
        "create function f() returns int language sql as $$\nselect count(*)\nfrom items import\n$$",
        "create function f() returns int language python as $$\nfrom pyspark.sql import SparkSession\nreturn q\n$$",
        "create function f() returns int return (select max(a) from identifier('raw.t'))",
        "create function f() returns table(a int) return select * from table_changes('raw.t', 1)",
        "use s; create function f() returns int return (select max(id) from items)",
        "create function f(x int) returns int return x; insert into t values (1)",
    ] {
        let (_dir, graph) = scan("opaque-function", &[("fn/f.sql", body)]);
        assert_eq!(graph.coverage().parse_errors, 1, "{body}");
    }
}

#[test]
fn expressions_keep_the_spelling_of_names() {
    let (_dir, graph) = scan(
        "spelling",
        &[
            (
                "t.sql",
                "with c as (select struct(id as `itemId`) as `myStruct` from raw.items) \
                 select myStruct as `Out` from c",
            ),
            ("u.sql", "select Ärger as ÄRGER from raw.items"),
        ],
    );
    let out = graph.trace("t", "out").unwrap();
    assert_eq!(out.steps[0].expression, "myStruct AS `Out`");
    assert!(
        out.steps[0]
            .inner_steps
            .iter()
            .any(|s| s.expression == "STRUCT(id AS `itemId`) AS `myStruct`")
    );
    assert_eq!(
        graph.trace("u", "ärger").unwrap().steps[0].kind,
        ferrosql_lineage::trace::TransformKind::Copy
    );
}

#[test]
fn a_page_of_impact_has_the_total_and_the_next_offset() {
    let dir = TempDir::new("ferrosql-lineage-paging");
    dir.write("base/hub.sql", "select id from raw.big");
    for i in 0..521 {
        dir.write(&format!("base/c{i:03}.sql"), "select id from hub");
    }
    let (graph, _) = analyze(&dir.0).unwrap();
    let all = graph.impact("hub", Some("id"), 8).unwrap();
    assert_eq!((all.total_tables, all.affected_tables.len()), (521, 521));
    assert!(!all.truncated);

    let mut first = all.clone();
    first.page(0, 500);
    assert_eq!((first.total_tables, first.total_columns), (521, 521));
    assert_eq!(
        (first.affected_tables.len(), first.next_offset),
        (500, Some(500))
    );
    assert!(first.truncated);

    let mut last = all;
    last.page(500, 500);
    assert_eq!(last.affected_tables.len(), 21);
    assert_eq!(last.affected_tables[0].id, "c500");
    assert_eq!(last.next_offset, None);
    // a page is never the whole answer
    assert!(last.truncated);
}

/// Whether the answer for `raw.items.id` says it may miss `consumer`, or has it.
fn has_or_admits(graph: &ferrosql_lineage::analyze::LineageGraph, consumer: &str) -> bool {
    let impact = graph.impact("raw.items", Some("id"), 8).unwrap();
    !impact.coverage.complete || impact.affected_tables.iter().any(|t| t.id == consumer)
}

#[test]
fn the_own_read_of_a_file_does_not_link_it() {
    let (_dir, graph) = scan(
        "self-read",
        &[(
            "export/shop/product.sql",
            "select id from export.shop_product",
        )],
    );
    let impact = graph.impact("export.shop_product", Some("id"), 8).unwrap();
    assert!(impact.affected_tables.iter().any(|t| t.id == "product"));
}

#[test]
fn a_name_which_any_statement_creates_is_not_given_to_a_path() {
    for create in [
        "create temporary table a.b_name as select id from raw.y; \
         create table zz as select id from a.b_name",
        "create table a.b_name as select id from raw.y; \
         create table zz as select id from a.b_name",
    ] {
        let (_dir, graph) = scan(
            "owned",
            &[
                ("a/b/name.sql", "select id from raw.x"),
                ("setup.sql", create),
            ],
        );
        assert_ne!(
            graph.sql_file("a.b_name").map(|(rel, _)| rel),
            Some("a/b/name.sql"),
            "{create}"
        );
        let impact = graph.impact("raw.x", Some("id"), 8).unwrap();
        assert!(
            !impact.affected_tables.iter().any(|t| t.id == "zz"),
            "{create}"
        );
    }
}

#[test]
fn a_function_which_calls_a_function_is_not_complete_without_it() {
    for (dialect, files) in [
        (
            "postgres",
            vec![
                ("item.sql", "select id from raw.items"),
                (
                    "g.sql",
                    "create function g() returns int return (select max(id) from raw.items)",
                ),
                (
                    "f.sql",
                    "create function f() returns int language sql as $$ select g() $$",
                ),
            ],
        ),
        (
            "databricks",
            vec![
                (
                    "g.sql",
                    "create function g() returns int return (select max(id) from raw.items); \
                     select 1 as one",
                ),
                ("f.sql", "create function f() returns int return g() + 1"),
            ],
        ),
    ] {
        let dir = TempDir::new(&format!("ferrosql-lineage-nested-{dialect}"));
        for (path, sql) in &files {
            dir.write(path, sql);
        }
        let (graph, _) = ferrosql_lineage::analyze::analyze_with_dialect(&dir.0, dialect).unwrap();
        assert!(has_or_admits(&graph, "f"), "{dialect}");
    }
}

#[test]
fn the_callers_of_any_function_which_reads_are_seen() {
    for (dialect, function) in [
        (
            "databricks",
            "create function g() returns int return (select max(id) from raw.items); \
             select 1 as one",
        ),
        (
            "bigquery",
            "create function ds.g() as ((select max(id) from raw.items))",
        ),
    ] {
        let dir = TempDir::new(&format!("ferrosql-lineage-callers-{dialect}"));
        dir.write("g.sql", function);
        dir.write("item.sql", "select id from raw.items");
        let call = if dialect == "bigquery" {
            "ds.g()"
        } else {
            "g()"
        };
        dir.write("caller.sql", &format!("select {call} as v from raw.other"));
        let (graph, _) = ferrosql_lineage::analyze::analyze_with_dialect(&dir.0, dialect).unwrap();
        assert!(has_or_admits(&graph, "caller"), "{dialect}");
    }
}

#[test]
fn a_deeper_path_with_the_same_name_is_listed_as_ambiguous() {
    let (_dir, graph) = scan(
        "deeper",
        &[
            ("z/a/b/name.sql", "select id from raw.x"),
            ("a/b/name.sql", "select id from raw.items"),
            ("r.sql", "select id from a.b_name"),
        ],
    );
    assert_eq!(graph.coverage().ambiguous_names, 1);
    assert!(has_or_admits(&graph, "r"));
}

#[test]
fn metadata_keyed_by_the_old_stem_follows_a_linked_file() {
    let (_dir, graph) = scan(
        "meta-stem",
        &[
            ("export/shop/product.sql", "select id from raw.items"),
            ("r.sql", "select id from export.shop_product"),
            ("lineage.meta.toml", "[product]\nowner = \"team\"\n"),
        ],
    );
    let table = graph
        .summaries()
        .into_iter()
        .find(|t| t.id == "export.shop_product")
        .unwrap();
    assert!(table.meta.contains_key("owner"));
}

/// A seeded xorshift: the projects below are the same on every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

type Deps = BTreeSet<String>;
/// `(dialect, (path, sql), (source table, the files which depend on it))`
/// A call of `ds.f`, in BigQuery sometimes quoted with its project as one name.
fn spell(rng: &mut Rng, dialect: &str, name: &str) -> String {
    match dialect == "bigquery" && rng.one_in(2) {
        true => format!("`my-proj.{name}`"),
        false => name.to_owned(),
    }
}

type Project = (&'static str, Vec<(String, String)>, Vec<(String, Deps)>);

/// A random folder whose real dependencies are known: its files, and which of them depend on each
/// source table.
fn random_project(rng: &mut Rng) -> Project {
    let dialect = ["databricks", "postgres", "bigquery"][rng.below(3)];
    // what leaves every answer incomplete is in some projects only, so the rest can be checked
    let (opaque, doubtful) = (rng.one_in(4), rng.one_in(3));
    let mut files: Vec<(String, String, Deps)> = Vec::new();
    // the name a table is read by, and what reading it depends on
    let mut tables: Vec<(String, Deps)> = Vec::new();
    // the call of a function, and what it depends on
    let mut functions: Vec<(String, Deps)> = Vec::new();
    let from = |name: &str| (name.to_owned(), Deps::from([name.to_owned()]));

    let source = |rng: &mut Rng, tables: &[(String, Deps)]| match rng.below(4) {
        0 => from("raw.items"),
        1 => from("raw.other"),
        _ if !tables.is_empty() => tables[rng.below(tables.len())].clone(),
        _ => from("raw.items"),
    };
    // a function, as a statement, with the way to call it
    let function =
        |rng: &mut Rng, tables: &[(String, Deps)], functions: &[(String, Deps)], n: usize| {
            let name = match rng.below(6) {
                0 => "ds.upper".to_owned(),
                _ => format!("ds.f{n}"),
            };
            let earlier =
                (!functions.is_empty()).then(|| functions[rng.below(functions.len())].clone());
            let (body, deps) = match (rng.below(4), earlier) {
                (0, Some((call, deps))) => (format!("{}(x) + 1", spell(rng, dialect, &call)), deps),
                (1, _) => ("x * 2".to_owned(), Deps::new()),
                _ => {
                    let (table, deps) = source(rng, tables);
                    (format!("(select max(id) from {table})"), deps)
                }
            };
            // built-ins, which no file of the project defines
            let body = match rng.below(4) {
                0 => format!("pmod({body}, 2)"),
                1 => format!("format_number(xxhash64({body}), 0)"),
                _ => body,
            };
            let form = if opaque { rng.below(8) } else { 7 };
            let spelled = spell(rng, dialect, &name);
            let sql = match (dialect, form) {
                ("bigquery", _) => format!("create function {spelled}(x int64) as (({body}))"),
                (_, 0) => format!(
                    "create function {name}(x int) returns int language sql as $$ select {body} $$"
                ),
                (_, 1) => format!(
                    "create function {name}(x int) returns int language python as $$\nreturn x\n$$"
                ),
                _ => format!("create function {name}(x int) returns int return {body}"),
            };
            let deps = match sql.contains("language python") {
                true => Deps::new(),
                false => deps,
            };
            (sql, name, deps)
        };

    // the table functions of BigQuery, and what each depends on
    let mut table_functions: Vec<(String, Deps)> = Vec::new();

    for i in 0..3 + rng.below(6) {
        if dialect == "bigquery" && rng.one_in(4) {
            let (table, deps) = source(rng, &tables);
            let name = format!("ds.t{i}f");
            let spelled = spell(rng, dialect, &name);
            files.push((
                format!("fn/t{i}.sql"),
                format!("create table function {spelled}() as select id from {table}"),
                deps.clone(),
            ));
            table_functions.push((name, deps));
        }
        if rng.one_in(2) {
            let (sql, name, deps) = function(rng, &tables, &functions, functions.len() + 100 * i);
            // a second function of the name would make the calls of it mean either
            if !functions.iter().any(|(n, _)| *n == name) {
                files.push((format!("fn/f{i}.sql"), sql, deps.clone()));
                functions.push((name, deps));
            }
        }
        let style = rng.below(if doubtful { 6 } else { 4 });
        let own = match style {
            0 => format!("s{i}.t{i}"),
            3 => format!("t{i}"),
            _ => format!("s{i}.d_t{i}"),
        };
        let path = match style {
            0 => format!("x{i}/t{i}.sql"),
            1 => format!("l/s{i}/d/t{i}.sql"),
            3 => format!("t{i}.sql"),
            _ => format!("s{i}/d/t{i}.sql"),
        };
        let mut deps = Deps::new();
        let mut parts = Vec::new();
        for _ in 0..1 + rng.below(2) {
            if !functions.is_empty() && rng.one_in(3) {
                let (call, found) = &functions[rng.below(functions.len())];
                let call = spell(rng, dialect, call);
                parts.push(format!("select {call}(1) as id from raw.third"));
                deps.extend(found.clone());
            } else if !table_functions.is_empty() && rng.one_in(3) {
                let (call, found) = &table_functions[rng.below(table_functions.len())];
                let call = spell(rng, dialect, call);
                parts.push(format!("select id from {call}()"));
                deps.extend(found.clone());
            } else {
                let (table, found) = source(rng, &tables);
                // built-ins in a filter: as a column `id` they would be taken for the alias
                let filter = match rng.below(5) {
                    0 => " where xxhash64(id) > 0",
                    1 => " where pmod(id, 2) = 0",
                    _ => "",
                };
                parts.push(format!("select id from {table}{filter}"));
                deps.extend(found);
            }
        }
        // the own name: an incremental table, or (style 4) an external table of that name
        if style == 4 {
            parts.push(format!("select id from {own}"));
            deps.insert(own.clone());
        } else if doubtful && rng.one_in(3) {
            parts.push(format!("select id from {own}"));
        }
        let mut table_deps = deps.clone();
        let mut sql = parts.join(" union all ");
        if style == 0 {
            sql = format!("create view {own} as {sql}");
        }
        if rng.one_in(5) {
            let (made, name, found) = function(rng, &tables, &functions, 1000 + i);
            if !functions.iter().any(|(n, _)| *n == name) {
                sql = format!("{made}; {sql}");
                // the query of the file may call its own function
                if rng.one_in(2) {
                    let call = spell(rng, dialect, &name);
                    sql = format!("{sql} union all select {call}(1) as id from raw.third");
                    table_deps.extend(found.clone());
                }
                // the file breaks with its function, the table does not
                deps.extend(found.clone());
                functions.push((name, found));
            }
        }
        files.push((path, sql, deps));
        // a deeper path which gives the same name
        if style == 5 {
            files.push((
                format!("z/s{i}/d/t{i}.sql"),
                "select id from raw.third".to_owned(),
                Deps::new(),
            ));
        }
        tables.push(match style {
            4 => from(&own),
            _ => (own, table_deps),
        });
        // a table which a rename gives its name, where a path would give it too
        if doubtful && rng.one_in(4) {
            files.push((
                format!("r{i}/d/t.sql"),
                "select id from raw.third".to_owned(),
                Deps::new(),
            ));
            let moved = Deps::from(["raw.other".to_owned()]);
            files.push((
                format!("rename{i}.sql"),
                format!(
                    "create table t.tmp{i} as select id from raw.other; \
                     alter table t.tmp{i} rename to r{i}.d_t"
                ),
                moved.clone(),
            ));
            files.push((
                format!("reader{i}.sql"),
                format!("select id from r{i}.d_t"),
                moved,
            ));
        }
        if doubtful && rng.one_in(3) {
            let (name, _) = tables[rng.below(tables.len())].clone();
            files.push((
                format!("setup{i}.sql"),
                format!(
                    "create temporary table {name} as select id from raw.other; \
                     create table zz{i} as select id from {name}"
                ),
                Deps::from(["raw.other".to_owned()]),
            ));
        }
    }

    let mut sources: Deps = files.iter().flat_map(|f| f.2.clone()).collect();
    sources.insert("raw.items".to_owned());
    let consumers = sources
        .into_iter()
        .map(|source| {
            let by: Deps = files
                .iter()
                .filter(|f| f.2.contains(&source))
                .map(|f| f.0.clone())
                .collect();
            (source, by)
        })
        .collect();
    let files = files
        .into_iter()
        .map(|(path, sql, _)| (path, sql))
        .collect();
    (dialect, files, consumers)
}

#[test]
fn an_answer_which_misses_a_consumer_is_never_complete() {
    let projects: u64 = std::env::var("LINEAGE_PROJECTS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(300);
    let (mut answers, mut complete) = (0, 0);
    for seed in 1..=projects {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (dialect, files, consumers) = random_project(&mut rng);
        let dir = TempDir::new(&format!("ferrosql-lineage-random-{seed}"));
        for (path, sql) in &files {
            dir.write(path, sql);
        }
        let (graph, _) = ferrosql_lineage::analyze::analyze_with_dialect(&dir.0, dialect).unwrap();
        for (source, expected) in &consumers {
            for column in [None, Some("id")] {
                let found = graph.impact(source, column, 32);
                let (listed, sure) = match &found {
                    Some(impact) => (
                        impact
                            .affected_tables
                            .iter()
                            .filter_map(|t| t.file.clone())
                            .collect(),
                        impact.coverage.complete,
                    ),
                    None => (Deps::new(), graph.coverage().complete),
                };
                let missed: Vec<&String> = expected.difference(&listed).collect();
                assert!(
                    missed.is_empty() || !sure,
                    "seed {seed} ({dialect}): {source} {column:?} is complete without \
                     {missed:?}\n{files:#?}"
                );
                if !expected.is_empty() {
                    answers += 1;
                    complete += usize::from(sure);
                }
            }
        }
    }
    // the check means nothing if no answer is ever complete
    println!("{complete} of {answers} answers with a consumer are complete");
    assert!(complete * 6 > answers, "{complete} of {answers}");
}

#[test]
fn a_call_quoted_as_one_name_is_a_call() {
    for (function, call) in [
        (
            "create function ds.f() as (1 + (select max(id) from raw.items))",
            "select `my-proj.ds.f`() as x from raw.o",
        ),
        (
            "create function `my-proj.ds.f`() as (1 + (select max(id) from raw.items))",
            "select ds.f() as x from raw.o",
        ),
        (
            "create table function ds.f() as select id from raw.items",
            "select id from `my-proj.ds.f`()",
        ),
    ] {
        let dir = TempDir::new("ferrosql-lineage-quoted-call");
        dir.write("item.sql", "select id from raw.items");
        dir.write("f.sql", function);
        dir.write("c.sql", call);
        let (graph, _) =
            ferrosql_lineage::analyze::analyze_with_dialect(&dir.0, "bigquery").unwrap();
        assert!(has_or_admits(&graph, "c"), "{function}; {call}");
    }
}

#[test]
fn functions_which_call_built_ins_keep_the_project_complete() {
    let calls = [
        "pmod(x, 2)",
        "isnull(x)",
        "xxhash64(x)",
        "format_number(x, 2)",
        "nvl2(x, 1, 2)",
        "bit_count(x)",
        "try_divide(x, 2)",
        "width_bucket(x, 0, 9, 3)",
        "shiftright(x, 1)",
        "array_size(array(x))",
        "uuid()",
        "typeof(x)",
        "assert_true(x > 0)",
        "raise_error('no')",
        "parse_url(x, 'HOST')",
        "soundex(x)",
        "luhn_check(x)",
        "an_external_udf(x)",
        "(select sum(c) from explode(array(x)) as t(c))",
        "(select max(id) from range(10))",
    ];
    let dir = TempDir::new("ferrosql-lineage-builtins");
    dir.write("item.sql", "select id from raw.items");
    for (i, call) in calls.iter().enumerate() {
        dir.write(
            &format!("fn/f{i}.sql"),
            &format!("create function f{i}(x int) returns string return {call}"),
        );
    }
    let (graph, summary) = analyze(&dir.0).unwrap();
    assert_eq!(summary.errors, 0);
    assert!(graph.coverage().complete);
    assert!(
        graph
            .impact("raw.items", Some("id"), 8)
            .unwrap()
            .coverage
            .complete
    );
}

#[test]
fn the_entry_of_an_unread_file_says_why() {
    let (_dir, graph) = scan(
        "why",
        &[
            ("m.sql", "select id from raw.items"),
            (
                "py.sql",
                "create function p() returns int language python as $$\nreturn 1\n$$",
            ),
            ("up.sql", "create function u() returns int return p() + 1"),
            ("bad.sql", "select from where ("),
        ],
    );
    let found = graph.trace("raw.items", "id").unwrap().used_by_unknown;
    let reason = |table: &str| {
        found
            .iter()
            .find(|u| u.table == table)
            .map(|u| u.reason.clone())
            .unwrap_or_default()
    };
    assert!(reason("py").contains("string"), "{}", reason("py"));
    assert!(
        reason("up").contains("calls p in py.sql"),
        "{}",
        reason("up")
    );
    assert!(reason("bad").len() > "file could not be analyzed".len());
}

#[test]
fn a_rename_owns_the_name_it_gives() {
    let (_dir, graph) = scan(
        "rename-owns",
        &[
            ("a/b/name.sql", "select id from raw.x"),
            (
                "setup.sql",
                "create table t.tmp as select id from raw.y; alter table t.tmp rename to a.b_name",
            ),
            ("r.sql", "select id from a.b_name"),
        ],
    );
    assert_eq!(graph.coverage().ambiguous_names, 1);
    assert!(graph.sql_file("a.b_name").is_none());
}

/// The coverage of a folder with `item.sql` and one more file.
fn covered(dir: &TempDir, dialect: &str, sql: &str) -> bool {
    dir.write("item.sql", "select id from raw.items");
    dir.write("other.sql", sql);
    let (graph, _) = ferrosql_lineage::analyze::analyze_with_dialect(&dir.0, dialect).unwrap();
    graph.coverage().complete
}

#[test]
fn a_body_in_any_kind_of_string_is_not_read() {
    let dir = TempDir::new("ferrosql-lineage-string-bodies");
    for (dialect, body) in [
        ("postgres", "'select max(id) from raw.items'"),
        ("postgres", "E'select max(id) from raw.items'"),
        ("postgres", "e'select max(id) from raw.items'"),
        ("postgres", "U&'select max(id) from raw.items'"),
        ("postgres", "N'select max(id) from raw.items'"),
        ("postgres", "$$ select max(id) from raw.items $$"),
        ("postgres", "$q$ select max(id) from raw.items $q$"),
        ("postgres", "'select max(id) ' 'from raw.items'"),
        ("databricks", "r'select max(id) from raw.items'"),
        ("databricks", "X'73656c656374'"),
        ("databricks", "\"select max(id) from raw.items\""),
    ] {
        let sql = format!("create function f() returns int language sql as {body}");
        assert!(!covered(&dir, dialect, &sql), "{dialect}: {body}");
    }
    // a number is no string
    let number = "create function f() returns int return 1";
    assert!(covered(&dir, "databricks", number));
}

#[test]
fn what_runs_sql_from_a_string_makes_the_answer_incomplete() {
    let dir = TempDir::new("ferrosql-lineage-string-queries");
    let sql = "'select id from raw.items'";
    for (dialect, expr) in [
        ("postgres", format!("query_to_xml({sql}, true, true, '')")),
        (
            "postgres",
            format!("query_to_xmlschema({sql}, true, true, '')"),
        ),
        (
            "postgres",
            format!("query_to_xml_and_xmlschema({sql}, true, true, '')"),
        ),
        (
            "postgres",
            "cursor_to_xml('c', 1, true, true, '')".to_owned(),
        ),
        ("duckdb", format!("(select max(id) from query({sql}))")),
        (
            "duckdb",
            "(select max(id) from query_table('raw.items'))".to_owned(),
        ),
        (
            "databricks",
            "(select max(id) from identifier('raw.items'))".to_owned(),
        ),
    ] {
        let function = format!("create function f() returns int return {expr}");
        assert!(!covered(&dir, dialect, &function), "{dialect}: {function}");
    }
    for (dialect, query) in [
        (
            "databricks",
            "select id from identifier('raw.items')".to_owned(),
        ),
        (
            "databricks",
            "select * from table_changes('raw.items', 1)".to_owned(),
        ),
        (
            "duckdb",
            "select id from query_table('raw.items')".to_owned(),
        ),
        ("duckdb", format!("select id from query({sql})")),
        (
            "postgres",
            format!("select query_to_xml({sql}, true, true, '') as x"),
        ),
        (
            "duckdb",
            format!("create temp view v as from query({sql}); select 1 as a"),
        ),
    ] {
        assert!(!covered(&dir, dialect, &query), "{dialect}: {query}");
    }
}

/// Each column of the query `sql` with what it comes from, and `?` if that is not all of it. The
/// query reads `s (id, year, amount)` and `u (id, a, b, c, d)`.
fn columns_of(dir: &TempDir, dialect: &str, sql: &str) -> Vec<String> {
    dir.write("s.sql", "select id, year, amount from raw.s");
    dir.write("u.sql", "select id, a, b, c, d from raw.u");
    dir.write("p.sql", sql);
    let (graph, _) = ferrosql_lineage::analyze::analyze_with_dialect(&dir.0, dialect).unwrap();
    let found = graph.neighborhood("p", 0, 0).unwrap();
    let columns = found.tables[0].columns.iter().map(|column| {
        let sources = column.sources.iter();
        let mut sources: Vec<String> = sources
            .map(|s| format!("{}.{}", s.table, s.column))
            .collect();
        sources.sort();
        let unknown = if column.unresolved.is_empty() {
            ""
        } else {
            "?"
        };
        format!("{}:{}{unknown}", column.name, sources.join(","))
    });
    columns.collect()
}

#[test]
fn columns_go_through_pivot_and_unpivot() {
    let dir = TempDir::new("ferrosql-lineage-pivot-columns");
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "databricks",
            "select * from s pivot (sum(amount) for year in (2025 as y25, 2026))",
            &["id:s.id", "y25:s.amount,s.year", "2026:s.amount,s.year"],
        ),
        (
            "databricks",
            "select * from s pivot (sum(amount) as t, count(id) as n for year in (2025 as y25))",
            &["y25_t:s.amount,s.year", "y25_n:s.id,s.year"],
        ),
        (
            "databricks",
            "with c as (select id, year, amount as v from s) \
             select y25 as total, id from c pivot (max(v) for year in (2025 as y25))",
            &["total:s.amount,s.year", "id:s.id"],
        ),
        (
            "databricks",
            "select y25, id from (select id, year, amount from s) \
             pivot (sum(amount) for year in (2025 as y25))",
            &["y25:s.amount,s.year", "id:s.id"],
        ),
        (
            "databricks",
            "select * from s pivot (sum(amount) for (year, id) in ((2025, 1) as one))",
            &["one:s.amount,s.id,s.year"],
        ),
        (
            "databricks",
            "select * from s unpivot include nulls (v for k in (year, amount))",
            &["id:s.id", "k:", "v:s.amount,s.year"],
        ),
        (
            "databricks",
            "select * from u unpivot ((v1, v2) for k in ((a, b) as x, (c, d) as y))",
            &["id:u.id", "k:", "v1:u.a,u.c", "v2:u.b,u.d"],
        ),
        (
            "databricks",
            "select * from s pivot (sum(amount) for year in (2025 as y25)) \
             unpivot (v for k in (y25))",
            &["id:s.id", "k:", "v:s.amount,s.year"],
        ),
        (
            "duckdb",
            "PIVOT s ON year IN (2025) USING sum(amount) AS t GROUP BY id",
            &["id:s.id", "2025_t:s.amount,s.year"],
        ),
        // the values depend on the data
        (
            "duckdb",
            "PIVOT s ON year USING sum(amount)",
            &["id:s.id", "*:?"],
        ),
        (
            "duckdb",
            "create table p as pivot s on year in (2025) using sum(amount)",
            &["id:s.id", "2025:s.amount,s.year"],
        ),
        (
            "duckdb",
            "with x as (pivot s on year in (2025) using first(amount)) select id, \"2025\" from x",
            &["id:s.id", "2025:s.amount,s.year"],
        ),
        (
            "duckdb",
            "UNPIVOT u ON COLUMNS(* EXCLUDE (id)) INTO NAME k VALUE v",
            &["id:u.id", "k:", "v:u.a,u.b,u.c,u.d"],
        ),
        (
            "duckdb",
            "UNPIVOT u ON a, b INTO NAME k VALUE v",
            &["id:u.id", "c:u.c", "d:u.d", "k:", "v:u.a,u.b"],
        ),
        // a computed name which is also a column of the input: DuckDB's `a` is the input's
        (
            "duckdb",
            "select a, id from u pivot (sum(c) as s, max(d) for b in ('a', 'z'))",
            &["a:u.a", "id:u.id"],
        ),
        (
            "duckdb",
            "select a, id from u pivot (max(d) for b in ('a', 'z'))",
            &["a:?", "id:u.id"],
        ),
        // the new names are not excluded columns, and `c` is unpivoted
        (
            "duckdb",
            "select value, name, id from (select id, a as name, c as q from u) \
             unpivot (value for name in (columns(* exclude (id))))",
            &["value:u.a,u.c", "name:", "id:u.id"],
        ),
        // what `GROUP BY` names stays, also where it is aggregated
        (
            "duckdb",
            "PIVOT s ON year IN (2025) USING sum(amount) GROUP BY id, amount",
            &["id:s.id", "amount:s.amount", "2025:s.amount,s.year"],
        ),
        (
            "duckdb",
            "UNPIVOT u ON COLUMNS(* EXCLUDE (id, a, b))",
            &["id:u.id", "a:u.a", "b:u.b", "name:", "value:u.c,u.d"],
        ),
        // which columns an expression chooses is not known
        (
            "duckdb",
            "UNPIVOT u ON COLUMNS('^a$') INTO NAME k VALUE v",
            &["*:?"],
        ),
        (
            "duckdb",
            "select id, v from u unpivot (v for k in (columns('^a$')))",
            &["id:?", "v:?"],
        ),
        (
            "snowflake",
            "select * from s pivot (sum(amount) for year in (2025, 2026)) as p (id, a, b)",
            &["ID:s.ID", "A:s.AMOUNT,s.YEAR", "B:s.AMOUNT,s.YEAR"],
        ),
        (
            "bigquery",
            "select * from s pivot (sum(amount) as total for year in (2025, 2026 as b))",
            &[
                "id:s.id",
                "total_2025:s.amount,s.year",
                "total_b:s.amount,s.year",
            ],
        ),
        (
            "tsql",
            "select id, [2025] from s pivot (sum(amount) for year in ([2025], [2026])) as p",
            &["id:s.id", "2025:s.amount,s.year"],
        ),
    ];
    for (dialect, sql, expected) in cases {
        assert_eq!(
            columns_of(&dir, dialect, sql),
            *expected,
            "{dialect}: {sql}"
        );
    }
    // a source whose columns are not known gives nothing away which may be a value
    let sql = "select id, x from raw.nope pivot (sum(amount) for year in (select 1))";
    let found = columns_of(&dir, "duckdb", sql);
    assert!(found.iter().all(|c| c.ends_with('?')), "{found:?}");
}

/// A notebook with a code cell for each of `cells`.
fn notebook(cells: &[&str]) -> String {
    let cells: Vec<_> = cells
        .iter()
        .map(|source| {
            serde_json::json!({
                "cell_type": "code",
                "metadata": {},
                // what a cell printed is not read
                "outputs": [{"text": "spark.table(\"core.output_only\")"}],
                "source": source.split_inclusive('\n').collect::<Vec<_>>(),
            })
        })
        .collect();
    serde_json::json!({"cells": cells, "metadata": {}, "nbformat": 4}).to_string()
}

/// The notebooks `impact` of `table` lists, as `file#cell`, and why others may read it.
fn notebooks_of(
    graph: &ferrosql_lineage::analyze::LineageGraph,
    table: &str,
) -> (Vec<String>, Vec<String>) {
    let impact = graph.impact(table, None, 16).expect(table);
    let at = |file: &str, cell: Option<usize>| format!("{file}#{}", cell.unwrap_or(0));
    let mut used: Vec<String> = impact.used_by.iter().map(|u| at(&u.file, u.cell)).collect();
    used.sort();
    let mut unknown: Vec<String> = impact
        .used_by_unknown
        .iter()
        .map(|u| format!("{} {}", at(&u.file, u.cell), u.reason))
        .collect();
    unknown.sort();
    assert_eq!(impact.coverage.complete, unknown.is_empty(), "{table}");
    (used, unknown)
}

#[test]
fn a_notebook_is_a_consumer() {
    let cell = "spark.sql(\"select id from core.fact_a\")";
    let (_dir, graph) = scan(
        "notebook",
        &[
            ("gold/core/fact/a.sql", "select 1 as id"),
            ("gold/core/fact/n.ipynb", &notebook(&[cell])),
        ],
    );
    let (used, unknown) = notebooks_of(&graph, "core.fact_a");
    assert_eq!(used, ["gold/core/fact/n.ipynb#1"]);
    assert_eq!(unknown, [""; 0]);
    // which columns it reads is not followed
    let impact = graph.impact("core.fact_a", Some("id"), 16).unwrap();
    assert!(impact.used_by.is_empty() && !impact.coverage.complete);
    let found = &impact.used_by_unknown[0];
    assert_eq!(
        (found.file.as_str(), found.cell),
        ("gold/core/fact/n.ipynb", Some(1))
    );
}

#[test]
fn the_tables_a_notebook_reads_are_found() {
    let reads = [
        "spark.sql(\"select id from core.a\")",
        "spark.sql('''\nselect id\nfrom core.a\n''')",
        "df = spark.sql(\n    \"select id \"  # the columns\n    r\"from core.a\"\n)",
        "query = \"\"\"select id from core.a\"\"\"\nspark.sql(query)",
        "spark.table(\"core.a\").show()",
        "spark.read.table('core.a')",
        "spark.read.format(\"delta\").option(\"x\", f(1)).table('core.a')",
        "DeltaTable.forName(spark, \"core.a\")",
        "%sql\nselect id from core.a",
        "%%sql\nwith x as (select id from core.a) select * from x",
        "%sql select id from core.a",
        "%sql select id\nfrom core.a",
        "x = 1\n%sql select id from core.a",
        "rows = %sql select id from core.a",
        "%%sparksql\nselect id from core.a",
        "%%time\nspark.table(\"core.a\")",
        "spark.sql(sqlQuery=\"select id from `core`.`a`\")",
        "spark.sql(f\"select '{{}}' from core.a\")",
    ];
    for source in reads {
        let dir = TempDir::new("ferrosql-lineage-notebook-reads");
        dir.write("core.a.sql", "select 1 as id");
        dir.write("n.ipynb", &notebook(&[source]));
        let (graph, _) = analyze(&dir.0).unwrap();
        let found = notebooks_of(&graph, "core.a");
        assert_eq!(found, (vec!["n.ipynb#1".to_owned()], vec![]), "{source}");
    }
    let nothing = [
        "# spark.sql(query)",
        "text = \"spark.sql(query)\"\n'''\nspark.table(name)\n'''",
        "%md\nspark.table(name)",
        "%pip install sql",
        "spark.sql(\"select 1\")",
        "spark.createDataFrame(rows).write.format(\"delta\").save()",
    ];
    for source in nothing {
        let dir = TempDir::new("ferrosql-lineage-notebook-nothing");
        dir.write("core.a.sql", "select 1 as id");
        dir.write("n.ipynb", &notebook(&[source]));
        let (graph, _) = analyze(&dir.0).unwrap();
        let found = notebooks_of(&graph, "core.a");
        assert_eq!(found, (vec![], vec![]), "{source}");
    }
}

#[test]
fn what_a_notebook_builds_at_run_time_is_unknown() {
    let built = [
        "spark.sql(f\"select id from {table}\")",
        "spark.sql(\"select id from \" + table)",
        "spark.sql(\"select id from {}\".format(table))",
        "spark.sql(\"select id from {t}\", t=df)",
        "spark.sql(query)",
        "query = \"select 1\"\nif full:\n    query = \"select id from core.a\"\nspark.sql(query)",
        "def run(query):\n    spark.sql(query)\nquery = \"select 1\"",
        "spark.table(name)",
        "spark.read.table(f\"core.{name}\")",
        "run = spark.sql",
        "spark.sql(\"select id from ${table}\")",
        "%sql\nselect id from identifier(:name)",
        "%sql\nthis is not sql (",
        "%scala\nspark.table(name)",
        "%%configure\n{\"spark\": 1}",
        "spark.sql(\"select id from",
    ];
    for source in built {
        let dir = TempDir::new("ferrosql-lineage-notebook-built");
        dir.write("core.a.sql", "select 1 as id");
        dir.write("n.ipynb", &notebook(&["x = 1", source]));
        let (graph, _) = analyze(&dir.0).unwrap();
        let (used, unknown) = notebooks_of(&graph, "core.a");
        assert_eq!(used, [""; 0], "{source}");
        assert!(!unknown.is_empty(), "{source}");
        assert!(
            unknown.iter().all(|u| u.starts_with("n.ipynb#2 ")),
            "{source}: {unknown:?}"
        );
        assert!(!graph.coverage().complete, "{source}");
    }
}

#[test]
fn a_notebook_which_cannot_be_read_is_named() {
    let dir = TempDir::new("ferrosql-lineage-notebook-broken");
    dir.write("core.a.sql", "select 1 as id");
    dir.write("broken.ipynb", "{\"cells\": [");
    dir.write("deep.ipynb", &"[".repeat(100_000));
    dir.write("old.ipynb", "{\"worksheets\": []}");
    // the code is over the limit, not only the file
    dir.write("big.ipynb", &notebook(&[&"#".repeat(2 << 20)]));
    let (graph, _) = analyze(&dir.0).unwrap();
    let coverage = graph.coverage();
    assert_eq!(
        (coverage.notebooks_not_read, coverage.notebooks_unresolved),
        (4, 0)
    );
    let summary = graph.codebase_summary();
    let named: Vec<&str> = summary
        .notebook_gaps
        .iter()
        .map(|g| g.file.as_str())
        .collect();
    assert_eq!(
        named,
        ["big.ipynb", "broken.ipynb", "deep.ipynb", "old.ipynb"]
    );
    assert!(
        summary
            .notebook_gaps
            .iter()
            .all(|g| g.reason.starts_with("the notebook is not read"))
    );
    assert_eq!(notebooks_of(&graph, "core.a").1.len(), 4);
}

#[test]
fn a_notebook_reads_downstream_and_unlinked_tables() {
    let (_dir, graph) = scan(
        "notebook-down",
        &[
            ("core.a.sql", "select 1 as id"),
            ("core.b.sql", "select id from core.a"),
            (
                "n.ipynb",
                &notebook(&["spark.table('core.b')", "%sql\nuse core;\nselect * from a"]),
            ),
            ("m.ipynb", &notebook(&["spark.table('raw.only_here')"])),
        ],
    );
    let (used, unknown) = notebooks_of(&graph, "core.a");
    assert_eq!(used, ["n.ipynb#1"]);
    assert_eq!(
        unknown,
        ["n.ipynb#2 a notebook reads a, which may be this table"]
    );
    assert_eq!(notebooks_of(&graph, "raw.only_here").0, ["m.ipynb#1"]);
}

/// The tables the one notebook with `source` reads, and whether it has a gap.
fn read_of(source: &str) -> (Vec<String>, bool) {
    // each test has its own folder
    let test = std::thread::current().name().unwrap_or_default().to_owned();
    let dir = TempDir::new(&format!("ferrosql-lineage-{test}"));
    dir.write("core.a.sql", "select 1 as id");
    dir.write("core.b.sql", "select 1 as id");
    dir.write("n.ipynb", &notebook(&[source]));
    let (graph, _) = analyze(&dir.0).unwrap();
    let tables = ["core.a", "core.b"]
        .into_iter()
        .filter(|table| !notebooks_of(&graph, table).0.is_empty())
        .map(str::to_owned);
    (tables.collect(), graph.coverage().notebook_gaps > 0)
}

#[test]
fn every_mention_of_spark_is_resolved_or_a_gap() {
    // read, and nothing left
    let resolved: &[(&str, &[&str])] = &[
        // Databricks reads the whole cell as SQL
        ("%sql SELECT 1\nFROM core.a -- spark.", &["core.a"]),
        ("spark \\\n    .table(\"core.a\")", &["core.a"]),
        ("%time spark.table(\"core.a\")", &["core.a"]),
        (
            "%timeit -n 1 spark.sql('select id from core.a')",
            &["core.a"],
        ),
        ("x = 1\n%time df = spark.table(\"core.a\")", &["core.a"]),
        ("t = \"core.a\"\nprint(t)\nspark.table(t)", &["core.a"]),
        (
            "spark = SparkSession.builder.getOrCreate()\nspark.conf.set('a', 1)",
            &[],
        ),
        (
            "from delta.tables import DeltaTable\nfrom databricks.sdk.runtime import spark",
            &[],
        ),
    ];
    let mut wrong = Vec::new();
    for (source, tables) in resolved {
        let expected: Vec<String> = tables.iter().map(|t| (*t).to_owned()).collect();
        let found = read_of(source);
        if found != (expected, false) {
            wrong.push(format!("{source:?}: {found:?}"));
        }
    }
    let unresolved = [
        "t = \"core.a\"\n(t) = \"core.b\"\nspark.table(t)",
        "t = \"core.a\"\n[t] = ['core.b']\nspark.table(t)",
        "t = \"core.a\"\n(t, u) = pair\nspark.table(t)",
        "t = \"core.a\"\nif (t := other()):\n    pass\nspark.table(t)",
        "t = \"core.a\"\nwith open(p) as (t):\n    spark.table(t)",
        "t = \"core.a\"\n%run ./config\nspark.table(t)",
        "t = \"core.a\"\nmatch x:\n    case Point(t):\n        spark.table(t)",
        "x = f\"{spark.table('core.a').count()}\"",
        "s = spark\ns.table('core.a')",
        "sql('select id from core.a')",
        "run(spark)",
        "other.sql(query)",
        "db.table('core.a')",
        "dlt.read('a')",
        "DeltaTable.forPath(spark, path)",
        "df.write.saveAsTable(\"core.b\")",
        "spark.read.parquet(path)",
        "spark.read.load(path)",
        "exec(code)",
        "from pyspark.sql import SparkSession as spark",
        "from dlt import read\nread('a')",
        "import dlt as d\nd.read('a')",
        "from databricks.sdk.runtime import sql as q\nq('select * from core.a')",
        "getattr(spark, 'sql')(q)",
    ];
    for source in unresolved {
        if !read_of(source).1 {
            wrong.push(format!("{source:?}: no gap"));
        }
    }
    assert_eq!(wrong, [""; 0]);
}

#[test]
fn a_notebook_with_large_outputs_is_read() {
    let dir = TempDir::new("ferrosql-lineage-notebook-outputs");
    dir.write("core.a.sql", "select 1 as id");
    let chart = "A".repeat(3 << 20);
    let cell = serde_json::json!({"cell_type": "code", "source": "spark.table('core.a')",
        "outputs": [{"data": {"image/png": chart}}]});
    dir.write(
        "n.ipynb",
        &serde_json::json!({"cells": [cell], "metadata": {}}).to_string(),
    );
    let (graph, _) = analyze(&dir.0).unwrap();
    assert_eq!(
        notebooks_of(&graph, "core.a"),
        (vec!["n.ipynb#1".to_owned()], vec![])
    );
}

#[test]
fn what_a_notebook_may_read_is_unknown_for_a_column_too() {
    let cell = "spark.sql(f\"select id from {table}\")";
    let (_dir, graph) = scan(
        "notebook-column",
        &[
            ("core.a.sql", "select 1 as id"),
            ("core.b.sql", "select id from core.a"),
            ("core.c.sql", "select id from core.b"),
            ("n.ipynb", &notebook(&[cell])),
        ],
    );
    for column in [None, Some("id")] {
        let impact = graph.impact("core.a", column, 16).unwrap();
        let named = impact
            .used_by_unknown
            .iter()
            .filter(|u| u.file == "n.ipynb");
        assert_eq!(named.count(), 1, "{column:?}");
    }
}

#[test]
fn what_follows_a_string_or_a_magic_is_not_lost() {
    for source in [
        "prefix = f\"{s.split('{')[0]}\"\ndf = spark.table(\"core.a\")",
        "df = spark.read \\\n    .format(\"delta\") \\\n    .table(\"core.a\")",
        "%sql SELECT *\nFROM core.a",
    ] {
        assert_eq!(
            read_of(source),
            (vec!["core.a".to_owned()], false),
            "{source}"
        );
    }
    // SQL as a whole, so what does not parse is a gap
    let (_, gap) = read_of("%sql SELECT 1;\nSELECT * FROM core.a\n((");
    assert!(gap);
}

#[test]
fn a_hostile_notebook_takes_linear_time() {
    // repeated commands, and calls which are never closed
    for (head, part) in [("%sql\n", "FOO;"), ("", "spark.read.x(")] {
        let time = |n: usize| {
            let cell = format!("{head}{}", part.repeat(n));
            let started = std::time::Instant::now();
            scan("notebook-linear", &[("n.ipynb", &notebook(&[&cell]))]);
            started.elapsed()
        };
        let (small, big) = (time(10_000), time(60_000));
        assert!(
            big < small * 18 + std::time::Duration::from_secs(2),
            "{part}: {small:?} {big:?}"
        );
    }
}

#[test]
fn a_long_markdown_cell_does_not_hide_the_code() {
    let cells = serde_json::json!({"cells": [
        {"cell_type": "markdown", "source": ["x".repeat(2 << 20)]},
        {"cell_type": "code", "source": "spark.table('core.a')"},
    ]});
    let (_dir, graph) = scan(
        "notebook-markdown",
        &[
            ("core.a.sql", "select 1 as id"),
            ("n.ipynb", &cells.to_string()),
        ],
    );
    assert_eq!(graph.coverage().notebook_gaps, 0);
    assert_eq!(notebooks_of(&graph, "core.a").0, ["n.ipynb#2"]);
}

#[test]
fn a_pivot_of_many_lists_of_values_is_not_expanded() {
    // 2^30 names
    let dir = TempDir::new("ferrosql-lineage-pivot-product");
    let fields: Vec<String> = (0..30).map(|i| format!("c{i} IN (0, 1)")).collect();
    for sql in [
        format!("select * from s pivot (sum(v) for {})", fields.join(" ")),
        format!("PIVOT s ON {} USING sum(v)", fields.join(", ")),
    ] {
        let found = columns_of(&dir, "duckdb", &sql);
        assert_eq!(found.last().map(String::as_str), Some("*:?"), "{found:?}");
    }
}

#[test]
fn parse_errors_strip_ansi_escape_codes() {
    let (_dir, graph) = scan(
        "strip-ansi",
        &[(
            "docs/bad.sql",
            "SELECT list_filter([1, 2], lambda x: x > 1) FROM raw.items",
        )],
    );
    let table = graph
        .summaries()
        .into_iter()
        .find(|t| t.id == "bad")
        .unwrap();
    let err = table.error.unwrap();
    assert!(
        !err.contains('\x1b'),
        "ANSI leaked into table error: {err:?}"
    );
    let summary = graph.codebase_summary();
    assert_eq!(summary.errors, 1);
    assert!(
        !summary.error_tables[0].error.contains('\x1b'),
        "ANSI leaked into summary error: {:?}",
        summary.error_tables[0].error
    );
}

#[test]
fn table_reading_udf_taints_only_calling_columns() {
    let (_dir, graph) = scan(
        "udf-scoped-taint",
        &[
            (
                "udfs/get_pg.sql",
                "CREATE FUNCTION analytics.get_pg(id INT) RETURNS INT \
                 RETURN (SELECT MAX(product_group_id) FROM core.dim_article)",
            ),
            (
                "core/fact_sales.sql",
                "CREATE VIEW core.fact_sales AS \
                 SELECT fact.order_id, analytics.get_pg(fact.article_id) AS pg_id \
                 FROM transf.fact_sales fact",
            ),
            (
                "marts/sales_summary.sql",
                "CREATE VIEW marts.sales_summary AS \
                 SELECT order_id, pg_id FROM core.fact_sales",
            ),
            (
                "core/filtered_sales.sql",
                "CREATE VIEW core.filtered_sales AS \
                 SELECT order_id, amount FROM transf.fact_sales \
                 WHERE analytics.get_pg(article_id) = 1",
            ),
            (
                "core/cte_sales.sql",
                "CREATE VIEW core.cte_sales AS \
                 WITH enriched AS ( \
                   SELECT order_id, analytics.get_pg(article_id) AS pg_id FROM transf.fact_sales \
                 ) \
                 SELECT order_id, pg_id FROM enriched",
            ),
        ],
    );
    let trace_clean = graph.trace("core.fact_sales", "order_id").unwrap();
    assert!(
        trace_clean.steps[0].unresolved.is_empty(),
        "clean column should stay resolved: {:?}",
        trace_clean.steps[0].unresolved
    );
    let trace_down_clean = graph.trace("marts.sales_summary", "order_id").unwrap();
    assert!(
        trace_down_clean.steps[0].unresolved.is_empty(),
        "downstream clean column should stay resolved: {:?}",
        trace_down_clean.steps[0].unresolved
    );
    let trace_tainted = graph.trace("core.fact_sales", "pg_id").unwrap();
    assert!(
        trace_tainted.steps[0]
            .unresolved
            .iter()
            .any(|u| u.contains("calls a function of")),
        "calling column should be tainted: {:?}",
        trace_tainted.steps[0].unresolved
    );
    let trace_down_tainted = graph.trace("marts.sales_summary", "pg_id").unwrap();
    assert!(
        !trace_down_tainted.steps[0].unresolved.is_empty(),
        "downstream consumer of tainted column should stay unresolved"
    );
    for col in ["order_id", "amount"] {
        let t = graph.trace("core.filtered_sales", col).unwrap();
        assert!(
            t.steps[0]
                .unresolved
                .iter()
                .any(|u| u.contains("calls a function of")),
            "WHERE UDF call should taint {col}: {:?}",
            t.steps[0].unresolved
        );
    }
    let cte_clean = graph.trace("core.cte_sales", "order_id").unwrap();
    assert!(
        cte_clean.steps[0].unresolved.is_empty(),
        "CTE clean column should stay resolved: {:?}",
        cte_clean.steps[0].unresolved
    );
    let cte_tainted = graph.trace("core.cte_sales", "pg_id").unwrap();
    assert!(
        cte_tainted.steps[0]
            .unresolved
            .iter()
            .any(|u| u.contains("calls a function of")),
        "CTE tainted column should stay unresolved: {:?}",
        cte_tainted.steps[0].unresolved
    );
}

#[test]
fn extra_columns_from_meta_allow_framework_columns_in_check_and_lineage() {
    let (_dir, graph) = scan(
        "extra-columns",
        &[
            (
                "lineage.meta.toml",
                "[_columns]\n\"transf.scd2_*\" = [\"__is_current\", \"__valid_from\"]\n",
            ),
            (
                "transf/scd2_article.sql",
                "CREATE VIEW transf.scd2_article AS SELECT id, name FROM raw.article",
            ),
            (
                "marts/active_article.sql",
                "CREATE VIEW marts.active_article AS \
                 SELECT id, name, __is_current FROM transf.scd2_article WHERE __is_current = true",
            ),
        ],
    );
    let dialect = ferrosql::dialects::Dialect::get_or_raise("databricks").unwrap();
    let ok = graph.check_sql(
        "SELECT id, __is_current, __valid_from FROM transf.scd2_article WHERE __is_current = true",
        &dialect,
    );
    assert!(ok.is_empty(), "unexpected diagnostics: {ok:?}");
    let bad = graph.check_sql("SELECT __nope FROM transf.scd2_article", &dialect);
    assert_eq!(bad.len(), 1, "expected unknown_column for __nope: {bad:?}");
    assert_eq!(bad[0].kind.as_str(), "unknown_column");

    let trace = graph.trace("marts.active_article", "__is_current").unwrap();
    assert!(
        trace.steps[0].unresolved.is_empty(),
        "extra column lineage should resolve cleanly: {:?}",
        trace.steps[0].unresolved
    );
}

#[test]
fn empty_and_comment_only_sql_files_do_not_count_as_parse_errors() {
    let (_dir, graph) = scan(
        "empty-sql",
        &[
            ("a/empty.sql", ""),
            ("a/whitespace.sql", "   \n\t\n  "),
            ("a/comments.sql", "-- just a comment\n/* block */\n;\n"),
            ("a/real.sql", "CREATE VIEW marts.real AS SELECT 1 AS id"),
        ],
    );
    let summary = graph.codebase_summary();
    assert_eq!(summary.errors, 0);
    assert_eq!(summary.coverage.parse_errors, 0);
    assert!(summary.coverage.complete);
    assert_eq!(summary.tables, 1);
    assert_eq!(graph.summaries()[0].id, "marts.real");
}

#[test]
fn notebook_parameterized_sql_and_is_delta_table() {
    let nb = notebook(&[
        "retrieval_df = spark.sql(\"\"\"\n\
         SELECT c.id FROM core.dim_customer c\n\
         WHERE c.id = {debug_customer_id}\n\
         \"\"\", debug_customer_id=debug_customer_id or \"0\")",
        "spark.sql(\"SELECT c.id FROM core.dim_customer c JOIN {df} ON c.id = {df}.id\", df=other)",
        "if DeltaTable.isDeltaTable(spark, table_uri):\n    pass",
    ]);
    let (_dir, graph) = scan(
        "notebook-params",
        &[
            (
                "core/dim_customer.sql",
                "CREATE VIEW core.dim_customer AS SELECT 1 AS id",
            ),
            ("nb.ipynb", &nb),
        ],
    );
    let (used, _) = notebooks_of(&graph, "core.dim_customer");
    assert!(used.contains(&"nb.ipynb#1".to_owned()), "{used:?}");
    assert!(used.contains(&"nb.ipynb#2".to_owned()), "{used:?}");
    let gaps = graph.notebook_gaps();
    assert_eq!(
        gaps.len(),
        1,
        "expected only the {{df}} placeholder gap: {gaps:?}"
    );
    assert_eq!(gaps[0].cell, Some(2));
    assert!(gaps[0].reason.contains("placeholder"), "{gaps:?}");

    // Pure parameterized query + isDeltaTable has zero gaps.
    let clean_nb = notebook(&[
        "retrieval_df = spark.sql(\"\"\"\n\
         SELECT c.id FROM core.dim_customer c\n\
         WHERE c.id = {debug_customer_id}\n\
         \"\"\", debug_customer_id=debug_customer_id or \"0\")",
        "if DeltaTable.isDeltaTable(spark, table_uri):\n    pass",
    ]);
    let (_dir2, clean_graph) = scan(
        "notebook-params-clean",
        &[
            (
                "core/dim_customer.sql",
                "CREATE VIEW core.dim_customer AS SELECT 1 AS id",
            ),
            ("clean.ipynb", &clean_nb),
        ],
    );
    assert_eq!(clean_graph.coverage().notebook_gaps, 0);
    assert!(clean_graph.coverage().complete);

    // Non-read DeltaTable.forPath still emits a gap, but only once per line (not twice).
    let dedup_nb = notebook(&["if DeltaTable.forPath(spark, table_uri):\n    pass"]);
    let (_dir3, dedup_graph) = scan(
        "notebook-dedup-line",
        &[
            ("core/a.sql", "CREATE VIEW core.a AS SELECT 1 AS id"),
            ("dedup.ipynb", &dedup_nb),
        ],
    );
    assert_eq!(
        dedup_graph.notebook_gaps().len(),
        1,
        "expected 1 deduplicated gap per line: {:?}",
        dedup_graph.notebook_gaps()
    );
}

#[test]
fn unqualified_view_does_not_match_qualified_or_system_tables() {
    let (_dir, graph) = scan(
        "write-gaps-system-table-56",
        &[
            (
                "gold/transf/dim/supplier_catalog_relations.sql",
                "CREATE VIEW tables AS SELECT 1 AS id",
            ),
            (
                "gold/meta/all_tables.sql",
                "CREATE VIEW core.all_tables AS SELECT table_name FROM information_schema.tables",
            ),
            (
                "gold/orders.sql",
                "CREATE VIEW orders AS SELECT id FROM raw.orders",
            ),
        ],
    );
    let summary = graph.codebase_summary();
    assert!(
        summary.write_gaps.is_empty(),
        "unexpected write_gaps count: {}",
        summary.write_gaps.len()
    );
    let info_impact = graph
        .impact("information_schema.tables", None, 4)
        .expect("information_schema.tables exists");
    assert!(
        info_impact.used_by_unknown.is_empty(),
        "unexpected used_by_unknown on information_schema.tables"
    );
    let view_impact = graph.impact("tables", None, 4).expect("tables exists");
    assert!(
        view_impact.used_by_unknown.is_empty(),
        "unexpected used_by_unknown on tables"
    );
}

#[test]
fn notebook_scanner_ignores_sql_column_inside_spark_sql_string() {
    let clean_nb = notebook(&["df = spark.sql(\"\"\"select\n\
             fields.body as body,\n\
             fields.sql as sql,\n\
             fields.id\n\
         from raw.mail_templates\n\
         where `__is_current`\n\
         \"\"\")"]);
    let (_dir, graph) = scan(
        "notebook-sql-column-63",
        &[
            (
                "core/templates.sql",
                "CREATE VIEW core.templates AS SELECT id FROM raw.mail_templates",
            ),
            ("templates.ipynb", &clean_nb),
        ],
    );
    assert!(
        graph.notebook_gaps().is_empty(),
        "unexpected notebook_gaps: {:?}",
        graph.notebook_gaps()
    );
    assert!(graph.coverage().complete);

    let dynamic_nb = notebook(&["df = spark.sql(f\"SELECT fields.sql as sql FROM {tbl}\")"]);
    let (_dir2, dyn_graph) = scan(
        "notebook-sql-column-63-dynamic",
        &[("dyn.ipynb", &dynamic_nb)],
    );
    assert!(
        !dyn_graph.notebook_gaps().is_empty(),
        "expected gap for dynamic f-string spark.sql"
    );
}
