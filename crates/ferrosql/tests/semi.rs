//! The filtered side of a `SEMI` or `ANTI` join is seen by its own condition alone.

use ferrosql::check::check;
use ferrosql::dialects::Dialect;
use ferrosql::facts::{query_facts, query_facts_with};
use ferrosql::partial_lineage::{TableSchema, partial_lineage};

/// `s.k(a, b)`, `s.u(a, c)` and `s.v(a, d)`, or nothing about them.
fn schema(table: &str, listed: bool) -> Option<TableSchema> {
    let own = match table {
        "k" => "b",
        "u" => "c",
        "v" => "d",
        _ => return None,
    };
    let columns = ["a", own].map(|c| (c.to_owned(), None)).to_vec();
    Some(match listed {
        true => TableSchema {
            columns,
            complete: true,
        },
        false => TableSchema::default(),
    })
}

/// The sources of each output, with `?` where there is a gap.
fn outputs(sql: &str, dialect: &Dialect, listed: bool) -> String {
    let found = partial_lineage(sql, dialect, |_, _, t| schema(t, listed)).unwrap();
    let written: Vec<String> = found
        .columns
        .iter()
        .map(|column| {
            let sources = column.sources.iter().map(ToString::to_string);
            let gap = (!column.is_complete()).then(|| "?".to_owned());
            sources.chain(gap).collect::<Vec<_>>().join("+")
        })
        .collect();
    written.join(" ")
}

/// Each predicate column and its sources.
fn conditions(sql: &str, dialect: &Dialect, listed: bool) -> String {
    let found = query_facts(sql, dialect, |_, _, t| schema(t, listed)).unwrap();
    let columns = found.statements[0].predicates.iter();
    let written: Vec<String> = columns
        .flat_map(|predicate| &predicate.columns)
        .map(|column| {
            let sources = column.sources.iter().map(ToString::to_string);
            let gap = (!column.unresolved.is_empty()).then(|| "?".to_owned());
            let sources: Vec<String> = sources.chain(gap).collect();
            format!("{}={}", column.name, sources.join("+"))
        })
        .collect();
    written.join(" ")
}

fn errors(sql: &str, dialect: &Dialect) -> usize {
    let found = check(sql, dialect, &[], |_, _, t| schema(t, true));
    found.iter().filter(|d| d.is_error()).count()
}

/// `(sql, outputs, conditions, errors)`, true with and without a schema; the errors are those
/// with one.
const SEEN: &[(&str, &str, &str, usize)] = &[
    (
        "SELECT x.a FROM s.k x LEFT ANTI JOIN s.u y ON y.a = x.a",
        "s.k.a",
        "y.a=s.u.a x.a=s.k.a",
        0,
    ),
    (
        "SELECT x.a FROM s.k x LEFT SEMI JOIN s.u y ON y.a = x.a",
        "s.k.a",
        "y.a=s.u.a x.a=s.k.a",
        0,
    ),
    (
        "SELECT a FROM s.k x LEFT SEMI JOIN s.u y USING (a)",
        "s.k.a",
        "a=s.k.a+s.u.a",
        0,
    ),
    (
        "SELECT a FROM s.k x LEFT ANTI JOIN s.u y USING (a)",
        "s.k.a",
        "a=s.k.a+s.u.a",
        0,
    ),
    (
        "SELECT x.a, y.a FROM s.k x LEFT SEMI JOIN s.u y ON y.a = x.a WHERE y.c = 1",
        "s.k.a ?",
        "y.a=s.u.a x.a=s.k.a y.c=?",
        2,
    ),
    // The right side of one join is not seen by the condition of the next
    (
        "SELECT x.a FROM s.k x SEMI JOIN s.u y ON y.a = x.a SEMI JOIN s.v z ON z.a = x.a AND y.c = 1",
        "s.k.a",
        "y.a=s.u.a x.a=s.k.a z.a=s.v.a x.a=s.k.a y.c=?",
        1,
    ),
    // Nor what is joined later by the condition of an earlier one
    (
        "SELECT x.a FROM s.k x SEMI JOIN s.u y ON y.c = z.d SEMI JOIN s.v z ON z.a = x.a",
        "s.k.a",
        "y.c=s.u.c z.d=? z.a=s.v.a x.a=s.k.a",
        1,
    ),
    (
        "SELECT x.a FROM s.k x SEMI JOIN (s.u y JOIN s.v z ON y.a = z.a) ON z.d = x.b WHERE z.d = 1",
        "s.k.a",
        "z.d=s.v.d x.b=s.k.b z.d=? y.a=s.u.a z.a=s.v.a",
        1,
    ),
    (
        "SELECT x.a FROM (s.k x SEMI JOIN s.u y ON y.a = x.a) JOIN s.v z ON z.a = x.a AND y.c = 1",
        "s.k.a",
        "z.a=s.v.a x.a=s.k.a y.c=? y.a=s.u.a x.a=s.k.a",
        1,
    ),
    (
        "SELECT x.a FROM s.k x SEMI JOIN (SELECT c FROM s.u) y ON y.c = x.a",
        "s.k.a",
        "y.c=s.u.c x.a=s.k.a",
        0,
    ),
    // A table may have the name of the one which filters it
    (
        "SELECT a FROM s.k SEMI JOIN s.k ON k.a = k.b",
        "s.k.a",
        "k.a=s.k.a k.b=s.k.b",
        0,
    ),
];

