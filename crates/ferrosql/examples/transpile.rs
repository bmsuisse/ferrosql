// ANCHOR: main
use ferrosql::errors::SqlglotError;
use ferrosql::transpile;

fn main() -> Result<(), SqlglotError> {
    let sql = transpile(
        "SELECT DATE_ADD(d, 7) AS due FROM t",
        "databricks",
        "duckdb",
        Default::default(),
        Default::default(),
    )?;
    assert_eq!(
        sql,
        ["SELECT CAST(d AS DATE) + INTERVAL 7 DAY AS due FROM t"]
    );
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
