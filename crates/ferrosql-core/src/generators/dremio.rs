//! Port of `sqlglot/generators/dremio.py`.

use super::GeneratorPort;
use crate::ast::{DType, Kind, NodeId};
use crate::dialects::helpers;
use crate::generator::{Generator, GeneratorHooks, Sql, SqlFn};

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["cast_sql"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.cast_sql = cast;
}

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::DataType => datatype,
        Kind::Version => version,
        _ => return None,
    };
    Some(method)
}

// py: generators/dremio.py::DremioGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::TimeToStr => |g, id| {
            let format = helpers::generator_format_time(g, id)?;
            let this = g.ast.get(id, "this").clone();
            g.func("TO_CHAR", &[this, format.into()])
        },
        Kind::TryCast => helpers::no_trycast_sql,
        Kind::DateAdd => |g, id| date_delta(g, id, "DATE_ADD"),
        Kind::DateSub => |g, id| date_delta(g, id, "DATE_SUB"),
        Kind::RegexpSplit => |g, id| {
            let args =
                ["this", "expression", "mode", "limit"].map(|key| g.ast.get(id, key).clone());
            g.func("REGEXP_SPLIT", &args)
        },
        _ => return None,
    };
    Some(entry)
}

// py: generators/dremio.py::_date_delta_sql
fn date_delta(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let unit = g.ast.text(id, "unit").to_uppercase();
    if unit.is_empty() || unit == "DAY" {
        let args = ["this", "expression"].map(|key| g.ast.get(id, key).clone());
        return g.func(name, &args);
    }
    let this = g.sql_key(id, "this")?;
    let expression = g.sql_key(id, "expression")?;
    Ok(format!("{name}({this}, CAST({expression} AS INTERVAL {unit}))"))
}

// py: generators/dremio.py::DremioGenerator.version_sql
fn version(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.text(id, "kind") == "AS OF" {
        let name = g.ast.name(id);
        let this = match name {
            "VERSION" => "SNAPSHOT",
            other => other,
        }
        .to_owned();
        let expression = g.sql_key(id, "expression")?;
        return Ok(format!("AT {this} {expression}"));
    }
    g.unsupported("Range time travel is not supported in Dremio")?;
    g.version_sql(id)
}

// py: generators/dremio.py::DremioGenerator.datatype_sql
fn datatype(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.is_type(id, &[DType::TIMESTAMPTZ, DType::TIMESTAMPLTZ]) {
        g.unsupported("Dremio does not support time-zone-aware TIMESTAMP")?;
    }
    g.datatype_sql(id)
}

// py: generators/dremio.py::DremioGenerator.cast_sql
fn cast(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    if g.ast.is_type(id, &[DType::DATE])
        && let Some(at) = g.ast.child(id, "this")
        && g.ast.is(at, Kind::AtTimeZone)
        && let Some(now) = g.ast.child(at, "this")
        && g.ast.is(now, Kind::CurrentTimestamp)
        && let Some(zone) = g.ast.child(at, "zone")
        && g.ast.is(zone, Kind::Literal)
        && g.ast.text(at, "zone").to_uppercase() == "UTC"
    {
        return Ok("CURRENT_DATE_UTC".to_owned());
    }
    g.cast_sql_base(id, safe_prefix)
}
