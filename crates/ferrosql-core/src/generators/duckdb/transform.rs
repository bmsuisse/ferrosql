//! The functions behind `DuckDBGenerator.TRANSFORMS`.

use super::*;
use crate::ast::Ast;
use crate::expressions::Name;

type Res<T = NodeId> = Result<T, crate::errors::SqlglotError>;

/// `self.func(name, *keys)` of the node's arguments.
pub(super) fn call(g: &mut Generator, id: NodeId, name: &str, keys: &[&str]) -> Sql {
    let args: Vec<Value> = keys.iter().map(|key| arg(&g.ast, id, key)).collect();
    g.func(name, &args)
}

// py: generators/duckdb.py::DuckDBGenerator.TRANSFORMS
pub(super) fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Pivot => {
            |g, id| transforms::preprocess(g, id, &[unqualify_pivot_columns], None)
        }
        Kind::DateDiff | Kind::DatetimeDiff => date_diff,
        Kind::Select => |g, id| {
            transforms::preprocess(g, id, &[connect_by_to_recursive_cte, seq_to_range], None)
        },
        Kind::AnyValue => any_value,
        Kind::ApproxDistinct => helpers::approx_count_distinct_sql,
        Kind::Array => |g, id| {
            transforms::preprocess(
                g,
                id,
                &[transforms::inherit_struct_field_names],
                Some(helpers::inline_array_unless_query),
            )
        },
        Kind::ArrayAppend => |g, id| helpers::array_append_sql(g, id, "LIST_APPEND", false),
        Kind::ArrayPrepend => |g, id| helpers::array_append_sql(g, id, "LIST_PREPEND", true),
        Kind::ArrayCompact => helpers::array_compact_sql,
        Kind::ArrayConcat => |g, id| helpers::array_concat_sql(g, id, "LIST_CONCAT"),
        Kind::ArraySort => array_sort,
        Kind::ArrayContains => array_contains,
        Kind::ArrayRemove => |g, id| helpers::remove_from_array_using_filter(g, id, None, true),
        Kind::BitwiseAnd => |g, id| bitwise_op(g, id, "&"),
        Kind::BitwiseOr => |g, id| bitwise_op(g, id, "|"),
        Kind::CommentColumnConstraint => helpers::no_comment_column_constraint_sql,
        Kind::CurrentTime => |_, _| Ok("CURRENT_TIME".to_owned()),
        Kind::CurrentTimestamp => current_timestamp,
        Kind::Localtime => |g, id| {
            helpers::unsupported_args(g, id, &["this"])?;
            Ok("LOCALTIME".to_owned())
        },
        Kind::Dayname => |g, id| name_of(g, id, "DAYNAME", "%a"),
        Kind::Monthname => |g, id| name_of(g, id, "MONTHNAME", "%b"),
        Kind::DateAdd
        | Kind::DateSub
        | Kind::DatetimeSub
        | Kind::DatetimeAdd
        | Kind::TimeAdd
        | Kind::TimeSub
        | Kind::TimestampAdd
        | Kind::TimestampSub
        | Kind::TsOrDsAdd => date_delta,
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::Datetime => helpers::no_datetime_sql,
        Kind::DateToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            let format = g.dialect.dateint_format;
            Ok(format!("CAST(STRFTIME({this}, {format}) AS INT)"))
        },
        Kind::DiToDate => |g, id| {
            let this = g.sql_key(id, "this")?;
            let format = g.dialect.dateint_format;
            Ok(format!(
                "CAST(STRPTIME(CAST({this} AS TEXT), {format}) AS DATE)"
            ))
        },
        Kind::Decode => |g, id| helpers::encode_decode_sql(g, id, "DECODE", false),
        Kind::Encode => |g, id| helpers::encode_decode_sql(g, id, "ENCODE", false),
        Kind::GenerateSeries => {
            |g, id| helpers::generate_series_sql(g, id, "GENERATE_SERIES", Some("RANGE"))
        }
        Kind::Getbit => helpers::getbit_sql,
        Kind::IcebergProperty => |_, _| Ok(String::new()),
        Kind::JSONExtract => arrow_json_extract,
        Kind::JSONFormat => |g, id| {
            let sql = call(g, id, "TO_JSON", &["this", "options"])?;
            Ok(format!("CAST({sql} AS TEXT)"))
        },
        Kind::LogicalOr => |g, id| boolean_aggregate(g, id, "BOOL_OR"),
        Kind::LogicalAnd => |g, id| boolean_aggregate(g, id, "BOOL_AND"),
        Kind::MakeInterval => |g, id| helpers::no_make_interval_sql(g, id, " "),
        Kind::MonthsBetween => helpers::months_between_sql,
        Kind::RegexpILike => |g, id| {
            let flag = g.ast.string("i");
            let args = [
                arg(&g.ast, id, "this"),
                arg(&g.ast, id, "expression"),
                flag.into(),
            ];
            g.func("REGEXP_MATCHES", &args)
        },
        Kind::Return => |g, id| g.sql_key(id, "this"),
        Kind::ReturnsProperty => |g, id| {
            let table = g
                .ast
                .child(id, "this")
                .is_some_and(|this| g.ast.is(this, Kind::Schema));
            Ok(if table { "TABLE" } else { "" }.to_owned())
        },
        Kind::StrToUnix => |g, id| {
            let format = format_time(g, id)?;
            let args = [arg(&g.ast, id, "this"), format];
            let parsed = g.func("STRPTIME", &args)?;
            g.func("EPOCH", &[parsed.into()])
        },
        Kind::Struct => struct_sql,
        Kind::Time => helpers::no_time_sql,
        Kind::TimeStrToDate => |g, id| cast_this(g, id, DType::DATE),
        Kind::TimeStrToTime => |g, id| helpers::timestrtotime_sql(g, id, false),
        Kind::TimeStrToUnix => |g, id| {
            let this = required(&g.ast, id, "this")?;
            let time = cast(&mut g.ast, this, DType::TIMESTAMP)?;
            g.func("EPOCH", &[time.into()])
        },
        Kind::TimeToStr => |g, id| {
            let format = format_time(g, id)?;
            let args = [arg(&g.ast, id, "this"), format];
            g.func("STRFTIME", &args)
        },
        Kind::TsOrDiToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!(
                "CAST(SUBSTR(REPLACE(CAST({this} AS TEXT), '-', ''), 1, 8) AS INT)"
            ))
        },
        Kind::UnixToStr => |g, id| {
            let time = call(g, id, "TO_TIMESTAMP", &["this"])?;
            let format = format_time(g, id)?;
            g.func("STRFTIME", &[time.into(), format])
        },
        Kind::UnixToTime => unix_to_time,
        Kind::UnixToTimeStr => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("CAST(TO_TIMESTAMP({this}) AS TEXT)"))
        },
        Kind::YearOfWeek | Kind::YearOfWeekIso => |g, id| {
            let part = g.ast.var(Name::Str("ISOYEAR"))?;
            let parts = [("this", part.into()), ("expression", arg(&g.ast, id, "this"))];
            let extract = g.ast.create(Kind::Extract, parts);
            g.sql(extract)
        },
        Kind::Explode => |g, id| call(g, id, "UNNEST", &["this"]),
        _ => return None,
    })
}

