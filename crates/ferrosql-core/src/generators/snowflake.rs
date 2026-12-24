//! Port of `sqlglot/generators/snowflake.py`.

use super::GeneratorPort;

mod unnest;

use crate::optimizer::annotate_types::inferred_type;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::PropertiesLocation;
use crate::dialects::helpers::{self, GroupConcat, StrPosition};
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};
use crate::not_ported;
use crate::transforms::{self, preprocess};

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &[
        "altercolumn_sql",
        "arrayagg_sql",
        "cast_sql",
        "createable_sql",
        "describe_sql",
        "select_sql",
        "with_properties",
    ],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.cast_sql = cast;
    hooks.query.createable_sql = createable;
    hooks.query.with_properties = with_properties;
}

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::AlterColumn => altercolumn,
        Kind::AlterSet => alterset,
        Kind::ArrayAgg => arrayagg,
        Kind::Describe => describe,
        Kind::ApproxQuantile => approxquantile,
        Kind::Array => array,
        Kind::ArrayDistinct => array_distinct,
        Kind::ArrayToString => |g, id| call(g, "ARRAY_TO_STRING", id, &["this", "expression"]),
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::CurrentDate => currentdate,
        Kind::DataType => datatype,
        Kind::DateSub => datesub,
        Kind::Dot => dot,
        Kind::DynamicIdentifier => dynamicidentifier,
        Kind::Format => format_call,
        Kind::GeneratedAsIdentityColumnConstraint => identity,
        Kind::Generator => generator,
        Kind::Greatest => |g, id| extreme(g, id, "GREATEST"),
        Kind::JSONExtract => jsonextract,
        Kind::Log => log,
        Kind::Least => |g, id| extreme(g, id, "LEAST"),
        Kind::ModelAttribute => modelattribute,
        Kind::RowAccessProperty => rowaccessproperty,
        Kind::Show => show,
        Kind::SplitPart => splitpart,
        Kind::StrToTime => strtotime,
        Kind::Struct => struct_literal,
        Kind::TimeToStr => timetostr,
        Kind::TimestampFromParts => timestampfromparts,
        Kind::TimestampSub => timestampsub,
        Kind::ToNumber => tonumber,
        Kind::TryCast => trycast,
        Kind::Undrop => undrop,
        Kind::Unnest => unnest::unnest_sql,
        Kind::Uniform => uniform,
        Kind::Values => values,
        Kind::Window => window,
        Kind::WithinGroup => withingroup,
        _ => return None,
    };
    Some(method)
}

