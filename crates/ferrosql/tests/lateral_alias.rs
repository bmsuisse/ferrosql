//! A name which may be an earlier alias of the select list is never certain.

use ferrosql::dialects::Dialect;
use ferrosql::facts::query_facts;
use ferrosql::parser::ParserOptions;
use ferrosql::partial_lineage::{OutputColumn, Unresolved, partial_lineage_of};

fn columns(sql: &str) -> Vec<OutputColumn> {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let (ast, statements) = dialect.parse(sql, ParserOptions::default()).unwrap();
    let statement = statements[0].unwrap();
    let found = partial_lineage_of(ast, statement, &dialect, |_, _, _| None);
    found.unwrap().columns
}

fn strings<T: ToString>(items: &[T]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

/// The candidates, projection and sources of the alias `column` may mean.
fn alias(column: &OutputColumn) -> (Vec<String>, usize, Vec<String>) {
    assert!(column.sources.is_empty(), "{:?}", column.sources);
    let found = column.unresolved.iter().find_map(|gap| match gap {
        Unresolved::LateralAlias {
            candidates,
            projection,
            sources,
            ..
        } => Some((candidates.clone(), *projection, strings(sources))),
        _ => None,
    });
    found.unwrap_or_else(|| panic!("{:?}", column.unresolved))
}

#[test]
fn an_alias_which_is_itself_unresolved_still_counts() {
    let sql = "WITH b2 AS (SELECT k FROM g.s) \
               SELECT f(b2.k) AS z, coalesce(b1.id, z.i) AS i, i AS id \
               FROM b2 LEFT JOIN g.t b1 ON b1.k = b2.k";
    let found = columns(sql);
    let expected = (
        vec!["g.t".to_owned()],
        1,
        vec!["g.t.id".to_owned(), "g.s.k".to_owned()],
    );
    assert_eq!(alias(&found[2]), expected);
}

#[test]
fn a_field_or_a_parameter_of_that_name_proves_nothing() {
    for sql in [
        "SELECT x.i AS i, i AS id FROM g.t",
        "SELECT f(q) AS z, z.i AS i, i AS id FROM g.t",
        "SELECT transform(a, i -> i + 1) AS i, i AS id FROM g.t",
    ] {
        alias(columns(sql).last().unwrap());
    }
    // A bare or qualified read of the source does
    for sql in [
        "SELECT i AS a, f(a) AS i, i AS id FROM g.t",
        "SELECT t.i AS a, f(a) AS i, i AS id FROM g.t",
    ] {
        let found = columns(sql);
        assert_eq!(strings(&found[2].sources), ["g.t.i"], "{sql}");
    }
}

#[test]
fn what_the_alias_cannot_tell_carries_over() {
    let sql = "SELECT (SELECT max(v) FROM g.s) AS i, i AS id FROM g.t";
    let found = columns(sql);
    alias(&found[1]);
    let ambiguous = found[1].unresolved.iter().any(|gap| {
        matches!(gap, Unresolved::Ambiguous { column, candidates }
            if column == "v" && candidates == &["g.s", "g.t"])
    });
    assert!(ambiguous, "{:?}", found[1].unresolved);
    let found = columns("SELECT (SELECT max(s.v) FROM g.s) AS i, i AS id FROM g.t");
    assert_eq!(alias(&found[1]).2, ["g.s.v"]);
}

#[test]
fn a_subquery_may_mean_an_alias_of_the_query_around() {
    let found = columns("SELECT a AS x, (SELECT max(x) FROM (SELECT 1 AS y) u) AS m FROM g.t");
    assert!(found[1].sources.is_empty() && !found[1].is_complete());
}

#[test]
fn query_facts_reads_what_the_alias_reads() {
    let dialect = Dialect::get_or_raise("databricks").unwrap();
    let sql = "SELECT (SELECT max(s.v) FROM g.s) AS i, x.i AS i2, i AS id FROM g.t";
    let found = query_facts(sql, &dialect, |_, _, _| None).unwrap();
    assert_eq!(
        strings(&found.statements[0].columns[2].reads),
        ["g.s", "g.t"]
    );
}
