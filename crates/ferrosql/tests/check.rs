//! `check`: what it reports, and what it must keep quiet about.

use ferrosql::check::{Diagnostic, DiagnosticKind, check};
use ferrosql::dialects::Dialect;
use ferrosql::partial_lineage::TableSchema;

const DIALECTS: [&str; 2] = ["databricks", "duckdb"];

/// `shop.items` and `shop.sales` are complete, `shop.wide` is partly known, `shop.blind` not at all.
fn schema(_: Option<&str>, _: Option<&str>, table: &str) -> Option<TableSchema> {
    let (columns, complete): (&[&str], bool) = match table {
        "items" => (&["id", "name", "price", "tags", "info"], true),
        "sales" => (&["id", "item_id", "qty"], true),
        "wide" => (&["id"], false),
        "blind" => (&[], false),
        _ => return None,
    };
    let columns = columns.iter().map(|&c| (c.to_owned(), None)).collect();
    Some(TableSchema { columns, complete })
}

fn run(sql: &str, dialect: &str) -> Vec<Diagnostic> {
    let dialect = Dialect::get_or_raise(dialect).unwrap();
    check(sql, &dialect, &["shop.items".to_owned()], schema)
}

/// Each finding with the text it points at.
fn brief(sql: &str, dialect: &str) -> Vec<(DiagnosticKind, String)> {
    let found = run(sql, dialect).into_iter();
    found.map(|d| (d.kind, sql[d.span].to_owned())).collect()
}

#[test]
fn reports() {
    use DiagnosticKind::{AmbiguousColumn as Ambiguous, UnknownColumn, UnknownTable};
    let cases: &[(&str, &[(DiagnosticKind, &str)])] = &[
        (
            "SELECT nme, price FROM shop.items WHERE prise > 1 ORDER BY nmae",
            &[
                (UnknownColumn, "nme"),
                (UnknownColumn, "prise"),
                (UnknownColumn, "nmae"),
            ],
        ),
        (
            "SELECT i.nme FROM shop.items AS i",
            &[(UnknownColumn, "nme")],
        ),
        ("SELECT * FROM shop.itmes", &[(UnknownTable, "shop.itmes")]),
        ("SELECT z.id FROM shop.items", &[(UnknownTable, "z")]),
        ("SELECT z.* FROM shop.items", &[(UnknownTable, "z")]),
        (
            "SELECT id FROM shop.items JOIN shop.sales ON id = item_id",
            &[(Ambiguous, "id"), (Ambiguous, "id")],
        ),
        (
            "SELECT 'é€', nme FROM shop.items",
            &[(UnknownColumn, "nme")],
        ),
        (
            "WITH c AS (SELECT id FROM shop.items) SELECT nme FROM c",
            &[(UnknownColumn, "nme")],
        ),
        (
            "SELECT id FROM shop.items AS i WHERE EXISTS (SELECT 1 FROM shop.sales AS s WHERE s.item_id = i.idd)",
            &[(UnknownColumn, "idd")],
        ),
        (
            "SELECT nme FROM shop.items UNION ALL SELECT qyt FROM shop.sales",
            &[(UnknownColumn, "nme"), (UnknownColumn, "qyt")],
        ),
        (
            "CREATE TABLE t AS SELECT nme FROM shop.items",
            &[(UnknownColumn, "nme")],
        ),
    ];
    for dialect in DIALECTS {
        for (sql, expected) in cases {
            let expected: Vec<_> = expected.iter().map(|&(k, t)| (k, t.to_owned())).collect();
            assert_eq!(brief(sql, dialect), expected, "{dialect}: {sql}");
        }
    }
}

#[test]
fn suggests() {
    for dialect in DIALECTS {
        assert_eq!(
            run("SELECT prise FROM shop.items", dialect)[0].suggestions,
            ["price"]
        );
        assert_eq!(
            run("SELECT 1 FROM shop.itmes", dialect)[0].suggestions,
            ["shop.items"]
        );
    }
}

