//! A column list on a reference to a CTE, `FROM c AS r(b, a)`, renames by position.

use ferrosql::check::check;
use ferrosql::dialects::Dialect;
use ferrosql::facts::query_facts;
use ferrosql::join_lineage::join_lineage;
use ferrosql::output_schema::output_schema;
use ferrosql::partial_lineage::{TableSchema, partial_lineage};

const CTE: &str = "WITH c AS (SELECT x AS a, y AS b FROM s.t)";

fn databricks() -> Dialect {
    Dialect::get_or_raise("databricks").unwrap()
}

fn schema(_: Option<&str>, _: Option<&str>, _: &str) -> Option<TableSchema> {
    let columns = [("x", "int"), ("y", "string")];
    Some(TableSchema {
        columns: columns
            .map(|(n, t)| (n.to_owned(), Some(t.to_owned())))
            .to_vec(),
        complete: true,
    })
}

/// `(name, sources)` of every output; no output may have a gap.
fn sources(select: &str) -> Vec<(String, String)> {
    let dialect = databricks();
    let sql = format!("{CTE} {select}");
    let none = |_: Option<&str>, _: Option<&str>, _: &str| None;
    let found = partial_lineage(&sql, &dialect, none).unwrap();
    let columns = found.columns.into_iter();
    columns
        .map(|c| {
            assert!(c.is_complete(), "{select}: {:?}", c.unresolved);
            let sources: Vec<String> = c.sources.iter().map(ToString::to_string).collect();
            (c.name, sources.join(","))
        })
        .collect()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    let pairs = expected.iter();
    pairs.map(|&(a, b)| (a.to_owned(), b.to_owned())).collect()
}

#[test]
fn partial_lineage_renames_by_position() {
    let swapped = pairs(&[("a", "s.t.y"), ("b", "s.t.x")]);
    assert_eq!(sources("SELECT r.a, r.b FROM c AS r(b, a)"), swapped);
    assert_eq!(sources("SELECT a, b FROM c AS r(b, a)"), swapped);
    assert_eq!(
        sources("SELECT q FROM c AS r(p, q)"),
        pairs(&[("q", "s.t.y")])
    );
    // A short list renames the first columns only
    assert_eq!(
        sources("SELECT r.p, r.b FROM c AS r(p)"),
        pairs(&[("p", "s.t.x"), ("b", "s.t.y")])
    );
    assert_eq!(
        sources("SELECT * FROM c AS r(b, a)"),
        pairs(&[("b", "s.t.x"), ("a", "s.t.y")])
    );
    // On top of the list of the CTE itself
    let both = "WITH d(m, n) AS (SELECT x, y FROM s.t) SELECT r.m FROM d AS r(n, m)";
    let none = |_: Option<&str>, _: Option<&str>, _: &str| None;
    let found = partial_lineage(both, &databricks(), none).unwrap();
    assert_eq!(found.columns[0].sources[0].to_string(), "s.t.y");
}

#[test]
fn check_takes_the_new_names() {
    let sql = format!("{CTE} SELECT r.a, r.b, q FROM c AS r(b, a), c AS u(p, q)");
    assert_eq!(check(&sql, &databricks(), &[], schema), []);
}

#[test]
fn output_schema_types_follow_the_rename() {
    let sql = format!("{CTE} SELECT r.a, r.b FROM c AS r(b, a)");
    let found = output_schema(&sql, &databricks(), schema).unwrap();
    let types: Vec<_> = found
        .columns
        .iter()
        .map(|c| c.data_type.as_deref())
        .collect();
    assert_eq!(types, [Some("STRING"), Some("INT")]);
}

#[test]
fn join_lineage_follows_the_rename() {
    let sql = format!("CREATE TABLE s.u AS {CTE} SELECT r.a FROM c AS r(b, a)");
    let found = join_lineage(&[&sql], &databricks(), |_, _, _| None).unwrap();
    assert_eq!(found[0].sources[0].to_string(), "s.t.y");
}

#[test]
fn query_facts_resolves_predicates_through_the_rename() {
    let sql = format!("{CTE} SELECT r.a FROM c AS r(b, a) WHERE r.b = 1");
    let found = query_facts(&sql, &databricks(), |_, _, _| None).unwrap();
    let statement = &found.statements[0];
    assert!(statement.columns[0].complete);
    assert_eq!(statement.predicates[0].columns[0].sources[0].column, "x");
}
