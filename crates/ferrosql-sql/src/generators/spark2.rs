use super::GeneratorPort;
use super::func_of;
use super::hive::{self};
use super::value;
use crate::ast::{DType, FROM_DUCKDB, FROM_SPARK, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &[],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.cast_sql = cast_sql;
}

pub(crate) fn is_cast_hook(fun: fn(&mut Generator, NodeId, Option<&str>) -> Sql) -> bool {
    std::ptr::fn_addr_eq(
        fun,
        cast_sql as fn(&mut Generator, NodeId, Option<&str>) -> Sql,
    )
}

// py: generators/spark2.py::_array_sort_sql
fn array_sort_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "expression") {
        return func_of(g, id, "ARRAY_SORT", &["this", "expression"]);
    }
    // ARRAY_SORT puts NULLs last, while SORT_ARRAY puts them first exactly when ascending
    let Some((asc, nulls_first)) = helpers::array_sort_order(&g.ast, id) else {
        let same = match (g.ast.child(id, "nulls_first"), g.ast.child(id, "asc")) {
            (Some(nulls_first), Some(asc)) => g.ast.eq(nulls_first, asc),
            _ => g.ast.get(id, "nulls_first") == g.ast.get(id, "asc"),
        };
        if !same {
            g.unsupported("SORT_ARRAY puts NULLs first exactly when ascending")?;
        }
        return func_of(g, id, "SORT_ARRAY", &["this", "asc"]);
    };
    let nulls_first = nulls_first == Some(true);
    if asc {
        let name = if nulls_first {
            "SORT_ARRAY"
        } else {
            "ARRAY_SORT"
        };
        return func_of(g, id, name, &["this"]);
    }
    if nulls_first {
        let sorted = func_of(g, id, "ARRAY_SORT", &["this"])?;
        return g.func("REVERSE", &[sorted.into()]);
    }
    let this = value(g, id, "this");
    let descending = make!(g.ast, Kind::Boolean, this = false);
    g.func("SORT_ARRAY", &[this, descending.into()])
}

// py: generators/spark2.py::_json_format_sql
fn json_format_sql(g: &mut Generator, id: NodeId) -> Sql {
    let parsed = g
        .ast
        .child(id, "this")
        .filter(|&this| helpers::is_parse_json(&g.ast, this));
    let Some(this) = parsed else {
        return func_of(g, id, "TO_JSON", &["this", "options"]);
    };
    let string = g
        .ast
        .child(this, "this")
        .filter(|&json| g.ast.is_string(json));
    let Some(json) = string else {
        // a PARSE_JSON which stays gives a VARIANT, so TO_JSON has to stay too
        if g.keeps_parse_json(this) {
            return func_of(g, id, "TO_JSON", &["this", "options"]);
        }
        return g.sql(this);
    };
    // FROM_JSON requires a nested type, so the string is wrapped in an array
    let wrapped = format!("[{}]", g.ast.name(json));
    let wrapped: Value = g.ast.string(&wrapped).into();
    let schema = g.func("SCHEMA_OF_JSON", std::slice::from_ref(&wrapped))?;
    let from_json = g.func("FROM_JSON", &[wrapped, schema.into()])?;
    let to_json = g.func("TO_JSON", &[from_json.into()])?;
    // This strips the [, ] delimiters of the dummy array printed by TO_JSON
    g.func(
        "REGEXP_EXTRACT",
        &[to_json.into(), "'^.(.*).$'".into(), "1".into()],
    )
}

// py: generators/spark2.py::_map_sql
fn map_sql(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "keys") || !g.flag(id, "values") {
        return g.func("MAP", &[]);
    }
    func_of(g, id, "MAP_FROM_ARRAYS", &["keys", "values"])
}

// py: generators/spark2.py::_str_to_date
fn str_to_date(g: &mut Generator, id: NodeId) -> Sql {
    let format = hive::hive_format_time(g, id)?;
    let this = value(g, id, "this");
    match format.as_deref() {
        Some("'yyyy-MM-dd'") => g.func("TO_DATE", &[this]),
        _ => g.func("TO_DATE", &[this, format.into()]),
    }
}

// py: generators/spark2.py::_unix_to_time_sql
fn unix_to_time_sql(g: &mut Generator, id: NodeId) -> Sql {
    let timestamp = value(g, id, "this");
    let Some(scale) = g.ast.child(id, "scale") else {
        let args = g.format_args(&[timestamp], ", ")?;
        let name = g.normalize_func("from_unixtime");
        return Ok(format!("CAST({name}({args}) AS TIMESTAMP)"));
    };
    let number = g.ast.is_number(scale).then(|| g.ast.name(scale));
    let function = match number {
        Some("0") => Some("TIMESTAMP_SECONDS"),
        Some("3") => Some("TIMESTAMP_MILLIS"),
        Some("6") => Some("TIMESTAMP_MICROS"),
        _ => None,
    };
    if let Some(function) = function {
        return g.func(function, &[timestamp]);
    }
    let ten = g.ast.number("10");
    let power = make!(g.ast, Kind::Pow, this = ten, expression = scale);
    let seconds = make!(g.ast, Kind::Div, this = timestamp, expression = power);
    g.func("TIMESTAMP_SECONDS", &[seconds.into()])
}

