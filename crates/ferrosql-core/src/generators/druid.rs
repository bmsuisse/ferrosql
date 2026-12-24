//! Port of `sqlglot/generators/druid.py`.

use super::GeneratorPort;
use crate::ast::Kind;
use crate::dialects::helpers;
use crate::generator::{Expressions, SqlFn};

pub const PORT: GeneratorPort = GeneratorPort {
    transform,
    ..GeneratorPort::NONE
};

// py: generators/druid.py::DruidGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::CurrentTimestamp => |_, _| Ok("CURRENT_TIMESTAMP".to_owned()),
        Kind::Mod => helpers::mod_func_sql,
        Kind::Array => |g, id| {
            let items = g.expressions(id, Expressions::default())?;
            Ok(format!("ARRAY[{items}]"))
        },
        _ => return None,
    };
    Some(entry)
}
