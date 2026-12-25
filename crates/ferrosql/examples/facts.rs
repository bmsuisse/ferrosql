// ANCHOR: main
use std::error::Error;

use ferrosql::dialects::Dialect;
use ferrosql::facts::{StatementKind, query_facts};
use ferrosql::redact::redact_node;

fn main() -> Result<(), Box<dyn Error>> {
    let dialect = Dialect::get_or_raise("duckdb")?;
    let sql = "DELETE FROM carts WHERE owner IN (SELECT id FROM users WHERE mail = 'a@b.c')";
    // A schema only sharpens how columns resolve; the tables are the same without one
    let found = query_facts(sql, &dialect, |_, _, _| None)?;
    let [facts] = found.statements.as_slice() else {
        return Err("one statement".into());
    };

    let names = |tables: &[ferrosql::facts::TableRef]| -> Vec<String> {
        tables.iter().map(ToString::to_string).collect()
    };
    assert_eq!(facts.kind, StatementKind::Delete);
    assert_eq!(names(&facts.reads), ["carts", "users"]);
    assert_eq!(names(&facts.writes), ["carts"]);
    assert!(facts.is_complete(), "{:?}", facts.incomplete);

    for predicate in &facts.predicates {
        let written = redact_node(&found.ast, predicate.node, &dialect)?;
        println!("{} {written}", predicate.clause.as_str());
        assert!(!written.contains("a@b.c"));
    }
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
