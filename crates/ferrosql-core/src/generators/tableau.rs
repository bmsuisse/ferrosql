//! Port of `sqlglot/generators/tableau.py`, the worked example of a dialect generator.

use super::GeneratorPort;
use crate::ast::{Kind, NodeId, Value};
use crate::generator::{Generator, Sql, SqlFn};
use crate::not_ported;

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Count => count,
        Kind::If => if_then,
        _ => return None,
    })
}

// py: generators/tableau.py::TableauGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        // `Coalesce` is `rename_func`, which the generated table records
        Kind::Select => select,
        _ => return None,
    })
}

// py: transforms.py::eliminate_distinct_on
fn select(generator: &mut Generator, id: NodeId) -> Sql {
    let distinct_on = generator
        .ast
        .child(id, "distinct")
        .and_then(|distinct| generator.ast.child(distinct, "on"));
    if distinct_on.is_some_and(|on| generator.ast.is(on, Kind::Tuple)) {
        return Err(not_ported("transforms.py::eliminate_distinct_on"));
    }
    generator.select_sql(id)
}

// py: generators/tableau.py::TableauGenerator.if_sql
fn if_then(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.sql_key(id, "this")?;
    let then = generator.sql_key(id, "true")?;
    let other = generator.sql_key(id, "false")?;
    Ok(format!("IF {this} THEN {then} ELSE {other} END"))
}

// py: generators/tableau.py::TableauGenerator.count_sql
fn count(generator: &mut Generator, id: NodeId) -> Sql {
    let this = generator.ast.this(id).clone();
    match this.as_node() {
        Some(distinct) if generator.ast.is(distinct, Kind::Distinct) => {
            let args: Vec<Value> = generator.ast.expressions(distinct).to_vec();
            generator.func("COUNTD", &args)
        }
        _ => generator.func("COUNT", &[this]),
    }
}
