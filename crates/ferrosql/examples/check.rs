// ANCHOR: main
use std::error::Error;

use ferrosql::check::check;
use ferrosql::dialects::Dialect;
use ferrosql::partial_lineage::TableSchema;

fn main() -> Result<(), Box<dyn Error>> {
    let dialect = Dialect::get_or_raise("duckdb")?;
    // `None` is a table which does not exist, `TableSchema::default()` one of unknown columns.
    let schema = |_catalog: Option<&str>, _db: Option<&str>, table: &str| {
        (table == "items").then(|| TableSchema {
            columns: vec![("sku".to_owned(), None), ("price".to_owned(), None)],
            complete: true,
        })
    };
    let sql = "SELECT sku, prise FROM items JOIN itemz ON true";
    let found = check(sql, &dialect, &["items".to_owned()], schema);

    let lines: Vec<String> = found
        .iter()
        .map(|d| {
            let text = &sql[d.span.clone()];
            format!("{} `{text}` {:?}", d.kind.as_str(), d.suggestions)
        })
        .collect();
    // `prise` could be a column of the unknown `itemz`, so only the table is reported
    assert_eq!(lines, [r#"unknown_table `itemz` ["items"]"#]);
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
