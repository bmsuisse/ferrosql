//! Port of `sqlglot/generators/fabric.py`.

use super::GeneratorPort;
use super::tsql::base_sql;
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name, PyScalar};
use crate::generator::{Generator, GeneratorHooks, Sql, SqlFn};
use crate::transforms::{self, preprocess};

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
        Kind::AtTimeZone => attimezone,
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::DataType => datatype,
        Kind::UnixToTime => unixtotime,
        _ => return None,
    };
    Some(method)
}

// py: generators/fabric.py::FabricGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    match kind {
        Kind::Create => Some(|g, id| preprocess(g, id, &[add_default_precision_to_varchar], None)),
        _ => None,
    }
}

/// `precision.this.to_py()` of the first parameter of a type, when it is an integer.
fn precision(ast: &Ast, data_type: NodeId) -> Result<Option<i64>, SqlglotError> {
    let Some(param) = ast.find(data_type, &[Kind::DataTypeParam], true) else {
        return Ok(None);
    };
    let Some(this) = ast.child(param, "this").filter(|&this| ast.is_int(this)) else {
        return Ok(None);
    };
    Ok(match ast.to_py(this)? {
        PyScalar::Int(value) => value.parse().ok(),
        _ => None,
    })
}

/// The type with its precision capped to 6 digits, which is also the default.
// py: generators/fabric.py::_cap_data_type_precision
fn cap_data_type_precision(
    ast: &mut Ast,
    data_type: NodeId,
) -> Result<(NodeId, i64), SqlglotError> {
    let target = precision(ast, data_type)?.map_or(6, |current| current.min(6));
    let number = ast.number(&target.to_string());
    let param = ast.create(Kind::DataTypeParam, [("this", number.into())]);
    let this = ast.this(data_type).clone();
    let args = [("this", this), ("expressions", vec![param].into())];
    Ok((ast.create(Kind::DataType, args), target))
}

// py: generators/fabric.py::_add_default_precision_to_varchar
fn add_default_precision_to_varchar(
    ast: &mut Ast,
    expression: NodeId,
) -> Result<NodeId, SqlglotError> {
    // For transpilation, VARCHAR/CHAR without precision becomes VARCHAR(MAX)/CHAR(MAX)
    for column_type in bare_text_columns(ast, expression) {
        let max = ast.var(Name::Str("MAX"))?;
        ast.set(column_type, "expressions", vec![max]);
    }
    Ok(expression)
}

/// The `VARCHAR` and `CHAR` column types without a length of a `CREATE TABLE`.
pub(crate) fn bare_text_columns(ast: &Ast, expression: NodeId) -> Vec<NodeId> {
    let is_table = ast.is(expression, Kind::Create)
        && ast.text(expression, "kind").eq_ignore_ascii_case("TABLE");
    let Some(schema) = ast
        .child(expression, "this")
        .filter(|&schema| is_table && ast.is(schema, Kind::Schema))
    else {
        return Vec::new();
    };
    ast.expressions(schema)
        .iter()
        .filter_map(Value::as_node)
        .filter(|&column| ast.is(column, Kind::ColumnDef))
        .filter_map(|column| ast.child(column, "kind"))
        .filter(|&kind| {
            ast.is(kind, Kind::DataType)
                && matches!(
                    ast.this(kind).as_dtype(),
                    Some(DType::VARCHAR | DType::CHAR)
                )
                && !ast.get(kind, "expressions").truthy()
        })
        .collect()
}

// py: generators/fabric.py::FabricGenerator.datatype_sql
fn datatype(g: &mut Generator, id: NodeId) -> Sql {
    // Temporal types are limited to 6 digits, which is also the default
    let temporal = crate::dialects::helpers::TEMPORAL_TYPES;
    let is_temporal = g.ast.is_type(id, temporal);
    if is_temporal && g.ast.this(id).as_dtype() != Some(DType::DATE) {
        let (capped, _) = cap_data_type_precision(&mut g.ast, id)?;
        return g.datatype_sql(capped);
    }
    g.datatype_sql(id)
}

