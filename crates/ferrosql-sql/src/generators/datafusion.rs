use super::{GeneratorPort, func_of, postgres, value};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::generator::{Expressions, Generator, Sql, SqlFn};
use crate::transforms::{self, preprocess};

pub const PORT: GeneratorPort = GeneratorPort {
    method,
    transform,
    ..GeneratorPort::NONE
};

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArrayContains => |g, id| func_of(g, id, "ARRAY_CONTAINS", &["this", "expression"]),
        Kind::ArraySize => array_size,
        Kind::DataType => datatype,
        Kind::RegexpLike => regexp_like,
        Kind::Star => Generator::star_sql,
        Kind::Struct => struct_literal,
        _ => return None,
    })
}

fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArrayConcat => |g, id| helpers::array_concat_sql(g, id, "ARRAY_CONCAT"),
        Kind::BitwiseXor => |g, id| g.binary(id, "^"),
        Kind::CountIf => count_if,
        Kind::DateDiff | Kind::TsOrDsDiff => date_diff,
        Kind::FileFormatProperty => |g, id| Ok(format!("STORED AS {}", g.sql_key(id, "this")?)),
        Kind::MakeInterval => |g, id| helpers::no_make_interval_sql(g, id, " "),
        Kind::Pow => |g, id| func_of(g, id, "POWER", &["this", "expression"]),
        Kind::Select => {
            |g, id| preprocess(g, id, &[transforms::eliminate_semi_and_anti_joins], None)
        }
        Kind::UnixToTime => unix_to_time,
        Kind::Uuid => |_, _| Ok("UUID()".to_owned()),
        _ => return None,
    })
}

fn array_size(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "expression") {
        func_of(g, id, "ARRAY_LENGTH", &["this", "expression"])
    } else {
        func_of(g, id, "ARRAY_LENGTH", &["this"])
    }
}

fn datatype(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.this(id).as_dtype() == Some(DType::STRUCT) && g.flag(id, "expressions") {
        let fields = g.expressions(id, Expressions::flat("expressions"))?;
        return Ok(format!("STRUCT<{fields}>"));
    }
    postgres::datatype(g, id)
}

fn regexp_like(g: &mut Generator, id: NodeId) -> Sql {
    let args = [
        value(g, id, "this"),
        value(g, id, "expression"),
        value(g, id, "flag"),
    ];
    g.func("REGEXP_LIKE", &args)
}

fn struct_literal(g: &mut Generator, id: NodeId) -> Sql {
    let fields = g.nodes(id, "expressions");
    let named = fields
        .iter()
        .any(|&field| g.ast.is_any(field, &[Kind::PropertyEQ, Kind::Alias]));
    if !named {
        let values: Vec<Value> = fields.into_iter().map(Value::Node).collect();
        return g.func("STRUCT", &values);
    }
    let mut args = Vec::with_capacity(fields.len() * 2);
    for (idx, field) in fields.into_iter().enumerate() {
        let (key_name, val_node) = if g.ast.is(field, Kind::PropertyEQ) {
            let name = g
                .ast
                .child(field, "this")
                .map(|k| g.ast.name(k).to_owned())
                .unwrap_or_else(|| format!("c{idx}"));
            let val = g.ast.child(field, "expression");
            (name, val)
        } else if g.ast.is(field, Kind::Alias) {
            let name = g
                .ast
                .child(field, "alias")
                .map(|k| g.ast.name(k).to_owned())
                .unwrap_or_else(|| format!("c{idx}"));
            let val = g.ast.child(field, "this");
            (name, val)
        } else {
            (format!("c{idx}"), Some(field))
        };
        let key_lit = g.ast.string(&key_name);
        args.push(Value::Node(key_lit));
        args.push(val_node.map_or(Value::None, Value::Node));
    }
    g.func("NAMED_STRUCT", &args)
}

fn count_if(g: &mut Generator, id: NodeId) -> Sql {
    let Some(this) = g.ast.child(id, "this") else {
        return g.function_fallback_sql(id);
    };
    if g.ast.is(this, Kind::Distinct) {
        return g.function_fallback_sql(id);
    }
    let star = make!(g.ast, Kind::Star);
    let count = make!(g.ast, Kind::Count, this = star);
    let where_ = make!(g.ast, Kind::Where, this);
    let filter = make!(g.ast, Kind::Filter, this = count, expression = where_);
    g.filter_sql(filter)
}