// py: generators/spark2.py::_unalias_pivot
pub fn unalias_pivot(
    ast: &mut crate::ast::Ast,
    id: NodeId,
) -> Result<NodeId, crate::errors::SqlglotError> {
    if !ast.is(id, Kind::From) {
        return Ok(id);
    }
    let Some(table) = ast.child(id, "this") else {
        return Ok(id);
    };
    let pivot = ast
        .get(table, "pivots")
        .items()
        .first()
        .and_then(Value::as_node);
    let Some(pivot) = pivot else {
        return Ok(id);
    };
    if ast.alias(pivot).is_empty() {
        return Ok(id);
    }
    let Some(alias) = ast.child(pivot, "alias") else {
        return Ok(id);
    };
    ast.pop(alias);
    let star = make!(ast, Kind::Star);
    let source = ast.copy(table);
    let from = make!(ast, Kind::From, this = source);
    let select = make!(ast, Kind::Select, expressions = vec![star], from_ = from);
    let subquery = make!(ast, Kind::Subquery, this = select, alias);
    ast.replace(table, subquery);
    Ok(make!(ast, Kind::From, this = subquery))
}

// py: generators/spark2.py::temporary_storage_provider
pub(super) fn temporary_storage_provider(
    ast: &mut crate::ast::Ast,
    id: NodeId,
) -> Result<NodeId, crate::errors::SqlglotError> {
    // spark2, spark, Databricks require a storage provider for temporary tables
    let properties = helpers::required(ast, id, "properties")?;
    let provided = ast.expressions(properties).iter().any(|property| {
        property
            .as_node()
            .is_some_and(|property| ast.is(property, Kind::FileFormatProperty))
    });
    if provided {
        return Ok(id);
    }
    let parquet = ast.string("parquet");
    let provider = make!(ast, Kind::FileFormatProperty, this = parquet);
    ast.append(properties, "expressions", provider);
    Ok(id)
}

/// Spark's `TRUNC` knows years, quarters, months and weeks, and is NULL for any other unit.
// py: generators/spark2.py::Spark2Generator.TRANSFORMS
fn date_trunc_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut unit = helpers::weekstart_unit_to_str(g, id, "DAY", false)?;
    let this = value(g, id, "this");
    // only what was parsed, and not from Spark, where these units are NULL as well
    if *g.ast[id].meta.get(FROM_SPARK) == Value::Bool(false)
        && let Some(written) = unit.filter(|&unit| g.ast.is_string(unit))
        && let Some(operand) = g.ast.child(id, "this")
    {
        match g.ast.name(written).to_ascii_uppercase().as_str() {
            "DAY" => {
                let date = helpers::cast(&mut g.ast, operand, DType::DATE)?;
                return g.sql(date);
            }
            "HOUR" | "MINUTE" | "SECOND" | "MILLISECOND" | "MICROSECOND" => {
                return match g.ast.is_type(operand, &[DType::DATE]) {
                    true => g.sql(operand),
                    false => g.func("DATE_TRUNC", &[written.into(), this]),
                };
            }
            "ISOWEEK" => unit = Some(g.ast.string("WEEK")),
            "YEAR" | "YYYY" | "YY" | "QUARTER" | "MONTH" | "MM" | "MON" | "WEEK" => {}
            // reported above
            "WEEK_OF_MONTH" | "WEEK_OF_YEAR" => {}
            name => g.unsupported(&format!("Spark cannot truncate a date to {name}"))?,
        }
    }
    g.func("TRUNC", &[this, unit.into()])
}

/// `-1`, `(-1)` or `-(1)`.
fn is_negative(g: &Generator, mut index: NodeId) -> bool {
    let mut negative = false;
    while g.ast.is_any(index, &[Kind::Paren, Kind::Neg]) {
        negative ^= g.ast.is(index, Kind::Neg);
        match g.ast.child(index, "this") {
            Some(this) => index = this,
            None => break,
        }
    }
    negative && helpers::int_value(&g.ast, index).is_some_and(|index| index > 0)
}

fn or_default(g: &mut Generator, id: NodeId, key: &str, number: &str) -> Value {
    match g.ast.child(id, key) {
        Some(node) => node.into(),
        None => g.ast.number(number).into(),
    }
}