/// `self.format_time(expression)` as a `self.func` argument.
fn format_time(g: &mut Generator, id: NodeId) -> Res<Value> {
    Ok(helpers::generator_format_time(g, id)?.map_or(Value::None, Value::from))
}

fn cast_this(g: &mut Generator, id: NodeId, to: DType) -> Sql {
    let this = required(&g.ast, id, "this")?;
    let node = cast(&mut g.ast, this, to)?;
    g.sql(node)
}

fn name_of(g: &mut Generator, id: NodeId, name: &str, format: &str) -> Sql {
    if g.flag(id, "abbreviated") {
        let format = g.ast.string(format);
        let args = [arg(&g.ast, id, "this"), format.into()];
        return g.func("STRFTIME", &args);
    }
    call(g, id, name, &["this"])
}

// py: generators/duckdb.py::_anyvalue_sql
fn any_value(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(having) = g.ast.child(id, "this")
        && g.ast.is(having, Kind::HavingMax)
    {
        let name = match g.flag(having, "max") {
            true => "ARG_MAX_NULL",
            false => "ARG_MIN_NULL",
        };
        return call(g, having, name, &["this", "expression"]);
    }
    g.function_fallback_sql(id)
}

// py: generators/duckdb.py::_array_sort_sql
fn array_sort(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["expression"])?;
    let Some((asc, nulls_first)) = helpers::array_sort_order(&g.ast, id) else {
        g.unsupported("LIST_SORT only takes literal orders")?;
        return call(g, id, "LIST_SORT", &["this"]);
    };
    if nulls_first != Some(true) {
        let name = if asc { "LIST_SORT" } else { "ARRAY_REVERSE_SORT" };
        return call(g, id, name, &["this"]);
    }
    let order = g.ast.string(if asc { "ASC" } else { "DESC" });
    let nulls = g.ast.string("NULLS FIRST");
    let args = [arg(&g.ast, id, "this"), order.into(), nulls.into()];
    g.func("LIST_SORT", &args)
}

