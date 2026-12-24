//! Port of `sqlglot/generators/dax.py`.

use super::GeneratorPort;
use crate::ast::{Kind, NodeId};
use crate::generator::{Expressions, Generator, Sql, SqlFn};

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

fn method(kind: Kind) -> Option<SqlFn> {
    match kind {
        Kind::Concat => Some(concat),
        _ => None,
    }
}

// py: generators/dax.py::DAXGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::Is => |g, id| {
            let this = g.ast.this(id).clone();
            g.func("ISBLANK", &[this])
        },
        Kind::Null => |_, _| Ok("BLANK()".to_owned()),
        _ => return None,
    };
    Some(entry)
}

// py: generators/dax.py::DAXGenerator.concat_sql
fn concat(g: &mut Generator, id: NodeId) -> Sql {
    let args = Expressions {
        sep: " & ",
        flat: true,
        ..Default::default()
    };
    g.expressions(id, args)
}
