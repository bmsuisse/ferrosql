// ANCHOR: main
use std::error::Error;

use ferrosql::dialects::Dialect;
use ferrosql::partial_lineage::{TableSchema, partial_lineage};

fn main() -> Result<(), Box<dyn Error>> {
    let dialect = Dialect::get_or_raise("databricks")?;
    // What you know about a table; `None` for one you do not.
    let schema = |_catalog: Option<&str>, _db: Option<&str>, table: &str| {
        (table == "items").then(|| TableSchema {
            columns: vec![
                ("sku".to_owned(), Some("STRING".to_owned())),
                ("info".to_owned(), None),
            ],
            complete: true,
        })
    };
    let sql =
        "SELECT i.*, price, i.info.level FROM s.items AS i JOIN s.prices AS p ON i.sku = p.sku
               JOIN s.other AS o ON o.sku = i.sku";
    let found = partial_lineage(sql, &dialect, schema)?;

    let lines: Vec<String> = found
        .columns
        .iter()
        .map(|column| {
            let sources: Vec<String> = column.sources.iter().map(ToString::to_string).collect();
            let gaps: Vec<String> = column.unresolved.iter().map(ToString::to_string).collect();
            format!(
                "{}: [{}] [{}]",
                column.name,
                sources.join(", "),
                gaps.join(", ")
            )
        })
        .collect();
    assert_eq!(
        lines,
        [
            "sku: [s.items.sku] []",
            "info: [s.items.info] []",
            "price: [] [column 'price' is ambiguous between s.prices, s.other]",
            "level: [s.items.info.level] []",
        ]
    );
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