// py: generators/duckdb.py::_array_contains_sql
fn array_contains(g: &mut Generator, id: NodeId) -> Sql {
    let func = call(g, id, "ARRAY_CONTAINS", &["this", "expression"])?;
    if !g.flag(id, "check_null") {
        return Ok(func);
    }
    Err(not_ported("generators/duckdb.py::_array_contains_sql check_null"))
}

// py: generators/duckdb.py::DuckDBGenerator._bitwise_op
fn bitwise_op(g: &mut Generator, id: NodeId, op: &str) -> Sql {
    prepare_binary_bitwise_args(g, id)?;
    let sql = g.binary(id, op)?;
    gen_with_cast_to_blob(g, id, sql)
}

// py: generators/duckdb.py::_is_binary
pub(super) fn is_binary(ast: &Ast, id: NodeId) -> bool {
    ast.is_type(id, &[DType::BINARY, DType::VARBINARY, DType::BLOB])
}

// py: generators/duckdb.py::_cast_to_bit
pub(super) fn cast_to_bit(ast: &mut Ast, mut id: NodeId) -> Res {
    if !is_binary(ast, id) {
        return Ok(id);
    }
    if ast.is(id, Kind::HexString) {
        let text = ast.this(id).as_str().unwrap_or("").to_owned();
        let text = ast.string(&text);
        id = ast.create(Kind::Unhex, [("this", text.into())]);
    }
    cast(ast, id, DType::BIT)
}

// py: generators/duckdb.py::_prepare_binary_bitwise_args
pub(super) fn prepare_binary_bitwise_args(g: &mut Generator, id: NodeId) -> Res<()> {
    for key in ["this", "expression"] {
        if let Some(side) = g.ast.child(id, key)
            && is_binary(&g.ast, side)
        {
            let bits = cast_to_bit(&mut g.ast, side)?;
            g.ast.set(id, key, bits);
        }
    }
    Ok(())
}

// py: generators/duckdb.py::_gen_with_cast_to_blob
pub(super) fn gen_with_cast_to_blob(g: &mut Generator, id: NodeId, sql: String) -> Sql {
    if !is_binary(&g.ast, id) {
        return Ok(sql);
    }
    Ok(format!("CAST({sql} AS BLOB)"))
}

// py: generators/duckdb.py::_cast_to_varchar
pub(super) fn cast_to_varchar(ast: &mut Ast, id: NodeId) -> Res {
    let typed = !ast.is_type(id, TEXT_TYPES) && !ast.is_type(id, &[DType::UNKNOWN]);
    match typed && ast.child(id, "_type").is_some() {
        true => cast(ast, id, DType::VARCHAR),
        false => Ok(id),
    }
}

fn boolean_aggregate(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let mut this = required(&g.ast, id, "this")?;
    if !g.ast.is_type(this, &[DType::BOOLEAN]) {
        this = cast(&mut g.ast, this, DType::BOOLEAN)?;
    }
    g.func(name, &[this.into()])
}

fn current_timestamp(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "sysdate") {
        return Ok("CURRENT_TIMESTAMP".to_owned());
    }
    let this = g.ast.var(Name::Str("CURRENT_TIMESTAMP"))?;
    let zone = g.ast.string("UTC");
    let parts = [("this", this.into()), ("zone", zone.into())];
    let shifted = g.ast.create(Kind::AtTimeZone, parts);
    g.sql(shifted)
}

// py: generators/duckdb.py::_date_delta_to_binary_interval_op
fn date_delta(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.child(id, "unit");
    let nanos = unit.is_some_and(|unit| {
        g.ast.is_any(unit, &[Kind::Var, Kind::Literal])
            && g.ast.name(unit).eq_ignore_ascii_case("NANOSECOND")
    });
    let value = g.ast.child(id, "expression");
    if nanos {
        return Err(not_ported("generators/duckdb.py NANOSECOND date delta"));
    }
    if let Some(value) = value
        && !g.ast.is(value, Kind::Interval)
        && g.ast.is_type(value, REAL_TYPES)
    {
        return Err(not_ported("generators/duckdb.py fractional date delta"));
    }
    helpers::date_delta_to_binary_interval_op(g, id, true)
}

