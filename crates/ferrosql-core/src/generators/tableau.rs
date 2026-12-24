//! Port of `sqlglot/generators/tableau.py`, the worked example of a dialect generator.

use super::GeneratorPort;
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::generator::{Generator, Sql, SqlFn};
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Count => count,
        Kind::If => if_then,
        Kind::StrPosition => strposition,
        _ => return None,
    })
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

// py: generators/tableau.py::TableauGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::Select => {
            |g, id| transforms::preprocess(g, id, &[transforms::eliminate_distinct_on], None)
        }
        _ => return None,
    };
    Some(entry)
}

// py: generators/tableau.py::TableauGenerator.strposition_sql
fn strposition(generator: &mut Generator, id: NodeId) -> Sql {
    let has_occurrence = generator.ast[id].args.contains_key("occurrence");
    let options = helpers::StrPosition {
        func_name: if has_occurrence { "FINDNTH" } else { "FIND" },
        supports_occurrence: has_occurrence,
        ..Default::default()
    };
    helpers::strposition_sql(generator, id, options)
}
