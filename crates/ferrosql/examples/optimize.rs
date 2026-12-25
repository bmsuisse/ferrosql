// ANCHOR: main
use std::error::Error;

use ferrosql::dialects::Dialect;
use ferrosql::optimizer::schema::{Mapping, MappingSchema};
use ferrosql::optimizer::{Options, optimize};

fn main() -> Result<(), Box<dyn Error>> {
    let dialect = Dialect::get_or_raise("")?;
    let tables = Mapping::from_iter([("x", Mapping::from_iter([("a", "INT".into())]))]);
    let mut schema = MappingSchema::from_mapping(tables, dialect.clone(), true)?;

    let (mut ast, root) =
        dialect.parse_one("SELECT a FROM (SELECT * FROM x) AS y", Default::default())?;
    let root = optimize(&mut ast, root, &dialect, &mut schema, Options::default())?;

    let sql = dialect.generate(&mut ast, root, Default::default())?;
    assert_eq!(sql, r#"SELECT "x"."a" AS "a" FROM "x" AS "x""#);
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
