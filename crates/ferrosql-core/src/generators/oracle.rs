//! Port of `sqlglot/generators/oracle.py`.

use super::GeneratorPort;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, StrPosition};
use crate::errors::SqlglotError;
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};
use crate::transforms::{self, preprocess};

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["_extremum_coalesce_sql"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.extremum_coalesce_sql = extremum_coalesce;
}

// py: generators/oracle.py::OracleGenerator._extremum_coalesce_sql
/// COALESCE rejects mixed types; NVL converts like LEAST/GREATEST, keyed on its first argument.
fn extremum_coalesce(g: &mut Generator, args: &[Value]) -> Sql {
    let mut args = args.iter().rev();
    let mut result = args.next().cloned().unwrap_or(Value::None);
    for arg in args {
        result = Value::Str(g.func("NVL", &[arg.clone(), result])?);
    }
    g.sql_value(&result)
}

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::Coalesce => |g, id| {
            let name = match g.flag(id, "is_nvl") {
                true => "NVL",
                false => "COALESCE",
            };
            g.rename_func_sql(name, id)
        },
        Kind::ColumnDef => columndef,
        Kind::CurrentTimestamp => |g, id| {
            if g.flag(id, "sysdate") {
                return Ok("SYSDATE".to_owned());
            }
            let this = g.ast.get(id, "this").clone();
            match this.truthy() {
                true => g.func("CURRENT_TIMESTAMP", &[this]),
                false => Ok("CURRENT_TIMESTAMP".to_owned()),
            }
        },
        Kind::DataType => |g, id| {
            let sql = g.datatype_sql(id)?;
            match g.ast.get(id, "this").as_dtype() {
                Some(DType::TIMESTAMPLTZ) => Ok(format!("{sql} WITH LOCAL TIME ZONE")),
                _ => Ok(sql),
            }
        },
        Kind::Hint => hint,
        Kind::Interval => |g, id| {
            let literal = g
                .ast
                .child(id, "this")
                .is_some_and(|this| g.ast.is(this, Kind::Literal));
            let prefix = if literal { "INTERVAL " } else { "" };
            let this = g.sql_key(id, "this")?;
            let unit = g.sql_key(id, "unit")?;
            Ok(format!("{prefix}{this} {unit}"))
        },
        Kind::Into => into,
        Kind::IsAscii => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!(
                "NVL(REGEXP_LIKE({this}, '^[' || CHR(1) || '-' || CHR(127) || ']*$'), TRUE)"
            ))
        },
        Kind::Offset => |g, id| Ok(format!("{} ROWS", g.offset_sql(id)?)),
        Kind::PhysicalProperty => |g, id| {
            let value = g.sql_key(id, "value")?;
            let name = g.ast.name(id);
            Ok(match value.is_empty() {
                true => name.to_owned(),
                false => format!("{name} {value}"),
            })
        },
        Kind::QueryOption => |g, id| {
            let option = g.sql_key(id, "this")?;
            let value = g.sql_key(id, "expression")?;
            Ok(match value.is_empty() {
                true => option,
                false => format!("{option} CONSTRAINT {value}"),
            })
        },
        Kind::StorageProperty => |g, id| {
            let options = Expressions {
                sep: " ",
                ..Expressions::flat("expressions")
            };
            Ok(format!("STORAGE ({})", g.expressions(id, options)?))
        },
        Kind::ToNumber => tonumber,
        Kind::Variance => variance,
        Kind::Version => version,
        _ => return None,
    };
    Some(method)
}

// py: generators/oracle.py::OracleGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::ApproxDistinct => helpers::approx_count_distinct_sql,
        Kind::CurrentUser => |g, id| {
            helpers::unsupported_args(g, id, &["this"])?;
            Ok("USER".to_owned())
        },
        Kind::CurrentUserId => |_, _| Ok("UID".to_owned()),
        Kind::Pivot => |g, id| preprocess(g, id, &[transforms::unqualify_pivot_fields], None),
        Kind::GroupConcat => |g, id| {
            let options = helpers::GroupConcat {
                on_overflow: true,
                ..helpers::GroupConcat::default()
            };
            helpers::groupconcat_sql(g, id, options)
        },
        Kind::DateStrToDate => |g, id| {
            let this = g.ast.get(id, "this").clone();
            let format = g.ast.string("YYYY-MM-DD");
            g.func("TO_DATE", &[this, format.into()])
        },
        Kind::DateTrunc => helpers::date_trunc_to_trunc_sql,
        Kind::ILike => helpers::no_ilike_sql,
        Kind::Mod => helpers::mod_func_sql,
        Kind::NthValue => helpers::nth_value_from_sql,
        Kind::Select => |g, id| {
            let chain = [
                transforms::eliminate_distinct_on,
                transforms::eliminate_qualify,
                transforms::eliminate_semi_and_anti_joins,
            ];
            preprocess(g, id, &chain, None)
        },
        Kind::StrPosition => |g, id| {
            let options = StrPosition {
                func_name: "INSTR",
                supports_position: true,
                supports_occurrence: true,
                ..StrPosition::default()
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::StrToTime => |g, id| with_format(g, id, "TO_TIMESTAMP", true),
        Kind::StrToDate => |g, id| with_format(g, id, "TO_DATE", true),
        Kind::TimeToStr => |g, id| with_format(g, id, "TO_CHAR", false),
        Kind::Subquery => |g, id| g.subquery_sql_sep(id, " "),
        Kind::Table => |g, id| g.table_sql_sep(id, " "),
        Kind::TableSample => |g, id| g.tablesample_sql(id),
        Kind::TemporaryProperty => |g, id| {
            let name = match g.ast.name(id) {
                "" => "GLOBAL",
                name => name,
            };
            Ok(format!("{name} TEMPORARY"))
        },
        Kind::ToChar => |g, id| g.function_fallback_sql(id),
        Kind::Trim => trim,
        Kind::Unicode => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("ASCII(UNISTR({this}))"))
        },
        Kind::UnixToTime => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!(
                "TO_DATE('1970-01-01', 'YYYY-MM-DD') + ({this} / 86400)"
            ))
        },
        Kind::Systimestamp => |_, _| Ok("SYSTIMESTAMP".to_owned()),
        Kind::TableSpaceProperty => {
            |g, id| Ok(format!("TABLESPACE {}", g.sql_key(id, "this")?))
        }
        _ => return None,
    };
    Some(entry)
}

