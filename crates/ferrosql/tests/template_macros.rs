use ferrosql::dialects::Dialect;
use ferrosql::template::{Param, TemplateError};
use ferrosql::{bind, fragment, render, sql};

#[test]
#[cfg(feature = "macros")]
fn inline_shorthand_explicit_and_mixed() -> Result<(), TemplateError> {
    let tbl = "sales.customers";
    let name = "O'Reilly";
    let ids = vec![1_i64, 2, 3];

    // 1. Inline capture (like Python t-strings / Rust format!)
    let (mut ast, root) = sql!(
        "duckdb",
        "SELECT * FROM {tbl:table} WHERE name = {name} AND id IN {ids}",
    )?;
    let duckdb = Dialect::get_or_raise("duckdb")?;
    assert_eq!(
        duckdb.generate(&mut ast, root, Default::default())?,
        r#"SELECT * FROM "sales"."customers" WHERE name = 'O''Reilly' AND id IN (1, 2, 3)"#
    );

    // 2. Shorthand variable list
    assert_eq!(
        render!(
            "postgres",
            "SELECT * FROM {tbl:table} WHERE name = {name}",
            tbl,
            name
        )?,
        r#"SELECT * FROM "sales"."customers" WHERE name = 'O''Reilly'"#
    );

    // 3. Explicit key = expr and mixed
    assert_eq!(
        render!(
            "postgres",
            r#"SELECT * FROM {tbl:table} WHERE name = {who}"#,
            tbl,
            who = "alice",
        )?,
        r#"SELECT * FROM "sales"."customers" WHERE name = 'alice'"#
    );

    // 4. Raw string literal
    assert_eq!(
        render!("duckdb", r#"SELECT '{{lit}}', {name} FROM {tbl:table}"#)?,
        r#"SELECT '{lit}', 'O''Reilly' FROM "sales"."customers""#
    );

    // 5. Repeated slot evaluated exactly once
    let mut calls = 0;
    let mut next_val = || {
        calls += 1;
        "x"
    };
    let repeated = render!("duckdb", "SELECT {v}, {v}", v = next_val())?;
    assert_eq!(repeated, "SELECT 'x', 'x'");
    assert_eq!(calls, 1);

    Ok(())
}

#[test]
#[cfg(feature = "macros")]
fn bind_and_fragments() -> Result<(), TemplateError> {
    let tbl = "users";
    let user = "'; DROP TABLE users; --";
    let status = "active";
    let cond = fragment!("name = {user} AND status = {status:l}")?;
    let bound = bind!("postgres", "SELECT * FROM {tbl:i} WHERE {cond:q}")?;
    assert_eq!(
        bound.sql,
        r#"SELECT * FROM "users" WHERE name = $1 AND status = 'active'"#
    );
    assert_eq!(bound.params, vec![Param::Str(user.to_owned())]);
    Ok(())
}

#[test]
fn question_mark_propagates_from_arg_expr() -> Result<(), TemplateError> {
    fn maybe_name() -> Result<&'static str, TemplateError> {
        Ok("bob")
    }
    let out = render!("duckdb", "SELECT {n}", n = maybe_name()?)?;
    assert_eq!(out, "SELECT 'bob'");
    Ok(())
}

#[test]
#[cfg(not(feature = "macros"))]
fn macro_rules_fallback_works() -> Result<(), TemplateError> {
    let tbl = "users";
    let name = "O'Reilly";
    let cond = fragment!("name = {name}", name)?;
    let bound = bind!(
        "postgres",
        "SELECT * FROM {tbl:i} WHERE {cond:q}",
        tbl,
        cond
    )?;
    assert_eq!(bound.sql, r#"SELECT * FROM "users" WHERE name = $1"#);
    assert_eq!(bound.params, vec![Param::Str(name.to_owned())]);
    Ok(())
}