#[test]
fn syntax_errors_point_at_their_token() {
    for dialect in DIALECTS {
        for sql in [
            "SELECT (a FROM t",
            "SELECT a FROM t WHERE",
            "SELECT 'é€' AS x,\n  CAST(a AS ) FROM t",
            "SELECT 'open",
            "SELECT a FROM t GROUP BY )",
        ] {
            let found = run(sql, dialect);
            assert!(!found.is_empty(), "{sql}");
            for d in &found {
                assert_eq!(d.kind, DiagnosticKind::SyntaxError, "{sql}: {d:?}");
                assert!(sql.get(d.span.clone()).is_some(), "{sql}: {d:?}");
                eprintln!(
                    "{dialect} {sql:?} -> {:?} {:?} {}",
                    d.span,
                    &sql[d.span.clone()],
                    d.message
                );
            }
        }
    }
}

#[test]
fn stays_quiet() {
    let both = [
        "SELECT anything FROM shop.blind",
        "SELECT anything, w.more FROM shop.wide AS w",
        "SELECT anything FROM shop.items, shop.blind",
        "SELECT price AS p, p * 2 FROM shop.items WHERE p > 1 GROUP BY p ORDER BY p",
        "SELECT info.a.b, i.info.c FROM shop.items AS i",
        "SELECT transform(tags, t -> upper(t) || name) FROM shop.items",
        "SELECT current_date, current_timestamp, current_user, _metadata FROM shop.items",
        "SELECT items FROM shop.items",
        "SELECT * FROM shop.items JOIN shop.sales USING (id) WHERE id > 1",
        "SELECT id FROM shop.items NATURAL JOIN shop.sales",
        "SELECT `count(1)` FROM (SELECT count(1) FROM shop.items)",
        "SELECT \"count_star()\" FROM (SELECT count(*) FROM shop.items)",
        "SELECT * FROM (SELECT CAST(id AS STRING) FROM shop.items) WHERE whatever = 1",
        "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r WHERE n < 3) SELECT n FROM r",
        "SELECT t FROM shop.items LATERAL VIEW explode(tags) x AS t",
        "SELECT u, name FROM shop.items, UNNEST(tags) AS u",
        "SELECT i.id, s.q FROM shop.items AS i, LATERAL (SELECT i.id + 1 AS q) AS s",
        "SELECT i.id, s.q FROM shop.items AS i, (SELECT i.id + 1 AS q) AS s",
        "SELECT a FROM range(3) AS r",
        "SELECT x FROM read_parquet('f')",
        "SELECT x FROM delta.`/mnt/a`",
        "SELECT x FROM 'data/file.csv'",
        "SELECT t.x FROM shop.items AS i, i.tags AS t",
        "SELECT a FROM VALUES (1) AS v(a)",
        "SELECT col1 FROM VALUES (1)",
        "SELECT id, COUNT(*) AS n FROM shop.items GROUP BY ALL HAVING n > 1 QUALIFY n > 0",
        "SELECT i.name AS id FROM shop.items AS i JOIN shop.sales AS s ON i.id = s.item_id ORDER BY id",
        "SELECT * EXCLUDE (name) FROM shop.items",
        "SELECT (SELECT max(qty) FROM shop.sales WHERE item_id = shop.items.id) FROM shop.items",
        "SELECT DATEDIFF(day, name, name), EXTRACT(epoch FROM name) FROM shop.items",
        "SELECT * FROM shop.sales PIVOT (sum(qty) FOR item_id IN (1, 2)) WHERE `1` > 0",
    ];
    for dialect in DIALECTS {
        for sql in both {
            let errors: Vec<_> = run(sql, dialect)
                .into_iter()
                .filter(Diagnostic::is_error)
                .filter(|d| d.kind != DiagnosticKind::SyntaxError)
                .collect();
            assert!(errors.is_empty(), "{dialect}: {sql}: {errors:?}");
        }
    }
}

#[test]
fn says_what_is_not_checked_and_bounds_its_work() {
    let many = format!("SELECT {} FROM shop.items", "zz, ".repeat(500) + "id");
    let wide = format!("SELECT {}1", "a.".repeat(3) + "x, ").repeat(2);
    for dialect in DIALECTS {
        for sql in [
            "UPDATE shop.items SET nme = 1",
            "SELECT 1; SELECT 2",
            "",
            &"(".repeat(100_000),
        ] {
            let found = run(sql, dialect);
            assert!(
                found
                    .iter()
                    .all(|d| !d.is_error() || d.kind == DiagnosticKind::SyntaxError),
                "{found:?}"
            );
        }
        assert_eq!(run(&many, dialect).len(), 101, "capped, with a note");
        run(&wide, dialect);
        // Twice as many columns at each level: what is left unexpanded must not look unknown
        let levels: String = (1..30)
            .map(|i| format!(", a{i} AS (SELECT * FROM a{p} AS x, a{p} AS y)", p = i - 1))
            .collect();
        let doubling = format!("WITH a0 AS (SELECT * FROM shop.items){levels} SELECT zz FROM a29");
        let found = run(&doubling, dialect);
        assert!(found.iter().all(|d| !d.is_error()), "{found:?}");
        let big = "a".repeat(2 << 20);
        assert_eq!(run(&big, dialect)[0].kind, DiagnosticKind::Unchecked);
    }
}

