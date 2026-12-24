//! Runs a query against tables in memory and prints its plan and result.
//!
//! `cargo run -p ferrosql-core --example execute`

use ferrosql_core::dialects::Dialect;
use ferrosql_core::executor::{Data, ExecuteOptions, Value, execute};
use ferrosql_core::parser::ParserOptions;
use ferrosql_core::planner::Plan;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (mut ast, root) = Dialect::get_or_raise("")?.parse_one(
        "SELECT t.g, SUM(t.n) AS total FROM t AS t GROUP BY t.g ORDER BY total",
        ParserOptions::default(),
    )?;
    let plan = Plan::new(&mut ast, root)?;
    println!("{}", plan.to_s(&mut ast)?);

    let rows = [("a", 3), ("b", 1), ("a", 4)]
        .map(|(g, n)| vec![("g".into(), g.into()), ("n".into(), Value::Int(n))]);
    let options = ExecuteOptions {
        tables: vec![("t".into(), Data::Records(rows.into()))],
        ..ExecuteOptions::default()
    };
    let result = execute(
        "SELECT g, SUM(n) AS total FROM t GROUP BY g ORDER BY total",
        options,
    )?;
    println!("{result}");
    Ok(())
}
