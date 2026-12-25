//! `partial_lineage`: what resolves, what is marked unresolved, and that nothing is guessed.

use ferrosql_core::dialects::Dialect;
use ferrosql_core::parser::ParserOptions;
use ferrosql_core::partial_lineage::{
    PartialLineage, TableSchema, Unresolved, partial_lineage, partial_lineage_of,
};

/// A table and its columns; a name starting with `~` marks an incomplete list.
type Tables<'a> = &'a [(&'a str, &'a [&'a str])];

fn run_with(sql: &str, tables: Tables<'_>) -> PartialLineage {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    partial_lineage(sql, &dialect, |_, _, name| {
        let (table, columns) = tables
            .iter()
            .find(|(table, _)| table.trim_start_matches('~') == name)?;
        Some(TableSchema {
            columns: columns.iter().map(|&c| (c.to_owned(), None)).collect(),
            complete: !table.starts_with('~'),
        })
    })
    .unwrap()
}

/// `name: source, source ! reason` per output column.
fn show(found: &PartialLineage) -> Vec<String> {
    found
        .columns
        .iter()
        .map(|column| {
            let sources: Vec<String> = column.sources.iter().map(ToString::to_string).collect();
            let mut line = format!("{}: {}", column.name, sources.join(", "));
            for gap in &column.unresolved {
                line += &format!(" ! {gap}");
            }
            line
        })
        .collect()
}

#[track_caller]
fn check(sql: &str, expected: &[&str]) {
    assert_eq!(show(&run_with(sql, &[])), expected, "{sql}");
}

#[test]
fn lateral_column_alias_is_not_guessed() {
    check(
        "SELECT __key AS id, id AS number FROM s.t",
        &[
            "id: s.t.__key",
            "number:  ! 'id' is a projection alias or a column of s.t",
        ],
    );
    let found = run_with(
        "SELECT __key AS id, id AS number FROM s.t",
        &[("t", &["__key"])],
    );
    assert_eq!(show(&found), ["id: s.t.__key", "number: s.t.__key"]);
    let sql = "SELECT __key AS id, id AS number FROM s.t";
    let found = run_with(sql, &[("t", &["__key", "id"])]);
    assert_eq!(show(&found), ["id: s.t.__key", "number: s.t.id"]);
    check("SELECT a AS a, a AS b FROM s.t", &["a: s.t.a", "b: s.t.a"]);
}

#[test]
fn lateral_view_and_generators() {
    check(
        "SELECT upper(item) AS i FROM s.t LATERAL VIEW explode(items) e AS item",
        &["i: s.t.items"],
    );
    check(
        "SELECT posexplode(items) AS (pos, item) FROM s.t",
        &["pos: s.t.items", "item: s.t.items"],
    );
    check(
        "SELECT c.name AS n, e.item, k FROM s.t LATERAL VIEW explode(items) e AS item \
         LATERAL VIEW explode(item.children) f AS c",
        &["n: s.t.items", "item: s.t.items", "k: s.t.k"],
    );
    check(
        "SELECT x.col AS c FROM s.t LATERAL VIEW explode(a) x",
        &["c: s.t.a"],
    );
    check("SELECT v.a FROM (VALUES (1)) AS v(a)", &["a: "]);
}

#[test]
fn joins_mix_resolved_and_unresolved() {
    check(
        "SELECT a.x, y, concat(b.z, w) AS c, count(*) AS n FROM s.a JOIN s.b ON a.k = b.k",
        &[
            "x: s.a.x",
            "y:  ! column 'y' is ambiguous between s.a, s.b",
            "c: s.b.z ! column 'w' is ambiguous between s.a, s.b",
            "n: ",
        ],
    );
    check("SELECT k FROM s.a JOIN s.b USING (k)", &["k: s.a.k, s.b.k"]);
    check("SELECT s.a.x FROM s.a", &["x: s.a.x"]);
    check(
        "SELECT x FROM s.a LEFT SEMI JOIN s.b ON a.k = b.k",
        &["x: s.a.x"],
    );
    let found = run_with("SELECT x, y FROM s.a JOIN s.b ON 1 = 1", &[("a", &["x"])]);
    assert_eq!(show(&found), ["x: s.a.x", "y: s.b.y"]);
}

#[test]
fn ctes_and_subqueries() {
    check(
        "WITH c AS (SELECT p AS q, r FROM s.t), d AS (SELECT * FROM c) SELECT q, r AS r2 FROM d",
        &["q: s.t.p", "r2: s.t.r"],
    );
    check(
        "WITH c(m, n) AS (SELECT p, r FROM s.t) SELECT n FROM c",
        &["n: s.t.r"],
    );
    check(
        "SELECT v, w FROM (SELECT * FROM s.t) AS d",
        &["v: s.t.v", "w: s.t.w"],
    );
    check(
        "SELECT d.v, d.nope FROM (SELECT a AS v FROM s.t) AS d",
        &["v: s.t.a", "nope:  ! no source has the column 'nope'"],
    );
    check(
        "SELECT (SELECT max(u.v) FROM s.u WHERE u.k = t.k) AS m, \
         (SELECT max(v) FROM s.u) AS n FROM s.t",
        &["m: s.u.v", "n:  ! column 'v' is ambiguous between s.u, s.t"],
    );
    check("SELECT (SELECT max(v) FROM s.u) AS n", &["n: s.u.v"]);
}

#[test]
fn struct_fields() {
    check(
        "SELECT payload.id, t.payload.a.b.c.d AS deep FROM s.t",
        &["id: s.t.payload.id", "deep: s.t.payload.a.b.c.d"],
    );
    check(
        "SELECT d.p.x FROM (SELECT payload AS p FROM s.t) AS d",
        &["x: s.t.payload.x"],
    );
}

#[test]
fn unions() {
    check(
        "SELECT a AS x, b FROM s.t UNION ALL SELECT c, d FROM s.u",
        &["x: s.t.a, s.u.c", "b: s.t.b, s.u.d"],
    );
    check(
        "SELECT * FROM s.t UNION ALL SELECT * FROM s.u",
        &["*: s.t.*, s.u.* ! all columns of table s.t ! all columns of table s.u"],
    );
    let found = run_with("SELECT a FROM s.t UNION ALL SELECT * FROM s.u", &[]);
    assert_eq!(found.columns[0].sources[0].to_string(), "s.t.a");
    assert!(!found.columns[0].is_complete());
}

#[test]
fn stars() {
    check(
        "SELECT * FROM s.t",
        &["*: s.t.* ! all columns of table s.t"],
    );
    check(
        "SELECT a.*, b.y FROM s.a JOIN s.b ON 1 = 1",
        &["*: s.a.* ! all columns of table s.a", "y: s.b.y"],
    );
    check(
        "SELECT *, 1 AS one FROM (SELECT p, q FROM s.t) AS d",
        &["p: s.t.p", "q: s.t.q", "one: "],
    );
    check(
        "SELECT struct(*) AS v FROM s.t",
        &["v: s.t.* ! all columns of table s.t"],
    );
    let found = run_with("SELECT * EXCEPT (q) FROM s.t", &[("t", &["p", "q"])]);
    assert_eq!(show(&found), ["p: s.t.p"]);
}

#[test]
fn statements() {
    check(
        "CREATE OR REPLACE VIEW s.v (one, two) AS SELECT a, b FROM s.t",
        &["one: s.t.a", "two: s.t.b"],
    );
    check("CREATE TABLE s.n AS SELECT a FROM s.t", &["a: s.t.a"]);
    check(
        "WITH c AS (SELECT a FROM s.t) INSERT INTO s.n SELECT a FROM c",
        &["a: s.t.a"],
    );
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    for sql in ["DROP TABLE s.t", "SELECT ("] {
        assert!(partial_lineage(sql, &dialect, |_, _, _| None).is_err());
    }
}

#[test]
fn graph_is_walkable() {
    let found = run_with("WITH c AS (SELECT p FROM s.t) SELECT p FROM c", &[]);
    let names: Vec<&str> = found
        .graph
        .walk(found.columns[0].node)
        .into_iter()
        .map(|node| found.graph.nodes[node].name.as_str())
        .collect();
    assert_eq!(names, ["p", "c.p", "t.p"]);
}

#[test]
fn hard_constructs_do_not_fail_the_call() {
    for sql in [
        "SELECT * FROM s.t PIVOT (sum(v) FOR k IN ('a'))",
        "SELECT a FROM s.t AS x(a, b)",
        "SELECT * FROM range(10)",
        "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r) SELECT n FROM r",
        "SELECT a FROM s.t, s.t",
        "SELECT a FROM s.t UNION ALL BY NAME SELECT a FROM s.u",
        "SELECT * REPLACE (1 AS a) FROM s.t",
        "SELECT a FROM s.t WHERE EXISTS (SELECT 1 FROM s.u)",
        "SELECT x.a FROM s.t, LATERAL (SELECT t.k AS a) AS x",
        "SELECT transform(arr, i -> i + off) AS z FROM s.t",
        "SELECT a + 1 AS b FROM s.t WHERE b > 1",
    ] {
        let found = run_with(sql, &[]);
        eprintln!("{sql}\n  {:?}", show(&found));
    }
}

#[test]
fn incomplete_and_complete_schemas() {
    let sql = "SELECT * FROM s.t";
    let found = run_with(sql, &[("t", &["P", "q"])]);
    assert_eq!(show(&found), ["p: s.t.p", "q: s.t.q"]);
    let found = run_with(sql, &[("~t", &["p"])]);
    assert_eq!(show(&found), ["*: s.t.* ! all columns of table s.t"]);

    let sql = "SELECT p, z, t.z AS tz FROM s.t JOIN s.u ON 1 = 1";
    let found = run_with(sql, &[("~t", &["p"]), ("u", &["q"])]);
    assert_eq!(show(&found), ["p: s.t.p", "z: s.t.z", "tz: s.t.z"]);
    let found = run_with(sql, &[("~t", &["p"]), ("~u", &["q"])]);
    assert_eq!(found.columns[1].unresolved.len(), 1);
}

#[test]
fn lookup_is_asked_once_per_table_of_the_query() {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let mut asked = Vec::new();
    let sql =
        "WITH c AS (SELECT a FROM Cat.S.T) SELECT c.a, d.a, b FROM c JOIN c AS d JOIN cat.s.t";
    partial_lineage(sql, &dialect, |catalog, db, table| {
        asked.push(format!("{catalog:?} {db:?} {table}"));
        None
    })
    .unwrap();
    assert_eq!(asked, [r#"Some("cat") Some("s") t"#]);
}

#[test]
fn full_struct_path() {
    check("SELECT t.info.level FROM s.t", &["level: s.t.info.level"]);
    check(
        "SELECT info.level AS a, a.b AS c FROM s.t",
        &[
            "a: s.t.info.level",
            "c:  ! 'a' is a projection alias or a column of s.t",
        ],
    );
}

#[test]
fn hostile_input_is_an_error_not_a_crash() {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let run = |sql: &str| partial_lineage(sql, &dialect, |_, _, _| None).map(|r| r.columns.len());
    let deep = |open: &str, close: &str, n: usize| {
        format!("SELECT {}a{} FROM s.t", open.repeat(n), close.repeat(n))
    };
    for sql in [
        deep("(", ")", 100_000),
        deep("f(", ")", 50_000),
        deep("", " + a", 50_000),
        deep("(SELECT ", ")", 20_000),
        format!(
            "SELECT a FROM s.t{}",
            " UNION ALL SELECT a FROM s.t".repeat(20_000)
        ),
        " ".repeat(2 << 20),
    ] {
        assert!(run(&sql).is_err(), "{}", &sql[..60]);
    }
    for sql in [
        deep("(", ")", 300),
        deep("f(", ")", 300),
        deep("", " + a", 2_000),
        format!(
            "SELECT a FROM s.t{}",
            " UNION ALL SELECT a FROM s.t".repeat(1_000)
        ),
    ] {
        assert_eq!(run(&sql).unwrap(), 1);
    }
    // A chain of CTEs, each reading the one before
    let chain = |n: usize| {
        let mut sql = "WITH c0 AS (SELECT a, b FROM s.t)".to_owned();
        for i in 1..n {
            sql += &format!(", c{i} AS (SELECT a + b AS a, b FROM c{})", i - 1);
        }
        format!("{sql} SELECT a, b FROM c{}", n - 1)
    };
    assert_eq!(run(&chain(300)).unwrap(), 2);
    assert!(run(&chain(2_000)).is_err());
    // Lateral views each reading the one before twice do not double the work
    let mut views = "SELECT a40 FROM s.t".to_owned();
    for i in 0..40 {
        views += &format!(
            " LATERAL VIEW explode(concat(a{i}, a{i})) v{i} AS a{}",
            i + 1
        );
    }
    assert_eq!(run(&views).unwrap(), 1);
    // `*` over a self join doubles the columns at each level
    let mut stars = "WITH c0 AS (SELECT 1 AS a)".to_owned();
    for i in 1..40 {
        let p = i - 1;
        stars += &format!(", c{i} AS (SELECT * FROM c{p} AS x CROSS JOIN c{p} AS y)");
    }
    assert!(run(&format!("{stars} SELECT * FROM c39")).is_err());
}

#[test]
fn unions_of_stars_line_up_only_over_the_same_table() {
    check(
        "WITH c AS (SELECT t.*, 1 AS one FROM s.t UNION ALL SELECT u.*, k AS one FROM s.t AS u) \
         SELECT v, one FROM c",
        &["v: s.t.v", "one: s.t.k"],
    );
    let sql = "WITH c AS (SELECT * FROM s.t UNION ALL SELECT * FROM s.u) SELECT v FROM c";
    check(
        sql,
        &["v: s.t.v ! not supported: a column position after an unexpanded `*`"],
    );
    check(
        "SELECT *, a FROM s.t UNION ALL SELECT *, b FROM s.u",
        &[
            "*: s.t.*, s.u.* ! all columns of table s.t ! all columns of table s.u",
            "a: s.t.a ! not supported: a column position after an unexpanded `*`",
        ],
    );
}

#[test]
fn default_column_names() {
    check(
        "SELECT col, pos FROM (SELECT posexplode(items) FROM s.t)",
        &["col: s.t.items", "pos: s.t.items"],
    );
    check(
        "SELECT col FROM (SELECT explode(items) FROM s.t)",
        &["col: s.t.items"],
    );
    check("SELECT col2 FROM (VALUES (1, 2))", &["col2: "]);
}

#[test]
fn struct_expansion() {
    check(
        "WITH c AS (SELECT fields.* FROM s.t) SELECT title AS a FROM c",
        &["a: s.t.fields.title"],
    );
    check(
        "SELECT fields.* FROM s.t",
        &["*: s.t.fields.* ! not supported: the fields of a struct"],
    );
}

#[test]
fn unions_of_stars_through_ctes_of_one_table() {
    check(
        "WITH d AS (SELECT * FROM s.t WHERE k = 1), e AS (SELECT * FROM s.t AS x), \
         u AS (SELECT * FROM d UNION ALL SELECT * FROM e) SELECT v FROM u",
        &["v: s.t.v"],
    );
}

#[test]
fn names_which_are_not_plain_columns() {
    check(
        "WITH page AS (SELECT explode(content.pages) AS page FROM s.t) SELECT page.md FROM page",
        &["md: s.t.content.pages"],
    );
    check(
        "SELECT explode(m) AS (month, budget), upper(month) AS u FROM (SELECT m FROM s.t)",
        &["month: s.t.m", "budget: s.t.m", "u: s.t.m"],
    );
    check("SELECT v:a.phone FROM s.t", &["phone: s.t.v"]);
}

#[test]
fn column_lists_which_do_not_fit() {
    check(
        "SELECT t.p, t.q FROM (SELECT b FROM s.x) AS t(p, q)",
        &["p: s.x.b", "q:  ! no source has the column 'q'"],
    );
    check(
        "WITH z(a) AS (SELECT * FROM s.x) SELECT a FROM z",
        &["a:  ! not supported: a column list over a `*`"],
    );
}

#[test]
fn a_column_named_twice_is_one_column() {
    // as Spark 4.3 runs these
    for sql in [
        "WITH b AS (SELECT v.x, v.x, v.y FROM s.t v) SELECT b.x FROM b",
        "WITH b AS (SELECT v.x, x FROM s.t v) SELECT x FROM b",
        "SELECT x FROM (SELECT v.x, v.x FROM s.t v)",
        "WITH c AS (SELECT x FROM s.t), b AS (SELECT c.x, c.x FROM c) SELECT b.x FROM b",
    ] {
        check(sql, &["x: s.t.x"]);
    }
    check(
        "WITH b AS (SELECT v.x, v.x FROM s.t v) SELECT * FROM b",
        &["x: s.t.x", "x: s.t.x"],
    );
    check(
        "WITH b AS (SELECT v.x, v.x FROM s.t v UNION ALL SELECT p, q FROM s.u) SELECT x FROM b",
        &["x: s.t.x, s.u.p"],
    );
    let found = run_with(
        "WITH b AS (SELECT v.x, * FROM s.t v) SELECT x FROM b",
        &[("t", &["x"])],
    );
    assert_eq!(show(&found), ["x: s.t.x"]);
    // and these it rejects
    for sql in [
        "SELECT x FROM (SELECT v.x, f.x FROM s.t v JOIN s.u f ON 1 = 1) AS b",
        "SELECT x FROM (SELECT v.x, f.x FROM s.t v JOIN s.t f ON 1 = 1) AS b",
        "SELECT x FROM (SELECT v.x, v.x AS x FROM s.t v) AS b",
        "SELECT x FROM (SELECT v.x AS x, v.x AS x FROM s.t v) AS b",
        "SELECT x FROM (SELECT v.x, v.y AS x FROM s.t v) AS b",
        "SELECT x FROM (SELECT v.s.x, v.s.x FROM s.t v) AS b",
        "WITH b(x, x) AS (SELECT v.x, v.x FROM s.t v) SELECT x FROM b",
    ] {
        let found = run_with(sql, &[]);
        assert!(
            matches!(
                found.columns[0].unresolved[..],
                [Unresolved::Ambiguous { .. }]
            ),
            "{sql}: {:?}",
            show(&found)
        );
    }
}

#[test]
fn lateral_alias_says_what_the_alias_would_give() {
    let meant = |sql: &str| {
        let found = run_with(sql, &[]);
        let column = found.columns.last().unwrap();
        assert!(column.sources.is_empty(), "{sql}");
        let [
            Unresolved::LateralAlias {
                projection,
                sources,
                ..
            },
        ] = &column.unresolved[..]
        else {
            panic!("{sql}: {:?}", show(&found));
        };
        let sources: Vec<String> = sources.iter().map(ToString::to_string).collect();
        (*projection, sources)
    };
    assert_eq!(
        meant("SELECT k, concat(a, b) AS id, id AS n FROM s.t"),
        (1, vec!["s.t.a".to_owned(), "s.t.b".to_owned()])
    );
    assert_eq!(
        meant("SELECT info AS a, a.b AS c FROM s.t"),
        (0, vec!["s.t.info.b".to_owned()])
    );
    // inside a CTE the position is that of its own select list
    assert_eq!(
        meant("WITH c AS (SELECT p AS id, id AS n FROM s.t) SELECT n FROM c"),
        (0, vec!["s.t.p".to_owned()])
    );
}

#[test]
fn one_statement_of_a_script() {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let error = |sql: &str| {
        partial_lineage(sql, &dialect, |_, _, _| None)
            .unwrap_err()
            .to_string()
    };
    for sql in [
        "SELECT a FROM s.t; SELECT b FROM s.u",
        "USE s; SELECT a FROM t",
    ] {
        assert!(error(sql).ends_with("sql must be a query"), "{sql}");
    }
    for sql in [
        "SELECT a FROM s.t;",
        "SELECT a FROM s.t;;",
        ";SELECT a FROM s.t",
        "SELECT a FROM s.t; -- done",
        "SELECT a FROM s.t; /* done */ ;",
    ] {
        check(sql, &["a: s.t.a"]);
    }
    for sql in ["", ";", "-- nothing"] {
        error(sql);
    }
    let sql = "USE s; SELECT a FROM s.t; SELECT b FROM s.u";
    let (ast, statements) = dialect.parse(sql, ParserOptions::default()).unwrap();
    let last = statements[2].unwrap();
    let found = partial_lineage_of(ast, last, &dialect, |_, _, _| None).unwrap();
    assert_eq!(show(&found), ["b: s.u.b"]);
}

#[test]
fn lateral_ordinality_column_is_of_the_unnest() {
    let dialect = Dialect::get_or_raise("duckdb").unwrap();
    let run = |from: &str| {
        let sql = format!("SELECT ord FROM s.k s, {from} WITH ORDINALITY u(ln, ord)");
        let found = partial_lineage(&sql, &dialect, |_, _, _| {
            Some(TableSchema {
                columns: vec![("a".to_owned(), None)],
                complete: true,
            })
        });
        show(&found.unwrap())
    };
    let lateral = run("LATERAL unnest(s.a)");
    assert_eq!(lateral, run("unnest(s.a)"));
    assert_eq!(lateral, ["ord: s.k.a"]);
}