/// `TRANSFORMS` entries that only choose a name and arguments.
// py: generators/snowflake.py::SnowflakeGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::Array => |g, id| {
            preprocess(g, id, &[transforms::inherit_struct_field_names], None)
        },
        Kind::ArrayConcat => |g, id| helpers::array_concat_sql(g, id, "ARRAY_CAT"),
        Kind::ArrayAppend => |g, id| helpers::array_append_sql(g, id, "ARRAY_APPEND", false),
        Kind::ArrayPrepend => |g, id| helpers::array_append_sql(g, id, "ARRAY_PREPEND", false),
        Kind::ArrayContains => array_contains,
        Kind::ArrayPosition => |g, id| call(g, "ARRAY_POSITION", id, &["expression", "this"]),
        Kind::ArraySort => array_sort,
        Kind::AtTimeZone => |g, id| call(g, "CONVERT_TIMEZONE", id, &["zone", "this"]),
        Kind::CurrentTimestamp => |g, id| match g.flag(id, "sysdate") {
            true => g.func("SYSDATE", &[]),
            false => g.function_fallback_sql(id),
        },
        Kind::CurrentSchemas => |g, _| g.func("CURRENT_SCHEMAS", &[]),
        Kind::Localtime => |g, id| bare_or_call(g, id, "CURRENT_TIME"),
        Kind::Localtimestamp => |g, id| bare_or_call(g, id, "CURRENT_TIMESTAMP"),
        Kind::DateAdd => |g, id| helpers::date_delta_sql(g, id, "DATEADD", false),
        Kind::DateDiff | Kind::TsOrDsDiff => {
            |g, id| helpers::date_delta_sql(g, id, "DATEDIFF", false)
        }
        Kind::TsOrDsAdd => |g, id| helpers::date_delta_sql(g, id, "DATEADD", true),
        Kind::DatetimeAdd | Kind::TimestampAdd => {
            |g, id| helpers::date_delta_sql(g, id, "TIMESTAMPADD", false)
        }
        Kind::TimeAdd => |g, id| helpers::date_delta_sql(g, id, "TIMEADD", false),
        Kind::DatetimeDiff => helpers::timestampdiff_sql,
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::Decrypt => |g, id| {
            let keys = ["this", "passphrase", "aad", "encryption_method"];
            try_call(g, "DECRYPT", id, &keys)
        },
        Kind::DecryptRaw => |g, id| {
            let keys = ["this", "key", "iv", "aad", "encryption_method", "aead"];
            try_call(g, "DECRYPT_RAW", id, &keys)
        },
        Kind::Extract => extract,
        Kind::Filter => helpers::no_filter_sql,
        Kind::HandlerProperty => |g, id| Ok(format!("HANDLER = {}", g.sql_key(id, "this")?)),
        Kind::FileFormatProperty => |g, id| {
            let options = Expressions {
                sep: " ",
                ..Expressions::default()
            };
            Ok(format!("FILE_FORMAT=({})", g.expressions(id, options)?))
        },
        Kind::FromTimeZone => |g, id| {
            let [zone, this] = ["zone", "this"].map(|key| g.ast.get(id, key).clone());
            g.func("CONVERT_TIMEZONE", &[zone, "'UTC'".into(), this])
        },
        Kind::GenerateSeries => generate_series,
        Kind::GroupConcat => |g, id| {
            let options = GroupConcat {
                sep: Some(""),
                ..GroupConcat::default()
            };
            helpers::groupconcat_sql(g, id, options)
        },
        Kind::If => |g, id| helpers::if_sql(g, id, "IFF", "NULL".into()),
        Kind::RowAccessProperty => rowaccessproperty,
        Kind::InteractiveProperty => |_, _| Ok("INTERACTIVE".to_owned()),
        Kind::JSONArray => json_array,
        Kind::JSONExtractScalar => {
            |g, id| call(g, "JSON_EXTRACT_PATH_TEXT", id, &["this", "expression"])
        }
        Kind::JSONExtractArray | Kind::JSONValueArray => json_extract_value_array,
        Kind::JSONObject => |g, id| {
            let args = g.ast.expressions(id).to_vec();
            g.func("OBJECT_CONSTRUCT_KEEP_NULL", &args)
        },
        Kind::JSONPathRoot => |_, _| Ok(String::new()),
        Kind::Levenshtein => |g, id| {
            helpers::unsupported_args(g, id, &["ins_cost", "del_cost", "sub_cost"])?;
            g.rename_func_sql("EDITDISTANCE", id)
        },
        Kind::LocationProperty => |g, id| Ok(format!("LOCATION={}", g.sql_key(id, "this")?)),
        Kind::Map | Kind::VarMap => {
            |g, id| helpers::var_map_sql(g, id, "OBJECT_CONSTRUCT")
        }
        Kind::MakeInterval => |g, id| helpers::no_make_interval_sql(g, id, ", "),
        Kind::Max => helpers::max_or_greatest,
        Kind::Min => helpers::min_or_least,
        Kind::NthValue => helpers::nth_value_from_sql,
        Kind::ParseJSON => |g, id| try_call(g, "PARSE_JSON", id, &["this"]),
        Kind::ToBinary => |g, id| try_call(g, "TO_BINARY", id, &["this", "format"]),
        Kind::ToBoolean => |g, id| try_call(g, "TO_BOOLEAN", id, &["this"]),
        Kind::ToDouble => |g, id| try_call(g, "TO_DOUBLE", id, &["this", "format"]),
        Kind::ToFile => |g, id| try_call(g, "TO_FILE", id, &["this", "path"]),
        Kind::PartitionedByProperty => {
            |g, id| Ok(format!("PARTITION BY {}", g.sql_key(id, "this")?))
        }
        Kind::PercentileCont | Kind::PercentileDisc => |g, id| {
            preprocess(g, id, &[transforms::add_within_group_for_percentiles], None)
        },
        Kind::Pivot => |g, id| preprocess(g, id, &[unqualify_pivot_columns], None),
        Kind::RegexpExtract | Kind::RegexpExtractAll => regexp_extract,
        Kind::RegexpILike => regexp_ilike,
        Kind::Select => select,
        Kind::Rand => |g, id| call(g, "RANDOM", id, &["this"]),
        Kind::StrPosition => |g, id| {
            let options = StrPosition {
                func_name: "CHARINDEX",
                supports_position: true,
                ..StrPosition::default()
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::StrToDate => |g, id| with_format(g, id, "DATE"),
        Kind::TemporaryProperty => |g, id| {
            Ok(match g.flag(id, "scoped") {
                true => "SCOPED TEMPORARY".to_owned(),
                false => "TEMPORARY".to_owned(),
            })
        },
        Kind::TimeSlice => |g, id| {
            let unit = helpers::unit_to_str(&mut g.ast, id, "DAY");
            let [this, expression, kind] =
                ["this", "expression", "kind"].map(|key| g.ast.get(id, key).clone());
            g.func("TIME_SLICE", &[this, expression, unit.into(), kind])
        },
        Kind::Timestamp => helpers::no_timestamp_sql,
        Kind::TimestampDiff => {
            |g, id| call(g, "TIMESTAMPDIFF", id, &["unit", "expression", "this"])
        }
        Kind::TimestampTrunc => |g, id| helpers::timestamptrunc_sql(g, id, "DATE_TRUNC", false),
        Kind::TimeStrToTime => |g, id| helpers::timestrtotime_sql(g, id, false),
        Kind::TimeToUnix => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("EXTRACT(epoch_second FROM {this})"))
        },
        Kind::ToChar => |g, id| g.function_fallback_sql(id),
        Kind::TsOrDsToDate => |g, id| try_with_format(g, id, "TO_DATE"),
        Kind::TsOrDsToTime => |g, id| try_with_format(g, id, "TO_TIME"),
        Kind::UnixToTime => |g, id| call(g, "TO_TIMESTAMP", id, &["this", "scale"]),
        Kind::ArrayConcatAgg => |g, id| {
            let this = g.ast.get(id, "this").clone();
            let agg = g.ast.create(Kind::ArrayAgg, [("this", this)]);
            g.func("ARRAY_FLATTEN", &[agg.into()])
        },
        Kind::SHA2Digest => |g, id| {
            let this = g.ast.get(id, "this").clone();
            let length = match g.ast.child(id, "length") {
                Some(length) => length,
                None => g.ast.number("256"),
            };
            g.func("SHA2_BINARY", &[this, length.into()])
        },
        _ => return None,
    };
    Some(entry)
}

// ---- small shared shapes ----

/// `self.func(name, e.this, e.args.get(key), ...)`.
fn call(g: &mut Generator, name: &str, id: NodeId, keys: &[&str]) -> Sql {
    let args: Vec<Value> = keys.iter().map(|key| g.ast.get(id, key).clone()).collect();
    g.func(name, &args)
}

/// `call` with the `TRY_` prefix of a `safe` node.
fn try_call(g: &mut Generator, name: &str, id: NodeId, keys: &[&str]) -> Sql {
    let name = safe_name(g, id, name);
    call(g, &name, id, keys)
}

fn safe_name(g: &Generator, id: NodeId, name: &str) -> String {
    match g.flag(id, "safe") {
        true => format!("TRY_{name}"),
        false => name.to_owned(),
    }
}

