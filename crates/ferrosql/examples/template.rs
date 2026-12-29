//! SQL templating: values are literals (or bound parameters with `bind!`), names need a spec.

use ferrosql::dialects::Dialect;
use ferrosql::render;
use ferrosql::template::{Param, TemplateError};
use ferrosql::{bind, fragment, sql};

// ANCHOR: main
fn main() -> Result<(), TemplateError> {
    let tbl = "sales.customers";
    let name = "x' OR '1'='1";
    let ids = vec![1, 2, 3];
    let (mut ast, root) = sql!(
        "duckdb",
        "SELECT * FROM {tbl:table} WHERE name = {name} AND id IN {ids}",
    )?;
    let duckdb = Dialect::get_or_raise("duckdb")?;
    let written = duckdb.generate(&mut ast, root, Default::default())?;
    assert_eq!(
        written,
        r#"SELECT * FROM "sales"."customers" WHERE name = 'x'' OR ''1''=''1' AND id IN (1, 2, 3)"#
    );

    let role = "admin";
    let cond = fragment!("name = {name} AND role = {role:l}")?;
    let bound = bind!("postgres", "SELECT * FROM {tbl:i} WHERE {cond}")?;
    assert_eq!(
        bound.sql,
        r#"SELECT * FROM "sales.customers" WHERE name = $1 AND role = 'admin'"#
    );
    assert_eq!(bound.params, vec![Param::Str(name.to_owned())]);

    let rendered = render!(
        "duckdb",
        "SELECT * FROM {tbl:table} WHERE name = {name}",
        tbl,
        name = "ok"
    )?;
    assert_eq!(
        rendered,
        r#"SELECT * FROM "sales"."customers" WHERE name = 'ok'"#
    );
    Ok(())
}
// ANCHOR_END: main
