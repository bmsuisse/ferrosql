//! Port of `sqlglot/generators/redshift.py`.

use super::GeneratorPort;
use super::postgres;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, GroupConcat};
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};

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
        Kind::AlterSet => alterset,
        Kind::ApproxQuantile => approxquantile,
        Kind::Array => array,
        Kind::ArrayContains => |g, id| {
            let args = ["this", "expression", "check_null"].map(|key| g.ast.get(id, key).clone());
            g.func("ARRAY_CONTAINS", &args)
        },
        Kind::ArraySize => arraysize,
        Kind::ByteString => bytestring,
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::DataType => datatype,
        Kind::Explode => explode,
        Kind::IgnoreNulls | Kind::RespectNulls => Generator::nulls_sql,
        Kind::ObjectTransform => objecttransform,
        Kind::StPoint => stpoint,
        Kind::Struct => |g, id| {
            g.unsupported("Redshift does not support row constructors")?;
            postgres::struct_literal(g, id)
        },
        Kind::Unnest => unnest,
        _ => return None,
    };
    Some(method)
}

// py: generators/redshift.py::RedshiftGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::ArrayConcat => |g, id| helpers::array_concat_sql(g, id, "ARRAY_CONCAT"),
        Kind::Concat => helpers::concat_to_dpipe_sql,
        Kind::ConcatWs => helpers::concat_ws_to_dpipe_sql,
        Kind::ApproxDistinct => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("APPROXIMATE COUNT(DISTINCT {this})"))
        },
        Kind::CurrentTimestamp => |g, id| {
            Ok(match g.flag(id, "sysdate") {
                true => "SYSDATE".to_owned(),
                false => "GETDATE()".to_owned(),
            })
        },
        Kind::CurrentUserId => |_, _| Ok("CURRENT_USER_ID".to_owned()),
        Kind::DateAdd | Kind::TsOrDsAdd => |g, id| date_delta(g, id, "DATEADD"),
        Kind::DateDiff | Kind::TsOrDsDiff => |g, id| date_delta(g, id, "DATEDIFF"),
        Kind::DistKeyProperty => |g, id| {
            let this = g.ast.get(id, "this").clone();
            g.func("DISTKEY", &[this])
        },
        Kind::DistStyleProperty => |g, id| g.naked_property(id),
        Kind::Explode => explode,
        Kind::GeneratedAsIdentityColumnConstraint => {
            helpers::generatedasidentitycolumnconstraint_sql
        }
        Kind::JSONExtract | Kind::JSONExtractScalar => |g, id| {
            helpers::json_extract_segments(g, id, "JSON_EXTRACT_PATH_TEXT", true, None)
        },
        Kind::GroupConcat => |g, id| helpers::groupconcat_sql(g, id, GroupConcat::default()),
        Kind::Hex => |g, id| {
            let this = g.sql_key(id, "this")?;
            let hex = g.func("TO_HEX", &[this.into()])?;
            g.func("UPPER", &[hex.into()])
        },
        Kind::SortKeyProperty => |g, id| {
            let compound = match g.flag(id, "compound") {
                true => "COMPOUND ",
                false => "",
            };
            let columns = g.ast.get(id, "this").items().to_vec();
            let columns = g.format_args(&columns, ", ")?;
            Ok(format!("{compound}SORTKEY({columns})"))
        },
        Kind::StartsWith => |g, id| {
            let this = g.sql_key(id, "this")?;
            let prefix = g.sql_key(id, "expression")?;
            Ok(format!("{this} LIKE {prefix} || '%'"))
        },
        Kind::TableSample => helpers::no_tablesample_sql,
        Kind::UnixToTime => unix_to_time,
        Kind::SHA2Digest => |g, id| {
            let this = g.ast.get(id, "this").clone();
            let length = match g.ast.child(id, "length") {
                Some(length) => length,
                None => g.ast.number("256"),
            };
            g.func("SHA2", &[this, length.into()])
        },
        _ => return None,
    };
    Some(entry)
}

// py: generators/redshift.py::RedshiftGenerator._date_delta_sql
fn date_delta(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
    let mut name = name.to_owned();
    if unit.is_some_and(|unit| !g.ast.is(unit, Kind::Var)) {
        // The underscored functions accept date part expressions instead of keywords
        name = name.replace("DATE", "DATE_");
    }
    let [expression, this] = ["expression", "this"].map(|key| g.ast.get(id, key).clone());
    g.func(&name, &[unit.into(), expression, this])
}

// py: generators/redshift.py::RedshiftGenerator.bytestring_sql
fn bytestring(g: &mut Generator, id: NodeId) -> Sql {
    let text = g.ast.this(id).as_str().unwrap_or("").to_owned();
    if !g.flag(id, "is_bytes") {
        let literal = g.ast.string(&text);
        return g.sql(literal);
    }
    let hex = postgres::latin1_hex(&text)?;
    let value = g.ast.string(&hex);
    g.func("FROM_HEX", &[value.into()])
}

// py: generators/redshift.py::RedshiftGenerator.stpoint_sql
fn stpoint(g: &mut Generator, id: NodeId) -> Sql {
    let args = ["this", "expression", "z", "m"].map(|key| g.ast.get(id, key).clone());
    // ST_POINT only accepts 2 arguments, ST_MAKEPOINT takes 3 or 4
    match g.flag(id, "z") || g.flag(id, "m") {
        true => g.func("ST_MAKEPOINT", &args),
        false => g.func("ST_POINT", &args[..2]),
    }
}

