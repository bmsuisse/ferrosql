//! Port of `sqlglot/generators/drill.py`.

use super::GeneratorPort;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::errors::SqlglotError;
use crate::generator::{Generator, Sql, SqlFn};
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

/// `Drill.DATE_FORMAT` and `Drill.DATEINT_FORMAT`.
const DATE_FORMAT: &str = "'yyyy-MM-dd'";
const DATEINT_FORMAT: &str = "'yyyyMMdd'";

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::ByteString => bytestring,
        Kind::ILike => ilike,
        Kind::Escape => escape,
        _ => return None,
    };
    Some(method)
}

// py: generators/drill.py::DrillGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::CurrentTimestamp => |_, _| Ok("CURRENT_TIMESTAMP".to_owned()),
        Kind::Create => |g, id| {
            let steps = [transforms::move_schema_columns_to_partitioned_by as transforms::Transform];
            transforms::preprocess(g, id, &steps, None)
        },
        Kind::DateAdd => |g, id| date_add(g, id, "DATE_ADD"),
        Kind::DateSub => |g, id| date_add(g, id, "DATE_SUB"),
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::DateToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("CAST(TO_DATE({this}, {DATEINT_FORMAT}) AS INT)"))
        },
        Kind::DiToDate => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("TO_DATE(CAST({this} AS VARCHAR), {DATEINT_FORMAT})"))
        },
        Kind::If => |g, id| {
            let args = ["this", "true", "false"].map(|key| g.ast.get(id, key).clone());
            Ok(format!("`IF`({})", g.format_args(&args, ", ")?))
        },
        Kind::Levenshtein => |g, id| {
            let names = ["ins_cost", "del_cost", "sub_cost", "max_dist"];
            helpers::unsupported_args(g, id, &names)?;
            helpers::rename_func(g, id, "LEVENSHTEIN_DISTANCE")
        },
        Kind::PartitionedByProperty => {
            |g, id| Ok(format!("PARTITION BY {}", g.sql_key(id, "this")?))
        }
        Kind::StrPosition => {
            |g, id| helpers::strposition_sql(g, id, helpers::StrPosition::default())
        }
        Kind::StrToDate => str_to_date,
        Kind::StrToTime => |g, id| formatted(g, id, "TO_TIMESTAMP"),
        Kind::TimeStrToDate => |g, id| {
            let Some(this) = g.ast.child(id, "this") else {
                return Err(SqlglotError::Value("SQL cannot be None".to_owned()));
            };
            let cast = helpers::cast(&mut g.ast, this, DType::DATE)?;
            g.sql(cast)
        },
        Kind::TimeStrToTime => |g, id| helpers::timestrtotime_sql(g, id, false),
        Kind::TimeToStr => |g, id| formatted(g, id, "TO_CHAR"),
        Kind::ToChar => Generator::function_fallback_sql,
        Kind::TryCast => helpers::no_trycast_sql,
        Kind::TsOrDsAdd => |g, id| {
            let this = g.sql_key(id, "this")?;
            let unit = g.ast.create(Kind::Var, [("this", "DAY".into())]);
            let pairs = [
                ("this", g.ast.get(id, "expression").clone()),
                ("unit", unit.into()),
            ];
            let interval = g.ast.create(Kind::Interval, pairs);
            let interval = g.sql(interval)?;
            Ok(format!("DATE_ADD(CAST({this} AS DATE), {interval})"))
        },
        Kind::TsOrDiToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!(
                "CAST(SUBSTR(REPLACE(CAST({this} AS VARCHAR), '-', ''), 1, 8) AS INT)"
            ))
        },
        _ => return None,
    };
    Some(entry)
}

// py: generators/mysql.py::date_add_sql
fn date_add(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
    let pairs = [
        ("this", g.ast.get(id, "expression").clone()),
        ("unit", unit.into()),
    ];
    let interval = g.ast.create(Kind::Interval, pairs);
    let this = g.ast.get(id, "this").clone();
    g.func(name, &[this, interval.into()])
}

/// `self.func(name, e.this, self.format_time(e))`.
fn formatted(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let format = helpers::generator_format_time(g, id)?;
    let this = g.ast.get(id, "this").clone();
    g.func(name, &[this, format.into()])
}

// py: generators/drill.py::_str_to_date
fn str_to_date(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let format = helpers::generator_format_time(g, id)?;
    if format.as_deref() == Some(DATE_FORMAT) {
        let parsed = helpers::maybe_parse(&mut g.ast, &this)?;
        let cast = helpers::cast(&mut g.ast, parsed, DType::DATE)?;
        return g.sql(cast);
    }
    g.func("TO_DATE", &[this.into(), format.into()])
}

// py: generators/drill.py::DrillGenerator.bytestring_sql
fn bytestring(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "is_bytes") {
        let text = g.ast.this(id).as_str().unwrap_or_default().to_owned();
        let literal = g.ast.string(&text);
        return g.sql(literal);
    }
    // py: generator.py::Generator.bytestring_sql, with `BYTE_STRING_FUNCTION`
    let this = g.sql_key(id, "this")?;
    let mut hex = String::new();
    for c in this.chars() {
        let byte = u8::try_from(c).map_err(|_| {
            SqlglotError::Value("'latin-1' codec can't encode character".to_owned())
        })?;
        hex.push_str(&format!("{byte:02x}"));
    }
    g.func("UNHEX", &[format!("'{hex}'").into()])
}

fn quantified(g: &Generator, id: NodeId) -> bool {
    g.ast
        .child(id, "expression")
        .is_some_and(|e| g.ast.is_any(e, &[Kind::All, Kind::Any]))
}

// py: generators/drill.py::DrillGenerator.ilike_sql
fn ilike(g: &mut Generator, id: NodeId) -> Sql {
    if quantified(g, id) {
        return g.like_sql(id);
    }
    ilike_func(g, id, Value::None)
}

// py: generators/drill.py::DrillGenerator.escape_sql
fn escape(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(this) = g.ast.child(id, "this")
        && g.ast.is(this, Kind::ILike)
        && !quantified(g, this)
    {
        let escape = g.ast.get(id, "expression").clone();
        return ilike_func(g, this, escape);
    }
    g.escape_sql(id)
}

// py: generators/drill.py::DrillGenerator._ilike_func_sql
fn ilike_func(g: &mut Generator, id: NodeId, escape: Value) -> Sql {
    let this = g.ast.get(id, "this").clone();
    let expression = g.ast.get(id, "expression").clone();
    let ilike = g.func("ILIKE", &[this, expression, escape])?;
    Ok(match g.flag(id, "negate") {
        true => format!("NOT {ilike}"),
        false => ilike,
    })
}