fn with_format(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = g.ast.get(id, "this").clone();
    let format = helpers::generator_format_time(g, id)?;
    g.func(name, &[this, format.map_or(Value::None, Value::Str)])
}

fn try_with_format(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let name = safe_name(g, id, name);
    with_format(g, id, &name)
}

fn bare_or_call(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = g.ast.get(id, "this").clone();
    match this.truthy() {
        true => g.func(name, &[this]),
        false => Ok(name.to_owned()),
    }
}

/// `expression * -1`.
fn negated(g: &mut Generator, expression: NodeId) -> NodeId {
    let wrapped = match g.ast.is(expression, Kind::Binary) {
        true => g.ast.create(Kind::Paren, [("this", expression.into())]),
        false => expression,
    };
    let minus_one = g.ast.number("-1");
    let args = [("this", wrapped.into()), ("expression", minus_one.into())];
    g.ast.create(Kind::Mul, args)
}

// ---- TRANSFORMS functions ----

// py: generators/snowflake.py::SnowflakeGenerator.TRANSFORMS
fn array_contains(g: &mut Generator, id: NodeId) -> Sql {
    let mut element = g.ast.get(id, "expression").clone();
    if g.ast.get(id, "ensure_variant") != &Value::Bool(false)
        && let Some(node) = element.as_node()
    {
        let variant = Value::DType(DType::VARIANT);
        element = g.ast.cast(node, &variant, &[], false)?.into();
    }
    let this = g.ast.get(id, "this").clone();
    g.func("ARRAY_CONTAINS", &[element, this])
}

// py: generators/snowflake.py::_array_sort_sql
fn array_sort(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "expression") {
        g.unsupported(
            "Snowflake's ARRAY_SORT does not support a comparator.",
        )?;
    }
    let mut asc = g.ast.child(id, "asc");
    let mut nulls_first = g.ast.child(id, "nulls_first");
    let boolean = |g: &Generator, node: Option<NodeId>, value: bool| {
        node.is_some_and(|node| {
            g.ast.is(node, Kind::Boolean) && g.ast.this(node) == &Value::Bool(value)
        })
    };
    if asc.is_none() && boolean(g, nulls_first, false) {
        nulls_first = None;
    } else if asc.is_none() && nulls_first.is_some() {
        asc = Some(g.ast.create(Kind::Boolean, [("this", true.into())]));
    } else if boolean(g, asc, false) && boolean(g, nulls_first, true) {
        nulls_first = None;
    }
    let this = g.ast.get(id, "this").clone();
    let args = [this, asc.into(), nulls_first.into()];
    g.func("ARRAY_SORT", &args)
}

// py: generators/snowflake.py::SnowflakeGenerator.TRANSFORMS
fn extract(g: &mut Generator, id: NodeId) -> Sql {
    let part = g.extract_date_part(id)?;
    let expression = g.ast.get(id, "expression").clone();
    g.func("DATE_PART", &[part.into(), expression])
}

// py: generators/snowflake.py::SnowflakeGenerator.TRANSFORMS
fn generate_series(g: &mut Generator, id: NodeId) -> Sql {
    let (Some(start), Some(mut end)) = (g.ast.child(id, "start"), g.ast.child(id, "end")) else {
        return Err(SqlglotError::Value("'start'".to_owned()));
    };
    if !g.flag(id, "is_end_exclusive") {
        let one = g.ast.number("1");
        let left = match g.ast.is(end, Kind::Binary) {
            true => g.ast.create(Kind::Paren, [("this", end.into())]),
            false => end,
        };
        let args = [("this", left.into()), ("expression", one.into())];
        end = g.ast.create(Kind::Add, args);
    }
    let step = g.ast.get(id, "step").clone();
    g.func("ARRAY_GENERATE_RANGE", &[start.into(), end.into(), step])
}

// py: generators/snowflake.py::SnowflakeGenerator.TRANSFORMS
fn json_array(g: &mut Generator, id: NodeId) -> Sql {
    let args = g.ast.expressions(id).to_vec();
    let array = g.func("ARRAY_CONSTRUCT", &args)?;
    g.func("TO_VARIANT", &[Value::Str(array)])
}

// py: generators/snowflake.py::_json_extract_value_array_sql
fn json_extract_value_array(g: &mut Generator, id: NodeId) -> Sql {
    let [this, path] = ["this", "expression"].map(|key| g.ast.get(id, key).clone());
    let args = [("this", this), ("expression", path)];
    let extract = g.ast.create(Kind::JSONExtract, args);
    let ident = g.ast.identifier("x", None);
    let body = if g.ast.is(id, Kind::JSONValueArray) {
        let varchar = Value::DType(DType::VARCHAR);
        g.ast.cast(ident, &varchar, &[], true)?
    } else {
        let name = g.sql(ident)?;
        let call = format!("TO_JSON({name})");
        g.ast.create(Kind::ParseJSON, [("this", call.into())])
    };
    let args = [("expressions", vec![ident].into()), ("this", body.into())];
    let lambda = g.ast.create(Kind::Lambda, args);
    g.func("TRANSFORM", &[extract.into(), lambda.into()])
}

// py: generators/snowflake.py::_regexpextract_sql
fn regexp_extract(g: &mut Generator, id: NodeId) -> Sql {
    let mut group = g.ast.child(id, "group");
    let mut parameters = g.ast.child(id, "parameters");
    let has_e = parameters.is_some_and(|p| g.ast.is_string(p) && g.ast.name(p).contains('e'));
    if g.flag(id, "inferred_group")
        || (!has_e && group.is_some_and(|group| g.ast.name(group) == "0"))
    {
        group = None;
    }
    if parameters.is_none() && group.is_some() {
        parameters = Some(g.ast.string("c"));
    }
    let mut occurrence = g.ast.child(id, "occurrence");
    if occurrence.is_none() && parameters.is_some() {
        occurrence = Some(g.ast.number("1"));
    }
    let mut position = g.ast.child(id, "position");
    if position.is_none() && occurrence.is_some() {
        position = Some(g.ast.number("1"));
    }
    let name = match g.ast.is(id, Kind::RegexpExtract) {
        true => "REGEXP_SUBSTR",
        false => "REGEXP_SUBSTR_ALL",
    };
    let [this, expression] = ["this", "expression"].map(|key| g.ast.get(id, key).clone());
    let args = [
        this,
        expression,
        position.into(),
        occurrence.into(),
        parameters.into(),
        group.into(),
    ];
    g.func(name, &args)
}

