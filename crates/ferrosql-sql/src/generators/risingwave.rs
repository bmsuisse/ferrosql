//! Port of `sqlglot/generators/risingwave.py`.

use super::GeneratorPort;
use super::postgres;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::generator::{Generator, Sql, SqlFn};

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::ComputedColumnConstraint => Generator::computedcolumnconstraint_sql,
        Kind::DataType => datatype,
        _ => return None,
    };
    Some(method)
}

// py: generators/risingwave.py::RisingWaveGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::FileFormatProperty => |g, id| Ok(format!("FORMAT {}", g.sql_key(id, "this")?)),
        _ => return None,
    };
    Some(entry)
}

// py: generators/risingwave.py::RisingWaveGenerator.datatype_sql
fn datatype(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.this(id).as_dtype() == Some(DType::MAP)
        && let [Value::Node(key), Value::Node(value)] = *g.ast.expressions(id)
    {
        let key = g.sql(key)?;
        return Ok(format!("MAP({key}, {})", g.sql(value)?));
    }
    postgres::datatype(g, id)
}