// py: expressions/datatypes.py::DataType.REAL_TYPES
pub(super) const REAL_TYPES: &[DType] = &[
    DType::DOUBLE,
    DType::FLOAT,
    DType::BIGDECIMAL,
    DType::DECIMAL,
    DType::DECIMAL32,
    DType::DECIMAL64,
    DType::DECIMAL128,
    DType::DECIMAL256,
    DType::DECFLOAT,
    DType::MONEY,
    DType::SMALLMONEY,
    DType::UDECIMAL,
    DType::UDOUBLE,
];

// py: generators/duckdb.py::_arrow_json_extract_sql
pub(super) fn arrow_json_extract(g: &mut Generator, id: NodeId) -> Sql {
    let paths = helpers::nodes(&g.ast, id, "expressions");
    if g.ast.is(id, Kind::JSONExtract) && !paths.is_empty() {
        let mut all = vec![required(&g.ast, id, "expression")?];
        all.extend(paths);
        let list = g.ast.create(Kind::Array, [("expressions", all.into())]);
        let args = [arg(&g.ast, id, "this"), list.into()];
        let extract = g.func("JSON_EXTRACT", &args)?;
        return g.func("TO_JSON", &[extract.into()]);
    }
    let sql = helpers::arrow_json_extract_sql(g, id, None)?;
    let wrap = !g.flag(id, "same_parent")
        && g.ast[id].parent.is_some_and(|parent| {
            g.ast.is_any(
                parent,
                &[Kind::Binary, Kind::Bracket, Kind::In, Kind::Not],
            )
        });
    Ok(match wrap {
        true => format!("({sql})"),
        false => sql,
    })
}

// py: generators/duckdb.py::_struct_sql
fn struct_sql(g: &mut Generator, id: NodeId) -> Sql {
    let ancestor = g
        .ast
        .find_ancestor(id, &[Kind::Cast, Kind::Select])
        .filter(|&node| !g.ast.is(node, Kind::Select));
    let items = helpers::nodes(&g.ast, id, "expressions");
    if items.is_empty()
        && let Some(cast) = ancestor
        && let Some(to) = g.ast.child(cast, "to")
        && g.ast.is_type(to, &[DType::MAP])
    {
        return Ok("MAP()".to_owned());
    }
    // `STRUCT<a STRING>('x')` of BigQuery becomes `ROW('x') AS STRUCT(a TEXT)`
    let inline = g.ast.find(id, &[Kind::PropertyEQ], true).is_none()
        && ancestor.is_some_and(|cast| {
            g.ast.walk(cast, true).any(|node| {
                g.ast.is(node, Kind::DataType) && g.ast.is_type(node, &[DType::STRUCT])
            })
        });
    let mut args = Vec::with_capacity(items.len());
    for (i, item) in items.into_iter().enumerate() {
        let property = g.ast.is(item, Kind::PropertyEQ);
        let this = g.ast.child(item, "this");
        let value = match property {
            true => required(&g.ast, item, "expression")?,
            false => item,
        };
        if inline {
            args.push(g.sql(value)?);
            continue;
        }
        let key = match this {
            Some(this) if g.ast.is(this, Kind::Identifier) => {
                let name = g.ast.name(item).to_owned();
                let name = g.ast.string(&name);
                g.sql(name)?
            }
            _ if property => g.sql_key(item, "this")?,
            _ => {
                let name = g.ast.string(&format!("_{i}"));
                g.sql(name)?
            }
        };
        args.push(format!("{key}: {}", g.sql(value)?));
    }
    let args = args.join(", ");
    Ok(match inline {
        true => format!("ROW({args})"),
        false => format!("{{{args}}}"),
    })
}

