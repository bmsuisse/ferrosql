// ANCHOR: main
use std::error::Error;

use ferrosql::dialects::Dialect;
use ferrosql::generator::GeneratorOptions;

fn main() -> Result<(), Box<dyn Error>> {
    let duckdb = Dialect::get_or_raise("duckdb")?;

    // The tree lives in an arena, `ast`; `root` is the id of its top node
    let (mut ast, root) = duckdb.parse_one("SELECT a FROM t WHERE a > 1", Default::default())?;

    let pretty = GeneratorOptions {
        pretty: true,
        ..Default::default()
    };
    let sql = duckdb.generate(&mut ast, root, pretty)?;
    assert_eq!(sql, "SELECT\n  a\nFROM t\nWHERE\n  a > 1");

    assert!(duckdb.parse_one("SELECT (1", Default::default()).is_err());
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
