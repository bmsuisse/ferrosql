use ferrosql::dialects::Dialect;
use ferrosql::facts::{QueryFacts, StatementFacts, TableRef, query_facts};
use ferrosql::partial_lineage::TableSchema;

fn facts(sql: &str, dialect: &str) -> QueryFacts {
    let dialect = Dialect::get_or_raise(dialect).unwrap();
    query_facts(sql, &dialect, |_, _, _| None).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn one(sql: &str, dialect: &str) -> StatementFacts {
    let mut found = facts(sql, dialect).statements;
    assert_eq!(found.len(), 1, "{sql}");
    found.remove(0)
}

fn names(tables: &[TableRef]) -> String {
    let names: Vec<String> = tables.iter().map(ToString::to_string).collect();
    names.join(" ")
}

/// `(sql, reads, writes)` of complete facts.
const COMPLETE: &[(&str, &str, &str)] = &[
    ("SELECT * FROM t", "t", ""),
    (
        "WITH RECURSIVE r AS (SELECT 1 AS a UNION ALL SELECT a FROM r UNION ALL SELECT a FROM r) SELECT * FROM r",
        "",
        "",
    ),
    ("SELECT (SELECT max(a) FROM secret) FROM t", "secret t", ""),
    (
        "SELECT a FROM t WHERE b = (SELECT max(b) FROM secret)",
        "secret t",
        "",
    ),
    (
        "SELECT a FROM t WHERE EXISTS (SELECT 1 FROM secret)",
        "secret t",
        "",
    ),
    (
        "SELECT a FROM t WHERE a IN (SELECT a FROM secret)",
        "secret t",
        "",
    ),
    (
        "SELECT a FROM t HAVING count(*) > (SELECT 1 FROM secret)",
        "secret t",
        "",
    ),
    (
        "WITH c AS (SELECT * FROM secret) SELECT 1 FROM t",
        "secret t",
        "",
    ),
    ("WITH c AS (SELECT * FROM t) SELECT * FROM c", "t", ""),
    // A CTE sees only those before it, so these `t` are the table
    ("WITH t AS (SELECT * FROM t) SELECT * FROM t", "t", ""),
    (
        "WITH a AS (SELECT * FROM b), b AS (SELECT 1) SELECT * FROM a",
        "b",
        "",
    ),
    (
        "WITH RECURSIVE r AS (SELECT * FROM r UNION ALL SELECT * FROM r) SELECT * FROM r",
        "r",
        "",
    ),
    (
        "WITH RECURSIVE r AS (SELECT 1 AS a UNION ALL SELECT a FROM r) SELECT * FROM r",
        "",
        "",
    ),
    // A CTE is not seen outside its query
    (
        "SELECT * FROM (WITH c AS (SELECT 1) SELECT * FROM c) s, c",
        "c",
        "",
    ),
    (
        "SELECT * FROM s.c WHERE EXISTS (WITH c AS (SELECT 1) SELECT * FROM c)",
        "s.c",
        "",
    ),
    ("WITH c AS (SELECT 1) SELECT * FROM s.c", "s.c", ""),
    (
        "SELECT * FROM t JOIN u ON t.a = u.a AND EXISTS (SELECT 1 FROM secret)",
        "secret t u",
        "",
    ),
    ("SELECT * FROM t SEMI JOIN secret USING (a)", "secret t", ""),
    ("SELECT * FROM (t JOIN secret USING (a)) x", "secret t", ""),
    ("SELECT * FROM t UNION SELECT * FROM secret", "secret t", ""),
    (
        "SELECT * FROM t ORDER BY (SELECT 1 FROM secret)",
        "secret t",
        "",
    ),
    (
        "SELECT CASE WHEN a THEN (SELECT 1 FROM secret) END FROM t",
        "secret t",
        "",
    ),
    ("SELECT * FROM a.b.c.secret", "a.b.c.secret", ""),
    ("SELECT /*+ BROADCAST(x) */ * FROM t x", "t", ""),
    ("SELECT * FROM t x FOR UPDATE OF x", "t", ""),
    ("SELECT * INTO n FROM t", "t", "n"),
    ("INSERT INTO n SELECT * FROM t", "t", "n"),
    (
        "INSERT INTO n (a) VALUES ((SELECT a FROM secret))",
        "secret",
        "n",
    ),
    (
        "WITH c AS (SELECT * FROM t) INSERT INTO n SELECT * FROM c",
        "t",
        "n",
    ),
    (
        "UPDATE n SET a = (SELECT a FROM secret) WHERE b = 1",
        "n secret",
        "n",
    ),
    (
        "DELETE FROM n WHERE EXISTS (SELECT 1 FROM secret)",
        "n secret",
        "n",
    ),
    (
        "MERGE INTO n USING (SELECT * FROM t) s ON n.k = s.k WHEN MATCHED AND EXISTS (SELECT 1 FROM secret) THEN DELETE",
        "n secret t",
        "n",
    ),
    (
        "MERGE INTO n USING t ON n.k = t.k WHEN MATCHED THEN UPDATE SET n.a = (SELECT a FROM secret) WHEN NOT MATCHED THEN INSERT (k) VALUES (t.k)",
        "n secret t",
        "n",
    ),
    ("CREATE TABLE n AS SELECT * FROM t", "t", "n"),
    ("CREATE VIEW n AS SELECT * FROM t", "t", "n"),
    ("CREATE TABLE n LIKE t", "t", "n"),
    (
        "CREATE TABLE n (a INT DEFAULT (SELECT 1 FROM secret))",
        "secret",
        "n",
    ),
    ("DROP TABLE a, b", "", "a b"),
    ("TRUNCATE TABLE a, b", "", "a b"),
    ("ALTER TABLE a RENAME TO b", "", "a b"),
];

#[test]
fn complete_statements() {
    for dialect in ["databricks", "duckdb"] {
        for &(sql, reads, writes) in COMPLETE {
            let found = one(sql, dialect);
            assert!(
                found.is_complete(),
                "{dialect} {sql}: {:?}",
                found.incomplete
            );
            assert_eq!(names(&found.reads), reads, "{dialect} {sql}");
            assert_eq!(names(&found.writes), writes, "{dialect} {sql}");
        }
    }
}

#[test]
fn dialect_statements() {
    for (dialect, sql, reads, writes) in [
        ("databricks", "SELECT * FROM T, `T2`", "t t2", ""),
        ("databricks", "SELECT * FROM STREAM secret", "secret", ""),
        ("databricks", "WITH C AS (SELECT 1) SELECT * FROM c", "", ""),
        ("databricks", "SELECT * FROM delta.`/a/b`", "delta./a/b", ""),
        (
            "databricks",
            "FROM src INSERT INTO a SELECT * INSERT INTO b SELECT *",
            "src",
            "a b",
        ),
        ("databricks", "CREATE TABLE n SHALLOW CLONE t", "t", "n"),
        (
            "databricks",
            "INSERT INTO n REPLACE WHERE a = 1 SELECT * FROM t",
            "t",
            "n",
        ),
        ("duckdb", "FROM 'f.csv'", "f.csv", ""),
        (
            "databricks",
            "SELECT * FROM Secret /* sqlglot.meta case_sensitive */",
            "secret",
            "",
        ),
        (
            "tsql",
            "UPDATE a SET x = 1 FROM (real AS a JOIN u ON a.k = u.k)",
            "real u",
            "real",
        ),
        ("tsql", "UPDATE a SET x = 1 FROM real AS a", "real", "real"),
        // DuckDB writes `a`, whatever `FROM` calls `a`
        (
            "duckdb",
            "UPDATE a SET x = 1 FROM real AS a",
            "a real",
            "a real",
        ),
        (
            "duckdb",
            "DELETE FROM a USING real AS a",
            "a real",
            "a real",
        ),
        ("databricks", "TABLE secret", "secret", ""),
        ("databricks", "SELECT * FROM (TABLE secret)", "secret", ""),
        (
            "mysql",
            "DELETE a FROM t AS a JOIN u ON a.k = u.k",
            "t u",
            "t",
        ),
        (
            "mysql",
            "UPDATE t a JOIN u b ON a.k = b.k SET b.x = 1",
            "t u",
            "t u",
        ),
        (
            "mysql",
            "UPDATE t SET x = (SELECT max(y) FROM u AS t)",
            "t u",
            "t",
        ),
        (
            "postgres",
            "WITH d AS (DELETE FROM n RETURNING *) SELECT * FROM d",
            "n",
            "n",
        ),
    ] {
        let found = one(sql, dialect);
        assert!(found.is_complete(), "{sql}: {:?}", found.incomplete);
        assert_eq!(names(&found.reads), reads, "{sql}");
        assert_eq!(names(&found.writes), writes, "{sql}");
    }
}

/// None of these may pass as complete.
#[test]
fn incomplete_statements() {
    for (dialect, sql) in [
        ("databricks", "SELECT a FROM t WHERE a IN secret"),
        ("databricks", "SELECT * FROM IDENTIFIER('secret')"),
        ("databricks", "SELECT * FROM IDENTIFIER(:name)"),
        ("databricks", "SELECT * FROM ${name}"),
        ("databricks", "SELECT * FROM :name"),
        ("databricks", "INSERT INTO IDENTIFIER('secret') VALUES (1)"),
        ("databricks", "SELECT * FROM table_changes('secret', 1)"),
        ("databricks", "SELECT * FROM load_rows(3)"),
        ("databricks", "SELECT load_rows(a) FROM t"),
        ("databricks", "SELECT s.upper(a) FROM t"),
        (
            "databricks",
            "SELECT * FROM vector_search(index => 'secret', query => 'x')",
        ),
        (
            "databricks",
            "INSERT OVERWRITE DIRECTORY '/x' SELECT * FROM t",
        ),
        ("databricks", "VACUUM secret"),
        ("databricks", "SHOW TABLES IN secret"),
        ("databricks", "DESCRIBE secret"),
        ("databricks", "USE secret"),
        ("databricks", "OPTIMIZE secret"),
        ("databricks", "CACHE TABLE x AS SELECT * FROM secret"),
        ("databricks", "COPY INTO t FROM '/x'"),
        (
            "databricks",
            "CREATE TABLE n (a INT) USING delta LOCATION '/x'",
        ),
        (
            "databricks",
            "CREATE FUNCTION f() RETURNS INT RETURN SELECT 1 FROM secret",
        ),
        ("duckdb", "SELECT * FROM read_csv('f.csv')"),
        ("duckdb", "SELECT * FROM read_parquet('f.parquet')"),
        ("duckdb", "SELECT * FROM query_table('secret')"),
        ("duckdb", "EXPLAIN SELECT * FROM secret"),
        ("duckdb", "PREPARE q AS SELECT * FROM secret"),
        ("duckdb", "SUMMARIZE secret"),
        ("duckdb", "PIVOT secret ON a USING sum(b)"),
        ("duckdb", "COPY secret TO 'x'"),
        ("duckdb", "ATTACH 'x.db' AS y"),
        ("mysql", "SELECT 1 /*!, (SELECT a FROM secret) */"),
        ("hive", "SELECT TRANSFORM(a) USING 'run.sh' FROM t"),
        ("duckdb", "CREATE INDEX i ON secret (a)"),
        (
            "tsql",
            "WITH c AS (SELECT * FROM secret) UPDATE c SET a = 1",
        ),
        ("tsql", "EXEC secret"),
    ] {
        let found = one(sql, dialect);
        assert!(
            !found.is_complete(),
            "{dialect} {sql}: {}",
            names(&found.reads)
        );
        assert!(found.columns.iter().all(|c| !c.complete), "{sql}");
    }
}

#[test]
fn a_script_is_taken_statement_by_statement() {
    let found = facts("SELECT * FROM a;; SELECT * FROM b; -- c", "duckdb");
    let reads: Vec<String> = found.statements.iter().map(|s| names(&s.reads)).collect();
    assert_eq!(reads, ["a", "b"]);
}

#[test]
fn what_cannot_be_read_is_an_error() {
    let dialect = Dialect::get_or_raise("duckdb").unwrap();
    for sql in [
        "SELECT (".to_owned(),
        format!("SELECT {}1", "1 + ".repeat(5_000)),
        format!("SELECT '{}'", "x".repeat(1 << 20)),
        "/*! DROP TABLE secret */".to_owned(),
    ] {
        assert!(query_facts(&sql, &dialect, |_, _, _| None).is_err());
    }
}

fn columns(sql: &str) -> Vec<(String, String, bool)> {
    one(sql, "databricks")
        .columns
        .into_iter()
        .map(|c| (c.name, names(&c.reads), c.complete))
        .collect()
}

#[test]
fn columns_read_their_expression() {
    let sql = "WITH c AS (SELECT v.a FROM v JOIN w ON v.k = w.k) \
               SELECT t.a, c.a AS b, count(*) AS n, (SELECT max(s.x) FROM s WHERE s.k = t.k) AS m, 1 AS one \
               FROM t JOIN c ON t.k = c.a";
    let found = columns(sql);
    // On schema-less Databricks, open inner `s` may shadow outer `t` via a struct column `s.t.k`
    let expected = [
        ("a", "t", true),
        ("b", "v w", true),
        ("n", "t v w", true),
        ("m", "s t", false),
        ("one", "", true),
    ];
    for (column, (name, reads, complete)) in found.iter().zip(expected) {
        assert_eq!(column, &(name.to_owned(), reads.to_owned(), complete));
    }
    // On DuckDB (no Spark struct shadowing) and on Databricks with complete `s`, `m` stays complete
    let duckdb = one(sql, "duckdb")
        .columns
        .into_iter()
        .map(|c| (c.name, names(&c.reads), c.complete))
        .find(|c| c.0 == "m")
        .unwrap();
    assert_eq!(duckdb, ("m".into(), "s t".into(), true));
    let databricks = Dialect::get_or_raise("databricks").unwrap();
    let typed = query_facts(sql, &databricks, |_, _, table| {
        (table == "s").then(|| TableSchema {
            columns: vec![("x".into(), None), ("k".into(), None)],
            complete: true,
        })
    })
    .unwrap();
    let m = typed.statements[0]
        .columns
        .iter()
        .find(|c| c.name == "m")
        .unwrap();
    assert_eq!((names(&m.reads), m.complete), ("s t".into(), true));
}

#[test]
fn columns_through_set_operations_stars_and_aliases() {
    let found = columns("SELECT a FROM t UNION SELECT b FROM u");
    assert_eq!(found, [("a".into(), "t u".into(), true)]);
    let found = columns("SELECT * FROM (SELECT a FROM t) s");
    assert_eq!(found, [("a".into(), "t".into(), true)]);
    let found = columns("SELECT (SELECT 1 FROM u) AS x, x + 1 AS y FROM t");
    assert_eq!(found[0], ("x".into(), "u".into(), true));
    assert!(found[1].1.contains('u'), "{found:?}");
    // Which table has `a` is not known, so both are read
    let found = columns("SELECT a FROM t, u");
    assert_eq!(found, [("a".into(), "t u".into(), false)]);
    let found = columns("SELECT e FROM t LATERAL VIEW explode(t.items) x AS e");
    assert_eq!(found[0].1, "t", "{found:?}");
    let found = columns("SELECT s.a FROM t, LATERAL (SELECT t.a) s");
    assert_eq!(found[0].1, "t", "{found:?}");
}

#[test]
fn predicates_have_their_columns() {
    let sql = "SELECT sum(a) AS total FROM t JOIN u USING (k) GROUP BY g \
               HAVING total > 1 QUALIFY row_number() OVER (ORDER BY g) = 1";
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let found = query_facts(sql, &dialect, |_, _, table| {
        let columns: &[&str] = match table {
            "t" => &["k", "a", "g"],
            _ => &["k"],
        };
        Some(TableSchema {
            columns: columns.iter().map(|&c| (c.to_owned(), None)).collect(),
            complete: true,
        })
    })
    .unwrap();
    let predicates: Vec<String> = found.statements[0]
        .predicates
        .iter()
        .map(|p| {
            let columns: Vec<String> = p
                .columns
                .iter()
                .flat_map(|c| c.sources.iter().map(ToString::to_string))
                .collect();
            format!("{} {}", p.clause.as_str(), columns.join(" "))
        })
        .collect();
    for expected in ["using t.k u.k", "having t.a", "qualify "] {
        assert!(
            predicates.iter().any(|p| p.starts_with(expected)),
            "{expected}: {predicates:?}"
        );
    }
}

#[test]
fn dml_predicates_resolve() {
    let found = one(
        "UPDATE n SET a = 1 FROM s WHERE n.k = s.k AND EXISTS (SELECT 1 FROM u WHERE u.k = n.k)",
        "duckdb",
    );
    let sources: Vec<String> = found.predicates[0]
        .columns
        .iter()
        .flat_map(|c| c.sources.iter().map(ToString::to_string))
        .collect();
    for expected in ["n.k", "s.k", "u.k"] {
        assert!(sources.iter().any(|s| s == expected), "{sources:?}");
    }
}

/// Work stays bounded where stars and self joins multiply.
#[test]
fn hostile_queries_end() {
    let mut ctes = vec!["c0 AS (SELECT * FROM t)".to_owned()];
    for i in 1..30 {
        let p = i - 1;
        ctes.push(format!("c{i} AS (SELECT * FROM c{p} a, c{p} b)"));
    }
    let sql = format!("WITH {} SELECT * FROM c29", ctes.join(", "));
    assert_eq!(names(&one(&sql, "duckdb").reads), "t");
    let wide = format!("SELECT {} FROM t, u", vec!["a"; 50_000].join(", "));
    assert_eq!(names(&one(&wide, "duckdb").reads), "t u");
    let nested = format!(
        "{}SELECT * FROM t{}",
        "SELECT * FROM (".repeat(200),
        ")".repeat(200)
    );
    assert_eq!(names(&one(&nested, "duckdb").reads), "t");
    let filtered = format!(
        "{}SELECT a FROM t{}",
        "SELECT a FROM t WHERE b = c AND a IN (".repeat(150),
        ")".repeat(150)
    );
    assert_eq!(names(&one(&filtered, "duckdb").reads), "t");
    let functions: Vec<String> = (0..20_000).map(|i| format!("f{i}()")).collect();
    let many = format!("SELECT {}", functions.join(", "));
    assert_eq!(one(&many, "duckdb").incomplete.len(), 20_000);
    let keys = vec!["k"; 20_000].join(", ");
    let using = format!("SELECT * FROM t JOIN u USING ({keys})");
    assert_eq!(names(&one(&using, "duckdb").reads), "t u");
}

#[test]
fn unrelated_join_and_qualified_star_and_table_union_facts() {
    // Issue #2: unrelated NATURAL / USING join does not mark ambiguous column complete
    let sql = "SELECT pay \
               FROM (SELECT id, pay FROM pub.a) a \
               NATURAL JOIN (SELECT id FROM pub.c) c \
               JOIN (SELECT pay FROM hr.sal) b ON true";
    let found = columns(sql);
    assert_eq!(found, [("pay".into(), "hr.sal pub.a pub.c".into(), false)]);

    let sql = "SELECT id \
               FROM (SELECT id FROM pub.a) a \
               JOIN (SELECT id FROM pub.c) c USING (id) \
               JOIN (SELECT id FROM hr.sal) b ON true";
    let found = columns(sql);
    assert_eq!(found, [("id".into(), "hr.sal pub.a pub.c".into(), false)]);

    // Issue #4: qualified star respects db/catalog in query_facts
    let found = columns("SELECT a.b.* FROM (SELECT pay AS b FROM hr.sal) a JOIN pub.b ON true");
    assert_eq!(found, [("*".into(), "hr.sal pub.b".into(), false)]);

    let found = columns("SELECT a.b.* FROM (SELECT 1 AS x) b JOIN hr.sal ON true");
    assert_eq!(found.len(), 1);
    assert!(!found[0].2, "{found:?}");
    assert!(found[0].1.contains("hr.sal"), "{found:?}");

    let found = columns("SELECT struct(a.b.*) AS s FROM pub.b JOIN hr.sal ON true");
    assert_eq!(found, [("s".into(), "hr.sal pub.b".into(), false)]);

    let found = columns("SELECT other.t.* FROM pub.t JOIN hr.sal ON true");
    assert_eq!(found, [("*".into(), "hr.sal pub.t".into(), false)]);

    let found = columns("SELECT pub.b.* FROM pub.b JOIN hr.b ON true");
    assert_eq!(found, [("*".into(), "pub.b".into(), true)]);

    let found = columns("SELECT cat.pub.b.* FROM cat.pub.b JOIN hr.b ON true");
    assert_eq!(found, [("*".into(), "cat.pub.b".into(), true)]);

    // Issue #5: TABLE t as RHS of UNION ALL in Databricks
    for sql in [
        "SELECT id FROM pub.a UNION ALL TABLE hr.sal",
        "TABLE pub.a UNION ALL TABLE hr.sal",
    ] {
        let stmt = one(sql, "databricks");
        assert_eq!(names(&stmt.reads), "hr.sal pub.a", "{sql}");
    }
}