// py: generators/snowflake.py::_regexpilike_sql
fn regexp_ilike(g: &mut Generator, id: NodeId) -> Sql {
    let mut flag = g.ast.text(id, "flag").to_owned();
    if !flag.contains('i') {
        flag.push('i');
    }
    let [this, expression] = ["this", "expression"].map(|key| g.ast.get(id, key).clone());
    let flag = g.ast.string(&flag);
    g.func("REGEXP_LIKE", &[this, expression, flag.into()])
}

// py: generators/snowflake.py::_unqualify_pivot_columns
pub fn unqualify_pivot_columns(
    ast: &mut crate::ast::Ast,
    expression: NodeId,
) -> Result<NodeId, SqlglotError> {
    if !ast.is(expression, Kind::Pivot) {
        return Ok(expression);
    }
    if ast.get(expression, "unpivot").truthy() {
        return transforms::unqualify_columns(ast, expression);
    }
    let fields = helpers::nodes(ast, expression, "fields");
    for field in fields {
        if let Some(&first) = helpers::nodes(ast, field, "expressions").first()
            && ast.is(first, Kind::PivotAny)
        {
            let unqualified = transforms::unqualify_columns(ast, first)?;
            ast.set_at(field, "expressions", unqualified, 0, true);
        }
    }
    Ok(expression)
}

// py: generators/snowflake.py::SnowflakeGenerator.TRANSFORMS
fn select(g: &mut Generator, id: NodeId) -> Sql {
    preprocess(
        g,
        id,
        &[
            |ast, id| transforms::eliminate_window_clause(ast, id, None),
            transforms::eliminate_distinct_on,
            |ast, id| transforms::explode_projection_to_unnest(ast, id, 0, false),
            transforms::eliminate_semi_and_anti_joins,
            unnest::generate_date_array,
            unnest::qualify_unnested_columns,
            unnest::dot_variant_lookup,
        ],
        Some(select_statement),
    )
}

// py: generators/snowflake.py::SnowflakeGenerator.select_sql
fn select_statement(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.child(id, "offset").is_some() {
        let limit = g.ast.child(id, "limit");
        let unlimited = limit.is_none_or(|limit| {
            g.ast.is(limit, Kind::Limit)
                && g.ast
                    .child(limit, "expression")
                    .is_some_and(|all| g.ast.is(all, Kind::Var) && g.ast.name(all) == "ALL")
        });
        if unlimited {
            let null = g.ast.create(Kind::Null, []);
            g.ast.limit(id, null, false);
        }
    }
    g.select_sql(id)
}

// ---- <key>_sql methods ----

// py: generators/snowflake.py::SnowflakeGenerator.cast_sql
fn cast(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    for (dtype, name) in [
        (DType::GEOGRAPHY, "TO_GEOGRAPHY"),
        (DType::GEOMETRY, "TO_GEOMETRY"),
    ] {
        if g.ast.is_type(id, &[dtype]) {
            return call(g, name, id, &["this"]);
        }
    }
    g.cast_sql_base(id, safe_prefix)
}

// py: generators/snowflake.py::SnowflakeGenerator.trycast_sql
fn trycast(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "requires_string") {
        return g.trycast_sql(id);
    }
    if let Some(value) = g.ast.child(id, "this")
        && (g.ast.is_string(value)
            || helpers::TEXT_TYPES.contains(&inferred_type(&mut g.ast, value, &g.dialect)?))
    {
        return g.trycast_sql(id);
    }
    g.cast_sql(id, None)
}

// py: generators/snowflake.py::SnowflakeGenerator.datatype_sql
fn datatype(g: &mut Generator, id: NodeId) -> Sql {
    // VECTOR only accepts FLOAT, not its synonym DOUBLE
    if g.ast.is_type(id, &[DType::DOUBLE])
        && let Some(parent) = g.ast[id].parent
        && g.ast.is(parent, Kind::DataType)
        && g.ast.is_type(parent, &[DType::VECTOR])
    {
        return Ok("FLOAT".to_owned());
    }
    let fields = helpers::nodes(&g.ast, id, "expressions");
    let struct_types = [DType::STRUCT, DType::OBJECT, DType::UNION];
    if !fields.is_empty() && g.ast.is_type(id, &struct_types) {
        for field in fields {
            if g.ast.is(field, Kind::DataType) {
                return Ok("OBJECT".to_owned());
            }
            // OBJECT('foo' VARCHAR) is invalid: the case sensitive key becomes an identifier
            if g.ast.is(field, Kind::ColumnDef)
                && let Some(key) = g.ast.child(field, "this")
                && g.ast.is_string(key)
            {
                let name = g.ast.name(field).to_owned();
                let identifier = g.ast.identifier(&name, Some(true));
                g.ast.replace(key, identifier);
            }
        }
    }
    g.datatype_sql(id)
}

