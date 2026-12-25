// ANCHOR: main
use std::error::Error;

use ferrosql::dialects::Dialect;
use ferrosql::join_lineage::join_lineage;
use ferrosql::output_schema::output_schema;
use ferrosql::partial_lineage::TableSchema;

fn main() -> Result<(), Box<dyn Error>> {
    let dialect = Dialect::get_or_raise("duckdb")?;
    let schema = |_: Option<&str>, _: Option<&str>, table: &str| {
        (table == "sales").then(|| TableSchema {
            columns: vec![("qty".to_owned(), Some("INT".to_owned()))],
            complete: true,
        })
    };

    let found = output_schema("SELECT sum(qty) AS total FROM sales", &dialect, schema)?;
    assert_eq!(found.columns[0].name, "total");
    assert_eq!(found.columns[0].data_type.as_deref(), Some("BIGINT"));
    assert!(found.complete);

    // One string per file, say; their order does not matter
    let scripts = [
        "CREATE VIEW report AS SELECT total FROM totals",
        "CREATE TABLE totals AS SELECT sum(qty) AS total FROM sales",
    ];
    let found = join_lineage(&scripts, &dialect, schema)?;
    assert_eq!(found[0].table.name, "report");
    assert_eq!(found[0].sources[0].to_string(), "sales.qty");
    assert!(found[0].is_complete());
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