#[test]
fn stays_quiet_where_names_are_not_followed() {
    for sql in [
        "SELECT i.id FROM shop.items AS i LEFT SEMI JOIN shop.sales AS s ON i.id = s.item_id AND qty > 0",
        "SELECT i.id FROM shop.items AS i LEFT ANTI JOIN shop.sales ON i.id = sales.item_id",
        "WITH c AS (SELECT id FROM shop.items) SELECT d.renamed FROM c AS d(renamed)",
        "WITH RECURSIVE r AS (SELECT * FROM shop.items UNION ALL SELECT * FROM r WHERE price < 1) SELECT id FROM r",
        "WITH c(total) AS (SELECT count(*) FROM shop.items HAVING total > 0) SELECT total FROM c",
        "SELECT ID, Price FROM shop.items",
        "SELECT * FROM (VALUES (1, 2)) WHERE col0 > 0",
        "SELECT table_name FROM information_schema.tables",
        "SELECT i.id FROM shop.items AS i JOIN shop.sales AS s ON (SELECT id FROM shop.blind) = 1 JOIN shop.items AS j ON true",
    ] {
        for dialect in DIALECTS {
            let found = run(sql, dialect);
            assert!(
                found.iter().all(|d| !d.is_error()),
                "{dialect}: {sql}: {found:?}"
            );
        }
    }
    let found = run(
        "SELECT 1 FROM shop.items LEFT ANTI JOIN shop.gone ON true",
        "databricks",
    );
    assert_eq!(found[0].kind, DiagnosticKind::UnknownTable);
}

/// `UNNEST` names its ordinality column itself, also under `LATERAL`.
#[test]
fn lateral_ordinality_column_is_known() {
    for dialect in ["duckdb", "postgres"] {
        for from in [
            ", LATERAL unnest(i.tags) WITH ORDINALITY u(ln, ord)",
            "CROSS JOIN LATERAL unnest(i.tags) WITH ORDINALITY AS u(ln, ord)",
        ] {
            let sql = format!("SELECT ln, ord, u.ord FROM shop.items i {from}");
            assert_eq!(brief(&sql, dialect), [], "{dialect}: {sql}");
        }
        let sql =
            "SELECT ordinality FROM shop.items i, LATERAL unnest(i.tags) WITH ORDINALITY u(ln)";
        assert_eq!(brief(sql, dialect), [], "{dialect}");
    }
}

#[test]
fn hints_at_a_column_a_known_table_lacks() {
    use DiagnosticKind::UnknownColumnHint as Hint;
    let join = "FROM shop.items x JOIN shop.blind y ON x.id = y.id";
    for dialect in DIALECTS {
        for from in [join.to_owned(), format!("{join} JOIN shop.wide z ON true")] {
            let sql = format!("SELECT x.nope {from}");
            assert_eq!(brief(&sql, dialect), [(Hint, "nope".to_owned())], "{sql}");
            assert!(!run(&sql, dialect)[0].is_error());
        }
        for sql in [
            "SELECT x.name, x.Name, x.rowid, y.nope",
            // `x` may be a struct column of a known table, or a projection alias
            "SELECT info.nope, x.info.nope",
            "SELECT x.info AS z, z.nope",
        ] {
            let sql = format!("{sql} {join}");
            assert_eq!(brief(&sql, dialect), [], "{sql}");
        }
        // No unknown source: the error it always was
        let sql = "SELECT x.nope FROM shop.items x";
        assert_eq!(
            brief(sql, dialect),
            [(DiagnosticKind::UnknownColumn, "nope".to_owned())]
        );
    }
}