fn date_diff(g: &mut Generator, id: NodeId) -> Sql {
    let (Some(this), Some(other)) = (g.ast.child(id, "this"), g.ast.child(id, "expression")) else {
        return g.function_fallback_sql(id);
    };
    let unit = g.ast.text(id, "unit").to_ascii_uppercase();
    let unit = if unit.is_empty() {
        "DAY"
    } else {
        unit.as_str()
    };
    let lhs = g.sql(this)?;
    let rhs = g.sql(other)?;
    let expr = match unit {
        "DAY" => format!("(CAST({lhs} AS DATE) - CAST({rhs} AS DATE))"),
        "WEEK" => format!("CAST((CAST({lhs} AS DATE) - CAST({rhs} AS DATE)) / 7 AS BIGINT)"),
        "YEAR" => format!(
            "(EXTRACT(YEAR FROM CAST({lhs} AS TIMESTAMP)) - EXTRACT(YEAR FROM CAST({rhs} AS TIMESTAMP)))"
        ),
        "QUARTER" => format!(
            "((EXTRACT(YEAR FROM CAST({lhs} AS TIMESTAMP)) - EXTRACT(YEAR FROM CAST({rhs} AS TIMESTAMP))) * 4 + (EXTRACT(QUARTER FROM CAST({lhs} AS TIMESTAMP)) - EXTRACT(QUARTER FROM CAST({rhs} AS TIMESTAMP))))"
        ),
        "MONTH" => format!(
            "((EXTRACT(YEAR FROM CAST({lhs} AS TIMESTAMP)) - EXTRACT(YEAR FROM CAST({rhs} AS TIMESTAMP))) * 12 + (EXTRACT(MONTH FROM CAST({lhs} AS TIMESTAMP)) - EXTRACT(MONTH FROM CAST({rhs} AS TIMESTAMP))))"
        ),
        "HOUR" => format!(
            "CAST(EXTRACT(EPOCH FROM CAST({lhs} AS TIMESTAMP) - CAST({rhs} AS TIMESTAMP)) / 3600 AS BIGINT)"
        ),
        "MINUTE" => format!(
            "CAST(EXTRACT(EPOCH FROM CAST({lhs} AS TIMESTAMP) - CAST({rhs} AS TIMESTAMP)) / 60 AS BIGINT)"
        ),
        "SECOND" => format!(
            "CAST(EXTRACT(EPOCH FROM CAST({lhs} AS TIMESTAMP) - CAST({rhs} AS TIMESTAMP)) AS BIGINT)"
        ),
        "MILLISECOND" => format!(
            "CAST(ROUND(EXTRACT(EPOCH FROM CAST({lhs} AS TIMESTAMP) - CAST({rhs} AS TIMESTAMP)) * 1000) AS BIGINT)"
        ),
        "MICROSECOND" => format!(
            "CAST(ROUND(EXTRACT(EPOCH FROM CAST({lhs} AS TIMESTAMP) - CAST({rhs} AS TIMESTAMP)) * 1000000) AS BIGINT)"
        ),
        _ => {
            g.unsupported(&format!(
                "DATEDIFF unit '{unit}' is not supported in DataFusion"
            ))?;
            return g.function_fallback_sql(id);
        }
    };
    Ok(expr)
}

fn unix_to_time(g: &mut Generator, id: NodeId) -> Sql {
    let Some(this) = g.ast.child(id, "this") else {
        return g.function_fallback_sql(id);
    };
    let this_sql = g.sql(this)?;
    let scale = g.ast.child(id, "scale").and_then(|node| {
        if g.ast.is(node, Kind::Literal) && !g.ast.is_string(node) {
            g.ast.name(node).parse::<u32>().ok()
        } else {
            None
        }
    });
    match scale {
        None | Some(0) => Ok(format!("FROM_UNIXTIME({this_sql})")),
        Some(3) => Ok(format!("TO_TIMESTAMP_MILLIS({this_sql})")),
        Some(6) => Ok(format!("TO_TIMESTAMP_MICROS({this_sql})")),
        Some(9) => Ok(format!("TO_TIMESTAMP_NANOS({this_sql})")),
        Some(n) if n <= 18 => {
            let divisor = 10_u64.pow(n);
            Ok(format!(
                "TO_TIMESTAMP(CAST({this_sql} AS DOUBLE) / {divisor})"
            ))
        }
        Some(_) => {
            let scale_sql = g.sql_key(id, "scale")?;
            Ok(format!(
                "TO_TIMESTAMP(CAST({this_sql} AS DOUBLE) / POWER(10, {scale_sql}))"
            ))
        }
    }
}