/// `self.func(name, e.this, self.format_time(e)[, e.args.get("nlsparam")])`.
fn with_format(g: &mut Generator, id: NodeId, name: &str, nls: bool) -> Sql {
    let this = g.ast.get(id, "this").clone();
    let format = helpers::generator_format_time(g, id)?;
    let format = format.map_or(Value::None, Value::Str);
    let nlsparam = match nls {
        true => g.ast.get(id, "nlsparam").clone(),
        false => Value::None,
    };
    g.func(name, &[this, format, nlsparam])
}

// py: generators/oracle.py::_trim_sql
fn trim(g: &mut Generator, id: NodeId) -> Sql {
    let position = g.ast.text(id, "position").to_uppercase();
    if matches!(position.as_str(), "LEADING" | "TRAILING") {
        return g.trim_sql(id);
    }
    helpers::trim_sql(g, id, "")
}

// py: generators/oracle.py::OracleGenerator.variance_sql
fn variance(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.ast.get(id, "this").clone();
    if g.flag(id, "single_value_returns_zero") {
        return g.func("VARIANCE", &[this]);
    }
    if this.as_node().is_some_and(|n| g.ast.is(n, Kind::Distinct)) {
        g.unsupported("Oracle's VAR_SAMP does not support DISTINCT")?;
    }
    g.func("VAR_SAMP", &[this])
}

// py: generators/oracle.py::OracleGenerator.version_sql
fn version(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.text(id, "kind") != "AS OF" {
        return g.version_sql(id);
    }
    let name = g.ast.name(id).to_owned();
    let value = g.ast.child(id, "expression");
    let value_sql = match value {
        Some(value) if name == "TIMESTAMP" && g.ast.is_string(value) => {
            let format = g.ast.string("YYYY-MM-DD HH24:MI:SS.FF6");
            g.func("TO_TIMESTAMP", &[value.into(), format.into()])?
        }
        _ => g.sql_key(id, "expression")?,
    };
    Ok(format!("AS OF {name} {value_sql}"))
}

// py: generators/oracle.py::OracleGenerator.into_sql
fn into(g: &mut Generator, id: NodeId) -> Sql {
    let keyword = match g.flag(id, "bulk_collect") {
        true => "BULK COLLECT INTO",
        false => "INTO",
    };
    let target = match g.flag(id, "this") {
        true => g.sql_key(id, "this")?,
        false => g.expressions(id, Expressions::default())?,
    };
    Ok(format!("{} {target}", g.seg(keyword, " ")))
}

// py: generators/oracle.py::OracleGenerator.hint_sql
fn hint(g: &mut Generator, id: NodeId) -> Sql {
    let mut hints: Vec<Value> = Vec::new();
    for item in g.ast.expressions(id).to_vec() {
        let Some(hint) = item.as_node() else {
            hints.push(item);
            continue;
        };
        let sql = if g.ast.is(hint, Kind::Anonymous) {
            let args = g.ast.expressions(hint).to_vec();
            let args = g.format_args(&args, " ")?;
            format!("{}({args})", g.sql_key(hint, "this")?)
        } else {
            g.sql(hint)?
        };
        hints.push(Value::Str(sql));
    }
    let options = Expressions {
        sep: " ",
        ..Expressions::default()
    };
    let hints = g.join_expressions(&hints, options)?;
    Ok(format!(" /*+ {} */", hints.trim()))
}

// py: generators/oracle.py::OracleGenerator.tonumber_sql
fn tonumber(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = g.sql_key(id, "this")?;
    let default = g.sql_key(id, "default")?;
    if !default.is_empty() {
        this = format!("{this} DEFAULT {default} ON CONVERSION ERROR");
    }
    let format = g.ast.get(id, "format").clone();
    let nlsparam = g.ast.get(id, "nlsparam").clone();
    g.func("TO_NUMBER", &[this.into(), format, nlsparam])
}

// py: generators/oracle.py::OracleGenerator.columndef_sql
fn columndef(g: &mut Generator, id: NodeId) -> Result<String, SqlglotError> {
    let Some(constraint) = g.ast.find(id, &[Kind::InOutColumnConstraint], true) else {
        return g.columndef_sql(id);
    };
    let sep = format!(" {} ", g.sql(constraint)?);
    g.ast.pop(constraint);
    g.columndef_sql_sep(id, &sep)
}
