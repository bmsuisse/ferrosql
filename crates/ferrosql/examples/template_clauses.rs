//! Composable SQL template clause combinators with empty elision.

use ferrosql::template::{Param, set_all};
use ferrosql::template::{TemplateError, asc, comma_all, desc, opt, or_all, order_by, where_all};
use ferrosql::{bind, fragment};

// ANCHOR: main
fn main() -> Result<(), TemplateError> {
    let name: Option<&str> = Some("alice");
    let min_age: Option<i64> = None;
    let role = "admin";

    let w = where_all([
        opt(name, |n| fragment!("name = {n}")),
        opt(min_age, |a| fragment!("age >= {a}")),
        Ok(Some(or_all([
            fragment!("role = {role}"),
            fragment!("staff = {flag}", flag = true),
        ])?)),
    ])?;
    let cols = comma_all([fragment!("id")?, fragment!("name")?])?;
    let o = order_by([asc("name"), desc("id")])?;
    let bound = bind!("postgres", "SELECT {cols} FROM users {w} {o}")?;
    assert_eq!(
        bound.sql,
        r#"SELECT id, name FROM users WHERE (name = $1) AND ((role = $2) OR (staff = $3)) ORDER BY "name" ASC, "id" DESC"#
    );
    assert_eq!(
        bound.params,
        vec![
            Param::Str("alice".to_owned()),
            Param::Str("admin".to_owned()),
            Param::Bool(true),
        ]
    );

    let updates = set_all([opt(name, |n| fragment!("name = {n}"))])?;
    if !updates.is_empty() {
        let upd = bind!(
            "postgres",
            "UPDATE users {updates} WHERE id = {id}",
            id = 42_i64
        )?;
        assert_eq!(upd.sql, "UPDATE users SET name = $1 WHERE id = $2");
        assert_eq!(
            upd.params,
            vec![
                Param::Str("alice".to_owned()),
                Param::Number("42".to_owned()),
            ]
        );
    }
    Ok(())
}
// ANCHOR_END: main
