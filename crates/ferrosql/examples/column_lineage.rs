// ANCHOR: main
use std::error::Error;

use ferrosql::dialects::Dialect;
use ferrosql::lineage::{Options, lineage};
use ferrosql::optimizer::schema::MappingSchema;

fn main() -> Result<(), Box<dyn Error>> {
    let dialect = Dialect::get_or_raise("")?;
    let mut schema = MappingSchema::empty(dialect.clone())?;
    let graph = lineage(
        Some("total"),
        "SELECT SUM(o.amount) AS total FROM orders AS o",
        &mut schema,
        &dialect,
        Options::default(),
    )?;

    let (_, root) = graph.roots[0];
    let names: Vec<_> = graph
        .walk(root)
        .into_iter()
        .map(|node| graph.nodes[node].name.as_str())
        .collect();
    assert_eq!(names, ["total", "o.amount"]);
    Ok(())
}
// ANCHOR_END: main

#[test]
fn runs() {
    main().unwrap();
}