// py: generators/fabric.py::FabricGenerator.cast_sql
fn cast(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    // Cast to DATETIMEOFFSET if inside an AT TIME ZONE expression
    if !g.ast.is_type(id, &[DType::TIMESTAMPTZ]) {
        return g.cast_sql_base(id, safe_prefix);
    }
    let at_time_zone = g.ast.find_ancestor(id, &[Kind::AtTimeZone, Kind::Select]);
    if !at_time_zone.is_some_and(|node| g.ast.is(node, Kind::AtTimeZone)) {
        return g.cast_sql_base(id, safe_prefix);
    }
    let Some(to) = g.ast.child(id, "to") else {
        return g.cast_sql_base(id, safe_prefix);
    };
    let (_, precision) = cap_data_type_precision(&mut g.ast, to)?;
    // Do the cast explicitly to bypass the default handling
    let this = match g.ast.child(id, "this") {
        Some(this) => base_sql(g, this)?,
        None => "None".to_owned(),
    };
    Ok(format!("CAST({this} AS DATETIMEOFFSET({precision}))"))
}

// py: generators/fabric.py::FabricGenerator.attimezone_sql
fn attimezone(g: &mut Generator, id: NodeId) -> Sql {
    // Wrap the AT TIME ZONE expression in a cast to DATETIME2 if it contains a TIMESTAMPTZ
    let to = transforms::find_in_scope(&g.ast, id, Kind::Cast)
        .and_then(|cast| g.ast.child(cast, "to"))
        .filter(|&to| g.ast.is_type(to, &[DType::TIMESTAMPTZ]));
    let Some(to) = to else {
        return g.attimezone_sql(id);
    };
    let (_, precision) = cap_data_type_precision(&mut g.ast, to)?;
    let sql = g.attimezone_sql(id)?;
    // Don't wrap again if it's already cast to DATETIME2
    let already_cast = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::Cast)
            && g.ast
                .child(parent, "to")
                .is_some_and(|to| g.ast.is_type(to, &[DType::DATETIME2]))
    });
    Ok(match already_cast {
        true => sql,
        false => format!("CAST({sql} AS DATETIME2({precision}))"),
    })
}

// py: generators/fabric.py::FabricGenerator.unixtotime_sql
fn unixtotime(g: &mut Generator, id: NodeId) -> Sql {
    let seconds = g.ast.number("0");
    if let Some(scale) = g.ast.child(id, "scale")
        && !g.ast.eq(scale, seconds)
    {
        let scale = base_sql(g, scale)?;
        g.unsupported(&format!("UnixToTime scale {scale} is not supported by Fabric"))?;
        return Ok(String::new());
    }
    // Convert the unix timestamp to microseconds and round to avoid decimals
    let million = g.ast.number("1e6");
    let microseconds = match g.ast.child(id, "this") {
        Some(timestamp) => g
            .ast
            .binop(timestamp, Kind::Mul, &Convert::Node(million), false),
        // `None * literal` multiplies from the other side: `NULL * 1e6`
        None => g.ast.binop(million, Kind::Mul, &Convert::Null, true),
    };
    let zero = g.ast.number("0");
    let args = [("this", microseconds.into()), ("decimals", zero.into())];
    let rounded = g.ast.create(Kind::Round, args);
    let big_int = g.ast.data_type(DType::BIGINT);
    let rounded = g.ast.cast(rounded, &Value::Node(big_int), &[], true)?;

    let epoch = g.ast.string("1970-01-01");
    let data_type = g.ast.data_type(DType::DATETIME2);
    let six = g.ast.number("6");
    let param = g.ast.create(Kind::DataTypeParam, [("this", six.into())]);
    g.ast.set(data_type, "expressions", vec![param]);
    let epoch = g.ast.cast(epoch, &Value::Node(data_type), &[], true)?;

    let unit = g.ast.string("MICROSECONDS");
    let args = [
        ("this", epoch.into()),
        ("expression", rounded.into()),
        ("unit", unit.into()),
    ];
    let date_add = g.ast.create(Kind::DateAdd, args);
    g.sql(date_add)
}