// py: generators/snowflake.py::SnowflakeGenerator.tonumber_sql
fn tonumber(g: &mut Generator, id: NodeId) -> Sql {
    let is_default = |g: &Generator, key, default| {
        g.ast
            .child(id, key)
            .is_some_and(|n| g.ast.is(n, Kind::Literal) && g.ast.name(n) == default)
    };
    let default_precision = is_default(g, "precision", "38");
    let default_scale = is_default(g, "scale", "0");
    let [this, format, mut precision, mut scale] =
        ["this", "format", "precision", "scale"].map(|key| g.ast.get(id, key).clone());
    if default_scale {
        scale = Value::None;
        if default_precision {
            precision = Value::None;
        }
    }
    let name = safe_name(g, id, "TO_NUMBER");
    g.func(&name, &[this, format, precision, scale])
}

// py: generators/snowflake.py::SnowflakeGenerator.timestampfromparts_sql
fn timestampfromparts(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(milli) = g.ast.child(id, "milli") {
        g.ast.pop(milli);
        let left = match g.ast.is(milli, Kind::Binary) {
            true => g.ast.create(Kind::Paren, [("this", milli.into())]),
            false => milli,
        };
        let million = g.ast.number("1000000");
        let args = [("this", left.into()), ("expression", million.into())];
        let nano = g.ast.create(Kind::Mul, args);
        g.ast.set(id, "nano", nano);
    }
    g.rename_func_sql("TIMESTAMP_FROM_PARTS", id)
}

// py: generators/snowflake.py::SnowflakeGenerator.greatest_sql
// py: generators/snowflake.py::SnowflakeGenerator.least_sql
fn extreme(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let name = match g.ast.get(id, "ignore_nulls") {
        Value::Bool(false) => name.to_owned(),
        _ => format!("{name}_IGNORE_NULLS"),
    };
    let mut args = vec![g.ast.get(id, "this").clone()];
    args.extend_from_slice(g.ast.expressions(id));
    g.func(&name, &args)
}

// py: generators/snowflake.py::SnowflakeGenerator.generator_sql
fn generator(g: &mut Generator, id: NodeId) -> Sql {
    let mut args = Vec::new();
    for (name, key) in [("ROWCOUNT", "rowcount"), ("TIMELIMIT", "timelimit")] {
        if let Some(value) = g.ast.child(id, key) {
            let this = g.ast.var(Name::Str(name))?;
            let pair = [("this", this.into()), ("expression", value.into())];
            args.push(Value::Node(g.ast.create(Kind::Kwarg, pair)));
        }
    }
    g.func("GENERATOR", &args)
}

// py: generators/snowflake.py::SnowflakeGenerator.dynamicidentifier_sql
fn dynamicidentifier(g: &mut Generator, id: NodeId) -> Sql {
    let this = call(g, "IDENTIFIER", id, &["this"])?;
    if g.ast[id].args.contains_key("expressions") {
        let args = g.ast.expressions(id).to_vec();
        return g.call(&this, &args);
    }
    Ok(this)
}

// py: generators/snowflake.py::SnowflakeGenerator.undrop_sql
fn undrop(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let kind = g.ast.text(id, "kind").to_owned();
    let mut rename = g.sql_key(id, "rename")?;
    if !rename.is_empty() {
        rename = format!(" RENAME TO {rename}");
    }
    Ok(format!("UNDROP {kind} {this}{rename}"))
}

/// `prefix value`, or nothing for an empty value.
fn clause(g: &mut Generator, id: NodeId, key: &str, prefix: &str) -> Sql {
    let sql = g.sql_key(id, key)?;
    Ok(match sql.is_empty() {
        true => sql,
        false => format!("{prefix}{sql}"),
    })
}

// py: generators/snowflake.py::SnowflakeGenerator.show_sql
fn show(g: &mut Generator, id: NodeId) -> Sql {
    let word = |g: &Generator, key, word| if g.flag(id, key) { word } else { "" };
    let terse = word(g, "terse", "TERSE ");
    let iceberg = word(g, "iceberg", "ICEBERG ");
    let history = word(g, "history", " HISTORY");
    let like = clause(g, id, "like", " LIKE ")?;
    let scope_kind = g.sql_key(id, "scope_kind")?;
    let scope = g.sql_key(id, "scope")?;
    let mut scope = crate::generator::csv(&[scope_kind, scope], " ");
    if !scope.is_empty() {
        scope = format!(" IN {scope}");
    }
    let for_metric = clause(g, id, "for_metric", " FOR METRIC ")?;
    let starts_with = clause(g, id, "starts_with", " STARTS WITH ")?;
    let limit = g.sql_key(id, "limit")?;
    let from = clause(g, id, "from_", " FROM ")?;
    let mut privileges = g.expressions(id, Expressions::flat("privileges"))?;
    if !privileges.is_empty() {
        privileges = format!(" WITH PRIVILEGES {privileges}");
    }
    let name = g.ast.name(id).to_owned();
    Ok(format!(
        "SHOW {terse}{iceberg}{name}{history}{like}{scope}{for_metric}{starts_with}{limit}{from}{privileges}"
    ))
}

// py: generators/snowflake.py::SnowflakeGenerator.rowaccessproperty_sql
fn rowaccessproperty(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "this") {
        return Ok("ROW ACCESS".to_owned());
    }
    let mut on = String::new();
    if !g.ast.expressions(id).is_empty() {
        let columns = g.expressions(id, Expressions::flat("expressions"))?;
        on = format!(" ON ({columns})");
    }
    let this = g.sql_key(id, "this")?;
    Ok(format!("WITH ROW ACCESS POLICY {this}{on}"))
}

// py: generators/snowflake.py::SnowflakeGenerator.generatedasidentitycolumnconstraint_sql
fn identity(g: &mut Generator, id: NodeId) -> Sql {
    let mut sql = "AUTOINCREMENT".to_owned();
    for (key, keyword) in [("start", " START "), ("increment", " INCREMENT ")] {
        if let Some(value) = g.ast.child(id, key) {
            // Python interpolates the node itself
            sql.push_str(keyword);
            sql.push_str(&g.sql(value)?);
        }
    }
    let order = g.ast.get(id, "order");
    if !order.is_none() {
        sql.push_str(if order.truthy() { " ORDER" } else { " NOORDER" });
    }
    Ok(sql)
}