// py: generators/duckdb.py::_unix_to_time_sql
fn unix_to_time(g: &mut Generator, id: NodeId) -> Sql {
    let scale = g.ast.child(id, "scale");
    let mut timestamp = required(&g.ast, id, "this")?;
    let target = g
        .ast
        .child(id, "target_type")
        .and_then(|target| g.ast.this(target).as_dtype());
    let name = scale.map(|scale| g.ast.name(scale).to_owned());
    match name.as_deref() {
        Some("3") => return g.func("EPOCH_MS", &[timestamp.into()]),
        Some("6") => return g.func("MAKE_TIMESTAMP", &[timestamp.into()]),
        None | Some("0") => {}
        Some(_) => {
            let ten = g.ast.number("10");
            let pow = helpers::anonymous(&mut g.ast, "POW", vec![ten].into());
            if let Some(scale) = scale {
                let ten = g.ast.number("10");
                g.ast
                    .set(pow, "expressions", vec![ten, scale]);
            }
            let parts = [("this", timestamp.into()), ("expression", pow.into())];
            timestamp = g.ast.create(Kind::Div, parts);
        }
    }
    let mut result = helpers::anonymous(&mut g.ast, "TO_TIMESTAMP", vec![timestamp].into());
    if matches!(target, Some(DType::TIMESTAMP | DType::TIMESTAMPNTZ)) {
        let zone = g.ast.string("UTC");
        let parts = [("this", result.into()), ("zone", zone.into())];
        result = g.ast.create(Kind::AtTimeZone, parts);
    }
    g.sql(result)
}

// py: generators/duckdb.py::connect_by_to_recursive_cte
fn connect_by_to_recursive_cte(ast: &mut Ast, id: NodeId) -> Res {
    let has_prior = ast.is(id, Kind::Select)
        && ast
            .child(id, "connect")
            .and_then(|connect| ast.child(connect, "connect"))
            .is_some_and(|predicate| ast.find(predicate, &[Kind::Prior], true).is_some());
    if has_prior && ast.child(id, "from_").is_some() && ast.get(id, "joins").items().is_empty() {
        return Err(not_ported("generators/duckdb.py::connect_by_to_recursive_cte"));
    }
    Ok(id)
}

// py: generators/duckdb.py::_seq_to_range_in_generator
fn seq_to_range(ast: &mut Ast, id: NodeId) -> Res {
    let generator = ast
        .child(id, "from_")
        .and_then(|from| ast.child(from, "this"))
        .filter(|&table| ast.is(table, Kind::TableFromRows))
        .and_then(|table| ast.child(table, "this"))
        .is_some_and(|this| ast.is(this, Kind::Generator));
    match ast.is(id, Kind::Select) && generator {
        true => Err(not_ported("generators/duckdb.py::_seq_to_range_in_generator")),
        false => Ok(id),
    }
}

// py: generators/duckdb.py::_unqualify_pivot_columns
fn unqualify_pivot_columns(ast: &mut Ast, id: NodeId) -> Res {
    // DuckDB requires unqualified pivot expressions; the source and CTEs have their own scope
    let mut clauses = Vec::new();
    for &(key, _) in ast[id].kind.info().arg_types {
        if key != "this" && key != "with_" {
            clauses.extend(ast.child(id, key));
            clauses.extend(helpers::nodes(ast, id, key));
        }
    }
    for clause in clauses {
        transforms::unqualify_columns(ast, clause)?;
    }
    Ok(id)
}

// py: generators/duckdb.py::_implicit_datetime_cast
fn implicit_datetime_cast(ast: &mut Ast, id: NodeId) -> Res {
    if !(ast.is(id, Kind::Literal) && ast.is_string(id)) {
        return Ok(id);
    }
    if ast.name(id).contains(':') {
        return Err(not_ported("generators/duckdb.py::TIMEZONE_PATTERN"));
    }
    cast(ast, id, DType::DATE)
}

// py: generators/duckdb.py::_date_diff_sql
fn date_diff(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.child(id, "unit");
    if unit.is_some_and(|unit| {
        g.ast.is_any(unit, &[Kind::Var, Kind::Literal])
            && g.ast.name(unit).eq_ignore_ascii_case("NANOSECOND")
    }) {
        return Err(not_ported("generators/duckdb.py NANOSECOND date diff"));
    }
    let week = unit.and_then(|unit| helpers::week_unit_to_dow(&g.ast, unit));
    if g.flag(id, "date_part_boundary") && week.is_some_and(|dow| dow != 0) {
        return Err(not_ported("generators/duckdb.py week boundary date diff"));
    }
    let end = required(&g.ast, id, "this")?;
    let start = required(&g.ast, id, "expression")?;
    let end = implicit_datetime_cast(&mut g.ast, end)?;
    let start = implicit_datetime_cast(&mut g.ast, start)?;
    let unit = helpers::unit_to_str(&mut g.ast, id, "DAY");
    g.func("DATE_DIFF", &[unit.into(), start.into(), end.into()])
}