fn sha2(g: &mut Generator, id: NodeId) -> Sql {
    let length = or_default(g, id, "length", "256");
    let this = value(g, id, "this");
    g.func("SHA2", &[this, length])
}

fn unhex(g: &mut Generator, sql: String) -> Sql {
    g.func("UNHEX", &[sql.into()])
}

fn from_transform(g: &mut Generator, id: NodeId) -> Sql {
    transforms::preprocess(g, id, &[unalias_pivot], None)
}

pub(crate) fn is_from_transform(fun: SqlFn) -> bool {
    std::ptr::fn_addr_eq(fun, from_transform as SqlFn)
}

// py: generators/spark2.py::Spark2Generator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ArraySort => array_sort_sql,
        Kind::ArraySum => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!(
                "AGGREGATE({this}, 0, (acc, x) -> acc + x, acc -> acc)"
            ))
        },
        Kind::ArraySlice => helpers::array_slice_to_slice_sql,
        Kind::AtTimeZone => |g, id| func_of(g, id, "FROM_UTC_TIMESTAMP", &["this", "zone"]),
        Kind::Create => |g, id| {
            let steps: [transforms::Transform; 3] = [
                transforms::remove_unique_constraints,
                |ast, id| {
                    transforms::ctas_with_tmp_tables_to_create_tmp_view(
                        ast,
                        id,
                        temporary_storage_provider,
                    )
                },
                transforms::move_schema_columns_to_partitioned_by,
            ];
            transforms::preprocess(g, id, &steps, None)
        },
        Kind::DateTrunc => date_trunc_sql,
        // DAYOFWEEK starts at Sunday = 1, ISO starts at Monday = 1.
        Kind::DayOfWeekIso => |g, id| {
            let day = func_of(g, id, "DAYOFWEEK", &["this"])?;
            Ok(format!("(({day} + 5) % 7 + 1)"))
        },
        Kind::From => from_transform,
        Kind::FromTimeZone => |g, id| func_of(g, id, "TO_UTC_TIMESTAMP", &["this", "zone"]),
        Kind::JSONFormat => json_format_sql,
        Kind::Map => map_sql,
        Kind::Pivot => {
            |g, id| transforms::preprocess(g, id, &[transforms::unqualify_pivot_fields], None)
        }
        Kind::RegexpReplace => |g, id| {
            let replacement = match g.ast.child(id, "replacement") {
                Some(replacement) => replacement,
                None => g.ast.string(""),
            };
            let args = [
                value(g, id, "this"),
                value(g, id, "expression"),
                replacement.into(),
                value(g, id, "position"),
            ];
            g.func("REGEXP_REPLACE", &args)
        },
        Kind::SHA1Digest => |g, id| {
            let sha = func_of(g, id, "SHA", &["this"])?;
            unhex(g, sha)
        },
        Kind::SHA2 => sha2,
        Kind::SHA2Digest => |g, id| {
            let sha = sha2(g, id)?;
            unhex(g, sha)
        },
        Kind::StrToDate => str_to_date,
        Kind::StrToTime => |g, id| {
            let format = hive::hive_format_time(g, id)?;
            let this = value(g, id, "this");
            g.func("TO_TIMESTAMP", &[this, format.into()])
        },
        Kind::TimestampTrunc => |g, id| helpers::timestamptrunc_sql(g, id, "DATE_TRUNC", false),
        Kind::UnixToTime => unix_to_time_sql,
        _ => return None,
    })
}

fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Cast => Generator::cast_entry,
        Kind::WithinGroup => withingroup_sql,
        Kind::DateAdd => dateadd_sql,
        Kind::FileFormatProperty => fileformatproperty_sql,
        Kind::OptionsProperty => |g, id| {
            let options = g.expressions(id, Expressions::flat("expressions"))?;
            Ok(format!("OPTIONS ({options})"))
        },
        Kind::AlterColumn => altercolumn_sql,
        Kind::RenameColumn => Generator::renamecolumn_sql,
        Kind::Bracket => bracket_sql,
        Kind::Struct => Generator::struct_sql,
        Kind::Format => format_sql,
        _ => return None,
    })
}

// py: generators/spark2.py::Spark2Generator.withingroup_sql
fn withingroup_sql(g: &mut Generator, id: NodeId) -> Sql {
    let kind = g.ast.child(id, "this").map(|this| g.ast[this].kind);
    let supported = g
        .flags
        .ordered_percentile_min_versions
        .and_then(|versions| versions.iter().find(|(k, _)| Some(*k) == kind))
        .is_some_and(|(_, min)| version_at_least(g, min));
    if !supported {
        let percentile = transforms::remove_within_group_for_percentiles(&mut g.ast, id)?;
        if percentile != id {
            return g.sql(percentile);
        }
    }
    g.withingroup_sql(id)
}