// py: generators/snowflake.py::SnowflakeGenerator.struct_sql
fn struct_literal(g: &mut Generator, id: NodeId) -> Sql {
    let fields = helpers::nodes(&g.ast, id, "expressions");
    if let [field] = fields[..] {
        let star_like = g.ast.is(field, Kind::ILike)
            && g.ast
                .child(field, "this")
                .is_some_and(|left| g.ast.is_star(left));
        if g.ast.is_star(field) || star_like {
            return Ok(format!("{{{}}}", g.sql(field)?));
        }
    }
    let mut args: Vec<Value> = Vec::with_capacity(fields.len() * 2);
    for (index, field) in fields.into_iter().enumerate() {
        if g.ast.is(field, Kind::PropertyEQ) {
            let key = match g.ast.child(field, "this") {
                Some(key) if g.ast.is(key, Kind::Identifier) => {
                    let name = g.ast.name(field).to_owned();
                    g.ast.string(&name).into()
                }
                key => Value::from(key),
            };
            args.push(key);
            args.push(g.ast.get(field, "expression").clone());
        } else {
            args.push(g.ast.string(&format!("_{index}")).into());
            args.push(field.into());
        }
    }
    g.func("OBJECT_CONSTRUCT", &args)
}

// py: generators/snowflake.py::SnowflakeGenerator.approxquantile_sql
fn approxquantile(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["weight", "accuracy"])?;
    call(g, "APPROX_PERCENTILE", id, &["this", "quantile"])
}

// py: generators/snowflake.py::SnowflakeGenerator.alterset_sql
fn alterset(g: &mut Generator, id: NodeId) -> Sql {
    let mut list = |key, sep| {
        g.expressions(
            id,
            Expressions {
                sep,
                ..Expressions::flat(key)
            },
        )
    };
    let exprs = list("expressions", ", ")?;
    let file_format = list("file_format", " ")?;
    let copy_options = list("copy_options", " ")?;
    let tag = list("tag", ", ")?;
    let mut sql = "SET".to_owned();
    if !exprs.is_empty() {
        sql += &format!(" {exprs}");
    }
    if !file_format.is_empty() {
        sql += &format!(" STAGE_FILE_FORMAT = ({file_format})");
    }
    if !copy_options.is_empty() {
        sql += &format!(" STAGE_COPY_OPTIONS = ({copy_options})");
    }
    if !tag.is_empty() {
        sql += &format!(" TAG {tag}");
    }
    Ok(sql)
}

// py: generators/snowflake.py::SnowflakeGenerator.strtotime_sql
fn strtotime(g: &mut Generator, id: NodeId) -> Sql {
    let target = g
        .ast
        .child(id, "target_type")
        .filter(|target| g.ast.is(*target, Kind::DataType))
        .or_else(|| g.ast.type_of(id));
    let dtype = target.map_or(Some(DType::TIMESTAMP), |t| g.ast.this(t).as_dtype());
    let name = match dtype {
        Some(DType::TIMESTAMPLTZ) => "TO_TIMESTAMP_LTZ",
        Some(DType::TIMESTAMPNTZ) => "TO_TIMESTAMP_NTZ",
        Some(DType::TIMESTAMPTZ) => "TO_TIMESTAMP_TZ",
        _ => "TO_TIMESTAMP",
    };
    let name = safe_name(g, id, name);
    with_format(g, id, &name)
}

// py: generators/snowflake.py::SnowflakeGenerator.timestampsub_sql
fn timestampsub(g: &mut Generator, id: NodeId) -> Sql {
    let Some(expression) = g.ast.child(id, "expression") else {
        return Err(SqlglotError::Value("'expression'".to_owned()));
    };
    let [this, unit] = ["this", "unit"].map(|key| g.ast.get(id, key).clone());
    let expression = negated(g, expression);
    let args = [("this", this), ("expression", expression.into()), ("unit", unit)];
    let add = g.ast.create(Kind::TimestampAdd, args);
    g.sql(add)
}

// py: generators/snowflake.py::SnowflakeGenerator.jsonextract_sql
fn jsonextract(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = g.ast.get(id, "this").clone();
    let is_json = this
        .as_node()
        .is_some_and(|n| g.ast.is_any(n, &[Kind::ParseJSON, Kind::JSONExtract]));
    if !is_json && !g.flag(id, "requires_json") {
        this = g.ast.create(Kind::ParseJSON, [("this", this)]).into();
    }
    let path = g.ast.get(id, "expression").clone();
    g.func("GET_PATH", &[this, path])
}

// py: generators/snowflake.py::SnowflakeGenerator.timetostr_sql
fn timetostr(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = g.ast.get(id, "this").clone();
    if let Some(node) = this.as_node()
        && g.ast.is_string(node)
    {
        let timestamp = Value::DType(DType::TIMESTAMP);
        this = g.ast.cast(node, &timestamp, &[], true)?.into();
    }
    let format = helpers::generator_format_time(g, id)?;
    g.func("TO_CHAR", &[this, format.map_or(Value::None, Value::Str)])
}

// py: generators/snowflake.py::SnowflakeGenerator.datesub_sql
fn datesub(g: &mut Generator, id: NodeId) -> Sql {
    match g.ast.child(id, "expression") {
        Some(value) => {
            let copy = g.ast.copy(value);
            let product = negated(g, copy);
            g.ast.replace(value, product);
        }
        None => g.unsupported(
            "DateSub cannot be transpiled if the subtracted count is unknown",
        )?,
    }
    helpers::date_delta_sql(g, id, "DATEADD", false)
}

// py: generators/snowflake.py::SnowflakeGenerator.array_sql
fn array(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(&first) = helpers::nodes(&g.ast, id, "expressions").first()
        && g.ast.is(first, Kind::Select)
        && g.ast.text(first, "kind").eq_ignore_ascii_case("STRUCT")
    {
        return struct_array(g, first);
    }
    helpers::inline_array_sql(g, id)
}

