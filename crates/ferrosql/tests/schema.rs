use ferrosql::dialects::Dialect;
use ferrosql::join_lineage::{JoinedColumn, join_lineage};
use ferrosql::output_schema::{OutputSchema, output_schema};
use ferrosql::partial_lineage::TableSchema;

/// `t(a INT, s STRING, u)`, all there is, and `open(a INT, ...)`.
fn lookup(_: Option<&str>, _: Option<&str>, name: &str) -> Option<TableSchema> {
    let (columns, complete): (&[(&str, Option<&str>)], _) = match name {
        "t" => (
            &[("a", Some("INT")), ("s", Some("STRING")), ("u", None)],
            true,
        ),
        "open" => (&[("a", Some("INT"))], false),
        _ => return None,
    };
    let columns = columns
        .iter()
        .map(|&(c, t)| (c.to_owned(), t.map(str::to_owned)));
    Some(TableSchema {
        columns: columns.collect(),
        complete,
    })
}

fn schema_of(dialect: &str, sql: &str) -> (Vec<(String, Option<String>)>, bool) {
    let dialect = Dialect::get_or_raise(dialect).unwrap();
    let OutputSchema { columns, complete } =
        output_schema(sql, &dialect, lookup).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let columns = columns.into_iter().map(|c| (c.name, c.data_type));
    (columns.collect(), complete)
}

#[track_caller]
fn expect(dialect: &str, sql: &str, expected: &[(&str, Option<&str>)], complete: bool) {
    let expected: Vec<_> = expected
        .iter()
        .map(|&(n, t)| (n.to_owned(), t.map(str::to_owned)))
        .collect();
    assert_eq!(
        schema_of(dialect, sql),
        (expected, complete),
        "{dialect}: {sql}"
    );
}

#[test]
fn types_of_the_outputs() {
    for (dialect, string) in [("databricks", "STRING"), ("duckdb", "TEXT")] {
        expect(
            dialect,
            "SELECT * FROM t",
            &[("a", Some("INT")), ("s", Some(string)), ("u", None)],
            true,
        );
        expect(
            dialect,
            "WITH c AS (SELECT a AS x, u FROM s.t) SELECT count(*) AS n, x, u + 1 AS v FROM c GROUP BY x, u",
            &[("n", Some("BIGINT")), ("x", Some("INT")), ("v", None)],
            true,
        );
        // A null, an unknown table and an unknown function have no type
        expect(
            dialect,
            "SELECT NULL AS n, z.b, my_udf(1) AS f FROM z",
            &[("n", None), ("b", None), ("f", None)],
            true,
        );
        expect(
            dialect,
            "CREATE VIEW v AS SELECT a FROM t UNION ALL SELECT u FROM t",
            &[("a", None)],
            true,
        );
        expect(
            dialect,
            "SELECT a FROM t UNION ALL SELECT a FROM t",
            &[("a", Some("INT"))],
            true,
        );
    }
}

#[test]
fn incomplete_column_lists() {
    for dialect in ["databricks", "duckdb"] {
        expect(dialect, "SELECT * FROM z", &[("*", None)], false);
        expect(
            dialect,
            "SELECT *, 1 AS n FROM open",
            &[("*", None), ("n", Some("INT"))],
            false,
        );
        expect(dialect, "SELECT a FROM open", &[("a", Some("INT"))], true);
        // Nothing lines up with the unknown columns of the right operand
        expect(
            dialect,
            "SELECT a, s FROM t UNION SELECT * FROM open",
            &[("a", None), ("s", None)],
            true,
        );
    }
}

#[test]
fn a_star_over_self_joins_is_bounded() {
    let mut sql = "WITH c0 AS (SELECT * FROM open)".to_owned();
    for i in 1..60 {
        let p = i - 1;
        sql += &format!(", c{i} AS (SELECT * FROM c{p} AS x CROSS JOIN c{p} AS y)");
    }
    sql += " SELECT * FROM c59";
    let (columns, complete) = schema_of("duckdb", &sql);
    assert!(!complete, "{columns:?}");
}

fn joined(dialect: &str, scripts: &[&str]) -> Vec<JoinedColumn> {
    let dialect = Dialect::get_or_raise(dialect).unwrap();
    join_lineage(scripts, &dialect, lookup).unwrap()
}

/// `table.column <- sources`, `!` for gaps and `@` for a cycle.
fn lines(found: &[JoinedColumn]) -> Vec<String> {
    found
        .iter()
        .map(|c| {
            let sources: Vec<String> = c.sources.iter().map(ToString::to_string).collect();
            let gap = if c.unresolved.is_empty() { "" } else { " !" };
            let cycle = if c.cyclic { " @" } else { "" };
            let sources = sources.join(" ");
            format!("{}.{} <- {sources}{gap}{cycle}", c.table, c.column)
        })
        .collect()
}

#[test]
fn across_statements_and_scripts() {
    for dialect in ["databricks", "duckdb"] {
        let found = joined(
            dialect,
            &[
                "INSERT INTO mart.c (k, v) SELECT x, y FROM mart.b",
                "CREATE TABLE mart.b AS SELECT a AS x, a + length(s) AS y FROM t; SELECT 1",
                "CREATE VIEW d AS SELECT * FROM mart.c; INSERT INTO mart.c VALUES (1, 2)",
            ],
        );
        assert_eq!(
            lines(&found),
            [
                "mart.c.k <- t.a",
                "mart.c.v <- t.a t.s",
                "mart.b.x <- t.a",
                "mart.b.y <- t.a t.s",
                "d.* <- t.a t.s !",
            ],
            "{dialect}"
        );
    }
}

#[test]
fn inserts_by_position() {
    for dialect in ["databricks", "duckdb"] {
        // The columns come from the `CREATE`, then from a complete schema
        let found = joined(
            dialect,
            &[
                "INSERT INTO b SELECT s FROM t",
                "CREATE TABLE b AS SELECT a AS x FROM t",
                "INSERT INTO t SELECT 1, q, 2 FROM src",
                "INSERT INTO nowhere SELECT q FROM src",
            ],
        );
        assert_eq!(
            lines(&found),
            [
                // `t.a` is only ever given constants, `t.s` comes from `src.q`
                "b.x <- src.q",
                "t.a <- ",
                "t.s <- src.q",
                "t.u <- ",
                "nowhere.* <- src.q !",
            ],
            "{dialect}"
        );
    }
}

#[test]
fn cycles_and_writes_which_are_not_followed() {
    for dialect in ["databricks", "duckdb"] {
        let found = joined(
            dialect,
            &[
                "CREATE TABLE p AS SELECT x FROM q",
                "CREATE TABLE q AS SELECT x FROM p",
                "CREATE TABLE r AS SELECT x FROM p",
                "UPDATE u SET y = 1",
                "CREATE TABLE w AS SELECT y FROM u",
            ],
        );
        assert_eq!(
            lines(&found),
            [
                "p.x <- p.x @",
                "q.x <- q.x @",
                "r.x <- p.x @",
                "u.* <-  !",
                "w.y <- u.y !",
            ],
            "{dialect}"
        );
    }
}
