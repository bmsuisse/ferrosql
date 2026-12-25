//! Port of `sqlglot/generators/starrocks.py`.

use super::GeneratorPort;
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["refresh_options"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.query.refresh_options = refresh_options;
}

fn value(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

fn call(g: &mut Generator, id: NodeId, name: &str, keys: &[&str]) -> Sql {
    let args: Vec<Value> = keys.iter().map(|key| value(g, id, key)).collect();
    g.func(name, &args)
}

// py: generators/starrocks.py::StarRocksGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArgMax => |g, id| helpers::rename_func(g, id, "MAX_BY"),
        Kind::ArgMin => |g, id| helpers::rename_func(g, id, "MIN_BY"),
        Kind::Array => helpers::inline_array_sql,
        Kind::ArrayAgg => |g, id| helpers::rename_func(g, id, "ARRAY_AGG"),
        // a <@ b (ArrayContainedBy) is equivalent to ARRAY_CONTAINS_ALL(b, a)
        Kind::ArrayContainedBy => {
            |g, id| call(g, id, "ARRAY_CONTAINS_ALL", &["expression", "this"])
        }
        Kind::ArrayContainsAll => |g, id| helpers::rename_func(g, id, "ARRAY_CONTAINS_ALL"),
        Kind::ArrayFilter => |g, id| helpers::rename_func(g, id, "ARRAY_FILTER"),
        Kind::ArrayToString => |g, id| helpers::rename_func(g, id, "ARRAY_JOIN"),
        Kind::ApproxDistinct => helpers::approx_count_distinct_sql,
        Kind::CurrentVersion => |_, _| Ok("CURRENT_VERSION()".to_owned()),
        Kind::Delete => |g, id| {
            transforms::preprocess(g, id, &[eliminate_between_in_delete], None)
        },
        Kind::Flatten => |g, id| helpers::rename_func(g, id, "ARRAY_FLATTEN"),
        Kind::JSONExtractScalar | Kind::JSONExtract => {
            |g, id| helpers::arrow_json_extract_sql(g, id, None)
        }
        Kind::Map | Kind::VarMap => |g, id| helpers::var_map_sql(g, id, "MAP"),
        Kind::Property => helpers::property_sql,
        Kind::RegexpLike => |g, id| helpers::rename_func(g, id, "REGEXP"),
        Kind::Select => |g, id| {
            let steps = &[
                transforms::eliminate_distinct_on,
                transforms::unnest_generate_date_array_using_recursive_cte,
            ];
            transforms::preprocess(g, id, steps, None)
        },
        Kind::SchemaCommentProperty => Generator::naked_property,
        Kind::SqlSecurityProperty => {
            |g, id| Ok(format!("SECURITY {}", g.sql_key(id, "this")?))
        }
        Kind::StDistance => st_distance_sphere,
        Kind::StrToUnix => |g, id| {
            let format = helpers::generator_format_time(g, id)?;
            let args = [value(g, id, "this"), format.into()];
            g.func("UNIX_TIMESTAMP", &args)
        },
        Kind::TimestampTrunc => |g, id| {
            let unit = helpers::weekstart_unit_to_str(g, id, "DAY", false)?;
            let args = [unit.map_or(Value::None, Value::Node), value(g, id, "this")];
            g.func("DATE_TRUNC", &args)
        },
        Kind::TimeStrToDate => |g, id| helpers::rename_func(g, id, "TO_DATE"),
        Kind::UnixToStr => |g, id| {
            let format = helpers::generator_format_time(g, id)?;
            let args = [value(g, id, "this"), format.into()];
            g.func("FROM_UNIXTIME", &args)
        },
        Kind::UnixToTime => |g, id| helpers::rename_func(g, id, "FROM_UNIXTIME"),
        _ => return None,
    })
}

// py: generators/starrocks.py::StarRocksGenerator
fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::IgnoreNulls => ignorenulls_sql,
        Kind::RespectNulls => |g, id| g.sql_key(id, "this"),
        Kind::Create => create_sql,
        Kind::PartitionedByProperty => partitionedbyproperty_sql,
        Kind::ClusterProperty => clusterproperty_sql,
        Kind::RefreshTriggerProperty => refreshtriggerproperty_sql,
        Kind::DateDiff => datediff_sql,
        Kind::Pivot => pivot_sql,
        Kind::ToMap => tomap_sql,
        Kind::TimeSlice => timeslice_sql,
        _ => return None,
    })
}