/// `array_sql` of `ARRAY(SELECT AS STRUCT ...)`: an `ARRAY_AGG` of `OBJECT_CONSTRUCT`s.
fn struct_array(g: &mut Generator, select: NodeId) -> Sql {
    let mut pairs = Vec::new();
    for expression in helpers::nodes(&g.ast, select, "expressions") {
        let value = match g.ast.is(expression, Kind::Alias) {
            true => g.ast.child(expression, "this").unwrap_or(expression),
            false => expression,
        };
        let name = g.ast.alias_or_name(expression).to_owned();
        let key = g.ast.string(&name);
        let args = [("this", key.into()), ("expression", value.into())];
        pairs.push(g.ast.create(Kind::PropertyEQ, args));
    }
    let object = g.ast.create(Kind::Struct, [("expressions", pairs.into())]);
    let aggregate = g.ast.create(Kind::ArrayAgg, [("this", object.into())]);
    g.ast.set(select, "kind", Value::None);
    g.ast.set(select, "expressions", vec![aggregate]);
    let subquery = g.ast.subquery(select, None, false)?;
    g.sql(subquery)
}

// py: generators/snowflake.py::SnowflakeGenerator.arraydistinct_sql
fn array_distinct(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = g.ast.get(id, "this").clone();
    if !g.flag(id, "check_null") {
        this = g.ast.create(Kind::ArrayCompact, [("this", this)]).into();
    }
    g.func("ARRAY_DISTINCT", &[this])
}

// py: generators/snowflake.py::SnowflakeGenerator.currentdate_sql
fn currentdate(g: &mut Generator, id: NodeId) -> Sql {
    let zone = g.sql_key(id, "this")?;
    if zone.is_empty() {
        return g.currentdate_sql(id);
    }
    let now = g.ast.create(Kind::CurrentTimestamp, []);
    let args = [("target_tz", zone.into()), ("timestamp", now.into())];
    let converted = g.ast.create(Kind::ConvertTimezone, args);
    let to = g.ast.data_type(DType::DATE);
    let args = [("this", converted.into()), ("to", to.into())];
    let cast = g.ast.create(Kind::Cast, args);
    g.sql(cast)
}

// py: generators/snowflake.py::SnowflakeGenerator.modelattribute_sql
fn modelattribute(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    Ok(format!("{this}!{}", g.sql_key(id, "expression")?))
}

// py: generators/snowflake.py::SnowflakeGenerator.splitpart_sql
fn splitpart(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "delimiter") {
        let space = g.ast.string(" ");
        g.ast.set(id, "delimiter", space);
    }
    if !g.flag(id, "part_index") {
        let one = g.ast.number("1");
        g.ast.set(id, "part_index", one);
    }
    g.rename_func_sql("SPLIT_PART", id)
}

// py: generators/snowflake.py::SnowflakeGenerator.uniform_sql
fn uniform(g: &mut Generator, id: NodeId) -> Sql {
    let mut gen_arg = g.ast.child(id, "gen");
    if let Some(seed) = g.ast.child(id, "seed") {
        gen_arg = Some(g.ast.create(Kind::Rand, [("this", seed.into())]));
    }
    let gen_arg = match gen_arg {
        Some(gen_arg) => gen_arg,
        None => g.ast.create(Kind::Rand, []),
    };
    let [this, expression] = ["this", "expression"].map(|key| g.ast.get(id, key).clone());
    g.func("UNIFORM", &[this, expression, gen_arg.into()])
}

// py: generators/snowflake.py::SnowflakeGenerator.values_sql
fn values(g: &mut Generator, id: NodeId) -> Sql {
    // `UNSUPPORTED_VALUES_EXPRESSIONS` turn VALUES into a union, which the base lacks
    let unsupported = [Kind::Map, Kind::StarMap, Kind::Struct, Kind::VarMap];
    let derived = g.ast.find_ancestor(id, &[Kind::From, Kind::Join]).is_some();
    if derived && g.ast.find(id, &unsupported, true).is_some() {
        return Err(not_ported("generator.py::Generator.values_sql as a union of selects"));
    }
    g.values_sql(id)
}

// py: generators/snowflake.py::SnowflakeGenerator.window_sql
fn window(g: &mut Generator, id: NodeId) -> Sql {
    let ranking = [Kind::FirstValue, Kind::LastValue, Kind::NthValue];
    let mut this = g.ast.child(id, "this");
    if let Some(wrapper) = this
        && g.ast.is_any(wrapper, &[Kind::RespectNulls, Kind::IgnoreNulls])
    {
        this = g.ast.child(wrapper, "this");
    }
    if this.is_some_and(|this| g.ast.is_any(this, &ranking))
        && let Some(spec) = g.ast.child(id, "spec")
    {
        let default = [
            ("kind", "ROWS"),
            ("start", "UNBOUNDED"),
            ("start_side", "PRECEDING"),
            ("end", "UNBOUNDED"),
            ("end_side", "FOLLOWING"),
        ];
        if default
            .iter()
            .all(|&(key, value)| g.ast.text(spec, key).eq_ignore_ascii_case(value))
        {
            g.ast.set(id, "spec", Value::None);
        }
    }
    g.window_sql(id)
}

// py: generators/snowflake.py::SnowflakeGenerator.withingroup_sql
fn withingroup(g: &mut Generator, id: NodeId) -> Sql {
    // Snowflake's MODE has no ordered-set syntax
    if let Some(mode) = g.ast.child(id, "this")
        && g.ast.is(mode, Kind::Mode)
        && !g.flag(mode, "this")
        && let Some(order) = g.ast.child(id, "expression")
        && g.ast.is(order, Kind::Order)
        && let [ordered] = helpers::nodes(&g.ast, order, "expressions")[..]
    {
        let value = g.ast.get(ordered, "this").clone();
        let mode = g.ast.create(Kind::Mode, [("this", value)]);
        return g.sql(mode);
    }
    g.withingroup_sql(id)
}

