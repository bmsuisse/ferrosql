// ANCHOR: main
use std::error::Error;

use ferrosql::ast::{Kind, Value};
use ferrosql::dialects::Dialect;
use ferrosql::expressions::Name;

fn main() -> Result<(), Box<dyn Error>> {
    let dialect = Dialect::get_or_raise("")?;
    let (mut ast, root) = dialect.parse_one(
        "SELECT a, b + 1 AS c FROM t WHERE a > 0",
        Default::default(),
    )?;

    let columns: Vec<_> = ast
        .walk(root, true)
        .filter(|&node| ast.is_any(node, &[Kind::Column]))
        .map(|node| ast.output_name(node).to_owned())
        .collect();
    assert_eq!(columns, ["a", "b", "a"]);

    // Edit in place: swap `b + 1` for the column `d`
    let add = ast.find(root, &[Kind::Add], true).ok_or("no sum")?;
    let column = ast.column(Name::Str("d"), [None; 3], &[], None, true)?;
    ast.replace(add, Value::Node(column));

    let sql = dialect.generate(&mut ast, root, Default::default())?;
    assert_eq!(sql, "SELECT a, d AS c FROM t WHERE a > 0");
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