pub(super) fn version_at_least(g: &Generator, min: &[i64]) -> bool {
    let (major, minor, patch) = g.dialect.version;
    [major, minor, patch].as_slice() >= min
}

// py: generators/spark2.py::Spark2Generator.dateadd_sql
pub(super) fn dateadd_sql(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.text(id, "unit").to_uppercase();
    let sub_day = matches!(
        unit.as_str(),
        "HOUR" | "MINUTE" | "SECOND" | "MILLISECOND" | "MICROSECOND"
    );
    let literal = g
        .ast
        .child(id, "expression")
        .is_some_and(|amount| g.ast.is_number(amount) || g.ast.is_string(amount));
    if sub_day && !literal {
        g.unsupported("Spark 2 does not support non-literal sub-day date arithmetic")?;
    }
    hive::dateadd_sql(g, id)
}

// py: generators/spark2.py::Spark2Generator.cast_sql
fn cast_sql(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    let arg = g.ast.child(id, "this");
    let to = g.ast.child(id, "to");
    if let (Some(arg), Some(to)) = (arg, to) {
        if g.ast.is(arg, Kind::Literal)
            && g.ast.is_number(arg)
            && g.ast.is_type(to, &[DType::DECIMAL])
            && let [_, scale] = g.ast.expressions(to)
            && scale
                .as_node()
                .and_then(|scale| g.ast.child(scale, "this"))
                .is_some_and(|scale| g.ast.is(scale, Kind::Neg))
        {
            // Spark 2 supports negative scales in literals, but not in DECIMAL type syntax.
            return Ok(format!("{}BD", g.sql(arg)?));
        }
        let is_json_extract = g
            .ast
            .is_any(arg, &[Kind::JSONExtract, Kind::JSONExtractScalar])
            && !g.flag(arg, "variant_extract");
        // We can't use a non-nested type (eg. STRING) as a schema
        if g.flag(to, "nested") && (helpers::is_parse_json(&g.ast, arg) || is_json_extract) {
            let schema = format!("'{}'", g.sql_key(id, "to")?);
            let source = match is_json_extract {
                true => Value::from(arg),
                false => value(g, arg, "this"),
            };
            return g.func("FROM_JSON", &[source, schema.into()]);
        }
    }
    if helpers::is_parse_json(&g.ast, id) {
        return g.func("TO_JSON", &[arg.into()]);
    }
    g.cast_sql_base(id, safe_prefix)
}

// py: generators/spark2.py::Spark2Generator.fileformatproperty_sql
fn fileformatproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "hive_format") {
        return hive::fileformatproperty_sql(g, id);
    }
    Ok(format!("USING {}", g.ast.name(id).to_uppercase()))
}

// py: generators/spark2.py::Spark2Generator.altercolumn_sql
fn altercolumn_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "exists") {
        g.unsupported("ALTER COLUMN IF EXISTS is not supported by this dialect")?;
    }
    let this = g.sql_key(id, "this")?;
    let mut new_name = g.sql_key(id, "rename_to")?;
    if new_name.is_empty() {
        new_name.clone_from(&this);
    }
    let comment = g.sql_key(id, "comment")?;
    if new_name != this {
        return Ok(format!("RENAME COLUMN {this} TO {new_name}"));
    }
    if !comment.is_empty() {
        return Ok(format!("ALTER COLUMN {this} COMMENT {comment}"));
    }
    g.altercolumn_sql(id)
}

// py: generators/spark2.py::Spark2Generator.bracket_sql
pub(super) fn bracket_sql(g: &mut Generator, id: NodeId) -> Sql {
    if *g.ast.get(id, "safe") == Value::Bool(false) {
        return helpers::bracket_to_element_at_sql(g, id);
    }
    // only DuckDB's negative indexes are marked: they count from the end, as `ELEMENT_AT`'s do
    if g.ast[id].meta.get(FROM_DUCKDB).truthy()
        && let &[Value::Node(index)] = g.ast.expressions(id)
        && is_negative(g, index)
        && g.is_known_list(g.ast.child(id, "this"))?
    {
        let args = [value(g, id, "this"), index.into()];
        // out of bounds is NULL, as in DuckDB; Spark 2 is so without `TRY_`
        let name = match g.dialect.data.name {
            "spark2" => "ELEMENT_AT",
            _ => "TRY_ELEMENT_AT",
        };
        return g.func(name, &args);
    }
    g.bracket_sql(id)
}

// py: generators/spark2.py::Spark2Generator.format_sql
fn format_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "is_fmt") {
        return g.format_sql(id);
    }
    let mut args = vec![value(g, id, "this")];
    args.extend_from_slice(g.ast.expressions(id));
    g.func("FORMAT_STRING", &args)
}