// py: generators/snowflake.py::SnowflakeGenerator.log_sql
fn log(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "expression") {
        return call(g, "LN", id, &["this"]);
    }
    Err(not_ported("generator.py::Generator.log_sql"))
}

// py: generators/snowflake.py::SnowflakeGenerator.dot_sql
fn dot(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(this) = g.ast.child(id, "this")
        && !g.ast.is(this, Kind::Dot)
        && inferred_type(&mut g.ast, this, &g.dialect)? == DType::STRUCT
    {
        // Colon notation for the top level STRUCT
        let this = g.sql(this)?;
        return Ok(format!("{this}:{}", g.sql_key(id, "expression")?));
    }
    g.dot_sql(id)
}

// py: generators/snowflake.py::SnowflakeGenerator.format_sql
fn format_call(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "is_fmt") {
        return Err(not_ported("generator.py::Generator.format_sql"));
    }
    if g.ast.name(id).eq_ignore_ascii_case("%s")
        && let [value] = g.ast.expressions(id)
    {
        let value = value.clone();
        return g.func("TO_CHAR", &[value]);
    }
    g.function_fallback_sql(id)
}

// py: generators/snowflake.py::SnowflakeGenerator.with_properties
fn with_properties(g: &mut Generator, id: NodeId) -> Sql {
    let prefix = g.sep("");
    g.properties(id, &prefix, " ", false)
}

// py: generators/snowflake.py::SnowflakeGenerator.altercolumn_sql
fn altercolumn(g: &mut Generator, id: NodeId) -> Sql {
    let sql = g.altercolumn_sql(id)?;
    // ALTER is written once for a list of columns
    Ok(match sql.strip_prefix("ALTER ") {
        Some(rest) if g.ast[id].index.is_some_and(|index| index > 0) => rest.to_owned(),
        _ => sql,
    })
}

// py: generators/snowflake.py::SnowflakeGenerator.describe_sql
fn describe(g: &mut Generator, id: NodeId) -> Sql {
    let mut kind = g.ast.text(id, "kind").to_owned();
    if kind.is_empty() {
        kind = "TABLE".to_owned();
    }
    if let Some(properties) = g.ast.child(id, "properties") {
        let options = Expressions {
            sep: " ",
            ..Expressions::default()
        };
        kind = format!("{} {kind}", g.expressions(properties, options)?);
    }
    let this = g.sql_key(id, "this")?;
    let expressions = g.expressions(id, Expressions::flat("expressions"))?;
    let expressions = spaced(expressions);
    Ok(format!("DESCRIBE {kind} {this}{expressions}"))
}

fn spaced(sql: String) -> String {
    match sql.is_empty() {
        true => sql,
        false => format!(" {sql}"),
    }
}

// py: generators/snowflake.py::SnowflakeGenerator.createable_sql
fn createable(
    g: &mut Generator,
    id: NodeId,
    located: &mut Vec<(PropertiesLocation, NodeId)>,
) -> Sql {
    let materialized = g.ast.find(id, &[Kind::MaterializedProperty], true);
    let grants_kinds = [Kind::CopyGrantsProperty, Kind::IgnoreGrantsProperty];
    let grants = g.ast.find(id, &grants_kinds, true);
    let is_view = g.ast.text(id, "kind").eq_ignore_ascii_case("VIEW");
    // Materialized views take COPY/IGNORE GRANTS before the column list
    let (true, Some(_), Some(grants), Some(schema)) =
        (is_view, materialized, grants, g.ast.child(id, "this"))
    else {
        return g.createable_sql_base(id, located);
    };
    located.retain(|&found| found != (PropertiesLocation::PostSchema, grants));
    let this_name = g.sql_key(schema, "this")?;
    let grants = g.sql(grants)?;
    let mut columns = g.schema_columns_sql(schema)?;
    if !columns.is_empty() {
        columns = g.sep(" ") + &columns;
    }
    Ok(format!("{this_name}{}{grants}{columns}", g.sep(" ")))
}

// py: generators/snowflake.py::SnowflakeGenerator.arrayagg_sql
fn arrayagg(g: &mut Generator, id: NodeId) -> Sql {
    // ORDER BY moves from ARRAY_AGG to a WITHIN GROUP clause
    let order = g
        .ast
        .child(id, "this")
        .filter(|&this| g.ast.is(this, Kind::Order));
    if let Some(order) = order
        && let Some(inner) = g.ast.child(order, "this")
    {
        g.ast.set(order, "this", Value::None);
        g.ast.set(id, "this", inner);
    }
    let sql = g.arrayagg_sql(id)?;
    let Some(order) = order else {
        return Ok(sql);
    };
    let args = [("this", sql.into()), ("expression", order.into())];
    let within = g.ast.create(Kind::WithinGroup, args);
    g.sql(within)
}

// py: generator.py::Generator.liststage_sql
pub(crate) fn liststage_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut pattern = g.sql_key(id, "pattern")?;
    if !pattern.is_empty() {
        pattern = format!(" PATTERN = {pattern}");
    }
    let this = g.sql_key(id, "this")?;
    Ok(format!("LIST {this}{pattern}"))
}

// py: generator.py::Generator.get_put_sql
pub(crate) fn get_put_sql(g: &mut Generator, id: NodeId) -> Sql {
    let properties = match g.ast.child(id, "properties") {
        Some(properties) => g.properties(properties, " ", " ", false)?,
        None => String::new(),
    };
    let this = g.sql_key(id, "this")?;
    let target = g.sql_key(id, "target")?;
    Ok(match g.ast[id].kind {
        Kind::Put => format!("PUT {this} {target}{properties}"),
        _ => format!("GET {target} {this}{properties}"),
    })
}
