// ANCHOR: main
use std::error::Error;

use ferrosql::dialects::Dialect;
use ferrosql::transpile;

fn main() -> Result<(), Box<dyn Error>> {
    let sql = transpile(
        "SELECT TOP 5 name FROM users",
        "tsql",
        "postgres",
        Default::default(),
        Default::default(),
    )?;
    assert_eq!(sql, ["SELECT name FROM users LIMIT 5"]);

    let mysql = Dialect::get_or_raise("mysql")?;
    let postgres = Dialect::get_or_raise("postgres")?;
    let (mut ast, root) = mysql.parse_one("SELECT IFNULL(a, 0) FROM t", Default::default())?;
    let tree = postgres.generate(&mut ast, root, Default::default())?;
    assert_eq!(tree, "SELECT COALESCE(a, 0) FROM t");

    println!("{}", sql[0]);
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