// py: generators/starrocks.py::_eliminate_between_in_delete
pub fn eliminate_between_in_delete(
    ast: &mut crate::ast::Ast,
    expression: NodeId,
) -> Result<NodeId, crate::errors::SqlglotError> {
    let Some(where_) = ast.child(expression, "where") else {
        return Ok(expression);
    };
    let betweens: Vec<NodeId> = ast.find_all(where_, &[Kind::Between], true).collect();
    for between in betweens {
        let bounds = ["low", "high"].map(|key| ast.child(between, key));
        let (Some(this), [Some(low), Some(high)]) = (ast.child(between, "this"), bounds) else {
            continue;
        };
        let comparisons = [(Kind::GTE, low), (Kind::LTE, high)].map(|(kind, bound)| {
            let this = ast.copy(this);
            let bound = ast.copy(bound);
            ast.create(kind, [("this", this.into()), ("expression", bound.into())])
        });
        let and = ast.and_(&comparisons, false, true)?;
        ast.replace(between, and);
    }
    Ok(expression)
}

// py: generators/starrocks.py::st_distance_sphere
fn st_distance_sphere(g: &mut Generator, id: NodeId) -> Sql {
    let mut args = Vec::with_capacity(4);
    for key in ["this", "expression"] {
        for name in ["ST_X", "ST_Y"] {
            args.push(Value::from(call(g, id, name, &[key])?));
        }
    }
    g.func("ST_Distance_Sphere", &args)
}

// py: generators/starrocks.py::StarRocksGenerator.ignorenulls_sql
fn ignorenulls_sql(g: &mut Generator, id: NodeId) -> Sql {
    let windowed = [Kind::FirstValue, Kind::LastValue, Kind::Lag, Kind::Lead];
    let Some(func) = g
        .ast
        .child(id, "this")
        .filter(|&func| g.ast.is_any(func, &windowed))
    else {
        g.unsupported("MySQL does not support IGNORE NULLS.")?;
        return g.sql_key(id, "this");
    };
    let name = g.ast[func].kind.info().sql_names.first().copied();
    let this = value(g, func, "this");
    let inner = g.ast.create(Kind::IgnoreNulls, [("this", this)]);
    let first = g.nulls_sql(inner)?;
    let args = [first.into(), value(g, func, "offset"), value(g, func, "default")];
    g.func(name.unwrap_or(""), &args)
}

// py: generators/starrocks.py::StarRocksGenerator.create_sql
fn create_sql(g: &mut Generator, id: NodeId) -> Sql {
    // Starrocks' primary key is defined outside of the schema, so we need to move it there
    if let Some(schema) = g.ast.child(id, "this")
        && g.ast.is(schema, Kind::Schema)
        && let Some(primary_key) = g.ast.find(schema, &[Kind::PrimaryKey], true)
    {
        let props = match g.ast.child(id, "properties") {
            Some(props) => props,
            None => {
                let props = g
                    .ast
                    .create(Kind::Properties, [("expressions", Vec::<Value>::new().into())]);
                g.ast.set(id, "properties", props);
                props
            }
        };
        g.ast.pop(primary_key);
        let mut expressions = g.ast.expressions(props).to_vec();
        // Insert after the engine property if there is one, otherwise at the beginning
        let at = expressions.iter().position(|item| {
            item.as_node()
                .is_some_and(|node| g.ast.is(node, Kind::EngineProperty))
        });
        // `Expr.set(..., index)` does nothing past the end of the list, which loses the key.
        let at = at.map_or(0, |at| at + 1);
        if at < expressions.len() {
            expressions.insert(at, primary_key.into());
            g.ast.set(props, "expressions", expressions);
        }
    }
    g.create_sql(id)
}

// py: generators/starrocks.py::StarRocksGenerator.partitionedbyproperty_sql
fn partitionedbyproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    let Some(this) = g
        .ast
        .child(id, "this")
        .filter(|&this| g.ast.is(this, Kind::Schema))
    else {
        return Ok(format!("PARTITION BY {}", g.sql_key(id, "this")?));
    };
    // For MVs, StarRocks needs outer parentheses.
    let view = g
        .ast
        .find_ancestor(id, &[Kind::Create])
        .is_some_and(|create| g.ast.text(create, "kind").to_uppercase() == "VIEW");
    let mut sql = g.expressions(this, Expressions::flat("expressions"))?;
    let columns = g.ast.expressions(this).iter().all(|column| {
        column
            .as_node()
            .is_some_and(|node| g.ast.is_any(node, &[Kind::Column, Kind::Identifier]))
    });
    if view || columns {
        sql = format!("({sql})");
    }
    Ok(format!("PARTITION BY {sql}"))
}

