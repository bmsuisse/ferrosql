//! Paths which users depend on: this stops compiling if one goes.

use ferrosql::check::{check, check_tables};
use ferrosql::dialects::Dialect;
use ferrosql::facts::{function_matches, query_facts, query_facts_with};
use ferrosql::format::format_sql;
use ferrosql::partial_lineage::{TableSchema, partial_lineage, partial_lineage_of};
use ferrosql::redact::{fingerprint, redact};

#[test]
fn the_entry_points_are_exported() {
    let none = |_: Option<&str>, _: Option<&str>, _: &str| None::<TableSchema>;
    let dialect = Dialect::get_or_raise("").unwrap();
    let sql = "SELECT a FROM t";
    let (ast, statements) = dialect.parse(sql, Default::default()).unwrap();
    let root = statements[0].unwrap();
    check(sql, &dialect, &[], none);
    check_tables(sql, &dialect, &[]);
    let _ = query_facts(sql, &dialect, none);
    let _ = query_facts_with(sql, &dialect, none, |_| false);
    let _ = partial_lineage(sql, &dialect, none);
    let _ = partial_lineage_of(ast, root, &dialect, none);
    assert!(function_matches(&["count"], "COUNT"));
    assert!(format_sql(sql, &dialect, &Default::default()).is_ok());
    assert!(redact(sql, &dialect).is_ok());
    assert!(fingerprint(sql, &dialect).is_ok());
}