// py: generators/redshift.py::RedshiftGenerator.objecttransform_sql
fn objecttransform(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let mut keep = g.expressions(id, Expressions::flat("keep"))?;
    let mut set = g.expressions(id, Expressions::flat("set_"))?;
    if !keep.is_empty() {
        keep = format!(" KEEP {keep}");
    }
    if !set.is_empty() {
        set = format!(" SET {set}");
    }
    Ok(format!("OBJECT_TRANSFORM({this}{keep}{set})"))
}

// py: generators/redshift.py::RedshiftGenerator.approxquantile_sql
fn approxquantile(g: &mut Generator, id: NodeId) -> Sql {
    let Some(quantile) = g.ast.child(id, "quantile") else {
        return Err(SqlglotError::Value("'quantile'".to_owned()));
    };
    let this = g.ast.get(id, "this").clone();
    let percentile = g
        .ast
        .create(Kind::PercentileDisc, [("this", quantile.into())]);
    let ordered = g.ast.create(Kind::Ordered, [("this", this)]);
    let order = g
        .ast
        .create(Kind::Order, [("expressions", vec![ordered].into())]);
    let pair = [("this", percentile.into()), ("expression", order.into())];
    let group = g.ast.create(Kind::WithinGroup, pair);
    Ok(format!("APPROXIMATE {}", g.sql(group)?))
}

// py: generators/redshift.py::RedshiftGenerator.unnest_sql
fn unnest(g: &mut Generator, id: NodeId) -> Sql {
    let args = g.ast.expressions(id);
    let count = args.len();
    let [Value::Node(arg)] = *args else {
        g.unsupported(&format!("Unsupported number of arguments in UNNEST: {count}"))?;
        return Ok(String::new());
    };
    let mut ancestor = g.ast[id].parent;
    while let Some(node) = ancestor
        && !g.ast.is_any(node, &[Kind::From, Kind::Join, Kind::Select])
    {
        ancestor = g.ast[node].parent;
    }
    if ancestor.is_some_and(|node| g.ast.is(node, Kind::Select)) {
        g.unsupported("Unsupported UNNEST when not used in FROM/JOIN clauses")?;
        return Ok(String::new());
    }
    let arg = g.sql(arg)?;
    let alias = match g.ast.child(id, "alias") {
        Some(alias) => g.expressions(alias, Expressions::flat("columns"))?,
        None => String::new(),
    };
    Ok(match alias.is_empty() {
        true => arg,
        false => format!("{arg} AS {alias}"),
    })
}

// py: generators/redshift.py::RedshiftGenerator.cast_sql
fn cast(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    if g.ast.is_type(id, &[DType::JSON]) {
        // Redshift doesn't support a JSON type, so casting to it is a noop
        return g.sql_key(id, "this");
    }
    postgres::cast(g, id, safe_prefix)
}

// py: generators/redshift.py::RedshiftGenerator.datatype_sql
fn datatype(g: &mut Generator, id: NodeId) -> Sql {
    // TEXT becomes VARCHAR(255) by default when VARCHAR of max length is meant
    if g.ast.this(id).as_dtype() == Some(DType::TEXT) {
        g.ast.set(id, "this", DType::VARCHAR);
        if !g.flag(id, "expressions") {
            let max = g.ast.var(Name::Str("MAX"))?;
            g.ast.append(id, "expressions", max);
        }
    }
    postgres::datatype(g, id)
}

// py: generators/redshift.py::RedshiftGenerator.alterset_sql
fn alterset(g: &mut Generator, id: NodeId) -> Sql {
    let mut exprs = g.expressions(id, Expressions::flat("expressions"))?;
    if !exprs.is_empty() {
        exprs = format!(" TABLE PROPERTIES ({exprs})");
    }
    let mut location = g.sql_key(id, "location")?;
    if !location.is_empty() {
        location = format!(" LOCATION {location}");
    }
    let options = Expressions {
        sep: " ",
        ..Expressions::flat("file_format")
    };
    let mut file_format = g.expressions(id, options)?;
    if !file_format.is_empty() {
        file_format = format!(" FILE FORMAT {file_format}");
    }
    Ok(format!("SET{exprs}{location}{file_format}"))
}

// py: generators/redshift.py::RedshiftGenerator.arraysize_sql
fn arraysize(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "expression") {
        return g.arraysize_sql(id);
    }
    let this = g.ast.get(id, "this").clone();
    g.func("GET_ARRAY_LENGTH", &[this])
}

// py: generators/redshift.py::RedshiftGenerator.array_sql
fn array(g: &mut Generator, id: NodeId) -> Sql {
    match g.flag(id, "bracket_notation") {
        true => postgres::array(g, id),
        false => g.rename_func_sql("ARRAY", id),
    }
}

// py: generators/redshift.py::RedshiftGenerator.explode_sql
fn explode(g: &mut Generator, _: NodeId) -> Sql {
    g.unsupported("Unsupported EXPLODE() function")?;
    Ok(String::new())
}

// py: generators/redshift.py::RedshiftGenerator._unix_to_time_sql
fn unix_to_time(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = g.sql_key(id, "this")?;
    if let Some(scale) = g.ast.child(id, "scale")
        && g.ast.is_int(scale)
        && g.ast.name(scale) != "0"
    {
        let scale = g.sql(scale)?;
        this = format!("({this} / POWER(10, {scale}))");
    }
    Ok(format!("(TIMESTAMP 'epoch' + {this} * INTERVAL '1 SECOND')"))
}
