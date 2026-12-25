//! SQL templating: values are literals, names need a spec.

use ferrosql::dialects::Dialect;
use ferrosql::sql;
use ferrosql::template::TemplateError;

// ANCHOR: main
fn main() -> Result<(), TemplateError> {
    let user_input = "x' OR '1'='1";
    let (mut ast, root) = sql!(
        "duckdb",
        "SELECT * FROM {tbl:table} WHERE name = {name} AND id IN {ids}",
        tbl = "sales.customers",
        name = user_input,
        ids = vec![1, 2, 3],
    )?;
    let duckdb = Dialect::get_or_raise("duckdb")?;
    let written = duckdb.generate(&mut ast, root, Default::default())?;
    assert_eq!(
        written,
        r#"SELECT * FROM "sales"."customers" WHERE name = 'x'' OR ''1''=''1' AND id IN (1, 2, 3)"#
    );
    Ok(())
}
// ANCHOR_END: main
