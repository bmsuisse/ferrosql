// ANCHOR: main
use std::error::Error;

use ferrosql::ast::Kind;
use ferrosql::dialects::Dialect;
use ferrosql::redact::{RedactError, fingerprint, redact, redact_node};

fn main() -> Result<(), Box<dyn Error>> {
    let dialect = Dialect::get_or_raise("databricks")?;
    let sql = "SELECT name FROM patients WHERE ssn = '123-45-6789' AND site IN (1, 2) -- for Ann";

    assert_eq!(
        redact(sql, &dialect)?,
        "SELECT name FROM patients WHERE ssn = ? AND site IN (?)"
    );

    // The same query with other values has the same fingerprint
    let one = fingerprint(sql, &dialect)?;
    let other = "select name from patients where ssn = 'x' and site in (7)";
    assert_eq!(fingerprint(other, &dialect)?, one);
    assert!(one.digest.starts_with("v1:"));

    // One node of a parsed tree, which stays as it is
    let (ast, root) = dialect.parse_one(sql, Default::default())?;
    let condition = ast.find(root, &[Kind::EQ], true).ok_or("no condition")?;
    assert_eq!(redact_node(&ast, condition, &dialect)?, "ssn = ?");

    // What cannot be redacted is an error, never a partial result
    assert_eq!(
        redact("VACUUM t RETAIN 168 HOURS", &dialect),
        Err(RedactError::Command)
    );
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