// py: generators/starrocks.py::StarRocksGenerator.clusterproperty_sql
fn clusterproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "this") {
        let this = g.sql_key(id, "this")?;
        g.unsupported(&format!("Unsupported CLUSTER BY {this}"))?;
        return Ok(String::new());
    }
    let expressions = g.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("ORDER BY ({expressions})"))
}

// py: generators/starrocks.py::StarRocksGenerator.refreshtriggerproperty_sql
fn refreshtriggerproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut parts = String::from("REFRESH");
    for key in ["method", "kind"] {
        let sql = g.sql_key(id, key)?;
        if !sql.is_empty() {
            parts.push(' ');
            parts.push_str(&sql);
        }
    }
    let starts = g.sql_key(id, "starts")?;
    if !starts.is_empty() {
        parts.push_str(&format!(" START ({starts})"));
    }
    let every = g.sql_key(id, "every")?;
    let unit = g.sql_key(id, "unit")?;
    if !every.is_empty() && !unit.is_empty() {
        parts.push_str(&format!(" EVERY (INTERVAL {every} {unit})"));
    }
    Ok(parts)
}

// py: generators/starrocks.py::StarRocksGenerator.refresh_options
fn refresh_options(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["method", "partitions"])?;
    let start = g.sql_key(id, "partition_start")?;
    let end = g.sql_key(id, "partition_end")?;
    let partition = match start.is_empty() {
        true => start,
        false => format!(" PARTITION START ({start}) END ({end})"),
    };
    let force = if g.flag(id, "force") { " FORCE" } else { "" };
    let mut mode = g.sql_key(id, "mode")?;
    if !mode.is_empty() {
        mode = format!(" WITH {mode} MODE");
    }
    Ok(format!("{partition}{force}{mode}"))
}

// py: generators/starrocks.py::StarRocksGenerator.datediff_sql
fn datediff_sql(g: &mut Generator, id: NodeId) -> Sql {
    // DATEDIFF compares only the date parts, whereas DATE_DIFF counts elapsed units
    let day = match g.ast.child(id, "unit") {
        Some(unit) => g.ast.name(unit).to_uppercase() == "DAY",
        None => true,
    };
    if g.flag(id, "date_part_boundary") && day {
        return call(g, id, "DATEDIFF", &["this", "expression"]);
    }
    let unit = helpers::weekstart_unit_to_str(g, id, "DAY", false)?;
    let args = [
        unit.map_or(Value::None, Value::Node),
        value(g, id, "this"),
        value(g, id, "expression"),
    ];
    g.func("DATE_DIFF", &args)
}

// py: generators/starrocks.py::StarRocksGenerator.pivot_sql
fn pivot_sql(g: &mut Generator, id: NodeId) -> Sql {
    // Only PIVOT (...) is supported, not UNPIVOT or DuckDB's PIVOT statement
    if g.flag(id, "unpivot") || g.flag(id, "this") {
        return helpers::no_pivot_sql(g, id);
    }
    g.pivot_sql(id)
}

// py: generators/starrocks.py::StarRocksGenerator.tomap_sql
fn tomap_sql(g: &mut Generator, id: NodeId) -> Sql {
    let Some(this) = g
        .ast
        .child(id, "this")
        .filter(|&this| g.ast.is(this, Kind::Struct))
    else {
        return Ok(format!("MAP {}", g.sql_key(id, "this")?));
    };
    let fields: Vec<NodeId> = g
        .ast
        .expressions(this)
        .iter()
        .filter_map(Value::as_node)
        .collect();
    let mut entries = Vec::with_capacity(fields.len());
    for field in fields {
        let key = g.sql_key(field, "this")?;
        entries.push(format!("{key}:{}", g.sql_key(field, "expression")?));
    }
    Ok(format!("MAP{{{}}}", entries.join(", ")))
}

// py: generators/starrocks.py::StarRocksGenerator.timeslice_sql
fn timeslice_sql(g: &mut Generator, id: NodeId) -> Sql {
    let interval = g.ast.create(
        Kind::Interval,
        [
            ("this", value(g, id, "expression")),
            ("unit", value(g, id, "unit")),
        ],
    );
    let kind = g.ast.text(id, "kind").to_uppercase();
    let boundary = (!kind.is_empty()).then(|| {
        let word = if kind == "END" { "CEIL" } else { "FLOOR" };
        g.ast.create(Kind::Var, [("this", word.into())])
    });
    let args = [
        value(g, id, "this"),
        interval.into(),
        boundary.map_or(Value::None, Value::Node),
    ];
    g.func("TIME_SLICE", &args)
}