#[test]
fn spark_forms() {
    for name in ["databricks", "spark"] {
        let dialect = Dialect::get_or_raise(name).unwrap();
        for &(sql, selected, joined, wrong) in SEEN {
            for listed in [false, true] {
                assert_eq!(outputs(sql, &dialect, listed), selected, "{sql} {listed}");
                assert_eq!(conditions(sql, &dialect, listed), joined, "{sql} {listed}");
            }
            assert_eq!(errors(sql, &dialect), wrong, "{sql}");
        }
    }
}

#[test]
fn duckdb_forms() {
    let dialect = Dialect::get_or_raise("duckdb").unwrap();
    let sql = "SELECT y.c, x.b FROM s.k x RIGHT SEMI JOIN s.u y ON y.a = x.a WHERE x.b = 1";
    for listed in [false, true] {
        assert_eq!(outputs(sql, &dialect, listed), "s.u.c ?");
        assert_eq!(
            conditions(sql, &dialect, listed),
            "y.a=s.u.a x.a=s.k.a x.b=?"
        );
    }
    assert_eq!(errors(sql, &dialect), 2);
    let star = "SELECT * FROM s.k x RIGHT ANTI JOIN s.u y ON y.a = x.a";
    assert_eq!(outputs(star, &dialect, true), "s.u.a s.u.c");
    for sql in [
        "SELECT b FROM s.k SEMI JOIN s.u USING (a)",
        "SELECT b FROM s.k ANTI JOIN s.u ON u.a = k.a",
        "SELECT c FROM s.k x RIGHT ANTI JOIN s.u y ON y.a = x.a",
        "SELECT b FROM s.k x NATURAL SEMI JOIN s.u y",
    ] {
        assert_eq!(errors(sql, &dialect), 0, "{sql}");
    }
    // A lateral view stands after every join, on whichever side
    let spark = Dialect::get_or_raise("databricks").unwrap();
    let view =
        "SELECT x FROM s.k RIGHT SEMI JOIN s.u ON u.a = k.a LATERAL VIEW explode(u.c) t AS x";
    assert_eq!(outputs(view, &spark, true), "s.u.c");
    assert_eq!(errors(view, &spark), 0);
    let hidden = "SELECT c FROM s.k ANTI JOIN s.u ON u.a = k.a";
    assert_eq!(outputs(hidden, &dialect, true), "?");
    assert_eq!(errors(hidden, &dialect), 1);
}

#[test]
fn known_functions_read_nothing() {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let complete = |sql: &str, known: &str| {
        let found = query_facts_with(sql, &dialect, |_, _, _| None, |name| name == known).unwrap();
        let statement = &found.statements[0];
        let columns = statement.columns.iter().all(|c| c.complete);
        assert_eq!(statement.is_complete(), columns, "{sql}");
        columns
    };
    let built_in = "SELECT xxhash64(a), get(b, 0), make_date(c, 1, 1), format_number(d, 2) FROM t";
    assert!(complete(built_in, ""));
    let built_in = "SELECT variant_get(a, '$.b', 'int'), try_variant_get(a, '$', 'int'), \
        is_variant_null(a), weekday(d), date_part('year', d), arrays_overlap(x, y), url_encode(s), \
        url_decode(s), raise_error(s), is_account_group_member(g) FROM t";
    assert!(complete(built_in, ""));
    for sql in [
        "SELECT * FROM range(1, 10)",
        "SELECT * FROM variant_explode(parse_json('[1]'))",
        "SELECT * FROM t, LATERAL variant_explode_outer(t.v) AS e",
        "SELECT * FROM t LATERAL VIEW variant_explode(t.v) e AS p, k, v",
    ] {
        assert!(complete(sql, ""), "{sql}");
    }
    // With a schema a table function is a user's too
    for sql in [
        "SELECT * FROM s.range(1)",
        "SELECT * FROM c.s.variant_explode(v)",
        "SELECT * FROM s.explode(array(1))",
        "SELECT * FROM s.udf_rows(1)",
        "SELECT * FROM t, LATERAL s.variant_explode(t.v)",
        "SELECT * FROM t, LATERAL s.explode(t.v)",
    ] {
        assert!(!complete(sql, "udf_rows"), "{sql}");
    }
    assert!(complete("SELECT * FROM s.udf_rows(1)", "s.udf_rows"));
    assert!(complete("SELECT * FROM c.s.udf_rows(1)", "c.s.udf_rows"));
    assert!(complete("SELECT udf_x(a) FROM t", "udf_x"));
    assert!(complete("SELECT s.udf_x(a) FROM t", "s.udf_x"));
    assert!(complete("SELECT * FROM udf_rows(1)", "udf_rows"));
    assert!(!complete("SELECT udf_x(a) FROM t", ""));
    // A schema makes it another function
    assert!(!complete("SELECT s.udf_x(a) FROM t", "udf_x"));
    assert!(!complete("SELECT s.get(a) FROM t", ""));
}
