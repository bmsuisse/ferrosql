//! Port of `sqlglot/generators/dune.py`.

use super::GeneratorPort;
use crate::ast::{Kind, NodeId};
use crate::generator::{Generator, Sql, SqlFn};

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    ..GeneratorPort::NONE
};

fn method(kind: Kind) -> Option<SqlFn> {
    match kind {
        Kind::HexString => Some(hexstring_sql),
        _ => None,
    }
}

// py: generators/dune.py::DuneGenerator.hexstring_sql
fn hexstring_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "is_character") {
        return g.hexstring_sql(id);
    }
    Ok(format!("0x{}", g.ast.this(id).as_str().unwrap_or("")))
}
