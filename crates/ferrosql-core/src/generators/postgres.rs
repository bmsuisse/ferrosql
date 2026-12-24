//! Port of `sqlglot/generators/postgres.py`. `merge_without_target_sql` (`normalize_identifier`)
//! and the base `bytestring_sql` for text byte strings are not ported.

use super::GeneratorPort;
use crate::optimizer::annotate_types::inferred_type;
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, GroupConcat, StrPosition};
use crate::dialects::{Dialect, Entry, NormalizationStrategy};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, Name};
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};
use crate::not_ported;
use crate::parser::ParserOptions;
use crate::transforms::{self, preprocess};

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["cast_sql", "with_properties", "_native_dayofweek_sql"],
    hooks,
    method,
    transform,
};

fn hooks(hooks: &mut GeneratorHooks) {
    hooks.expr.cast_sql = cast;
    hooks.query.with_properties = with_properties;
    hooks.expr.native_dayofweek_sql = native_dayofweek;
}

fn method(kind: Kind) -> Option<SqlFn> {
    let method: SqlFn = match kind {
        Kind::AlterSet => alterset,
        Kind::Array => array,
        Kind::ArrayContains => arraycontains,
        Kind::ArraySize => arraysize,
        Kind::AtTimeZone => attimezone,
        Kind::BitwiseNot => bitwisenot,
        Kind::Bracket => bracket,
        Kind::ByteString => bytestring,
        Kind::Cast => |g, id| g.cast_sql(id, None),
        Kind::ColumnDef => columndef,
        Kind::CommentColumnConstraint => |g, _| {
            unsupported(g, "Column comments are not supported in the CREATE statement")
        },
        Kind::ComputedColumnConstraint => computedcolumnconstraint,
        Kind::CurrentSchema => |g, id| {
            helpers::unsupported_args(g, id, &["this"])?;
            Ok("CURRENT_SCHEMA".to_owned())
        },
        Kind::CurrentTime => |g, id| {
            let precision = g.ast.get(id, "this").clone();
            match precision.truthy() {
                true => g.func("CURRENT_TIME", &[precision]),
                false => Ok("CURRENT_TIME".to_owned()),
            }
        },
        Kind::CurrentTimestamp => currenttimestamp,
        Kind::DataType => datatype,
        Kind::Encode => encode,
        Kind::Extract => extract,
        Kind::Hex => hex,
        Kind::HexString => hexstring,
        Kind::IgnoreNulls => |g, id| ignored_nulls(g, id, "IGNORE"),
        Kind::Interval => interval,
        Kind::IsAscii => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("({this} ~ '^[[:ascii:]]*$')"))
        },
        Kind::JSONObjectAgg => jsonobjectagg,
        Kind::Lateral => lateral,
        Kind::LowerHex => |g, id| match hex_md5(g, id)? {
            Some(md5) => Ok(md5),
            None => g.lowerhex_sql(id),
        },
        Kind::MatchAgainst => matchagainst,
        Kind::Placeholder => placeholder,
        Kind::Pos => |g, id| {
            let operand = g.sql_key(id, "this")?;
            let space = if operand.starts_with('~') { " " } else { "" };
            Ok(format!("+{space}{operand}"))
        },
        Kind::RegexpFullMatch => regexpfullmatch,
        Kind::RegexpLike => regexplike,
        Kind::RespectNulls => |g, id| ignored_nulls(g, id, "RESPECT"),
        Kind::SchemaCommentProperty => |g, _| {
            unsupported(g, "Table comments are not supported in the CREATE statement")
        },
        Kind::Star => star,
        Kind::Struct => struct_literal,
        Kind::Timestamp => timestamp,
        Kind::Unnest => unnest,
        _ => return None,
    };
    Some(method)
}

// py: generators/postgres.py::PostgresGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    let entry: SqlFn = match kind {
        Kind::AnyValue => versioned_anyvalue,
        Kind::ArrayConcat => |g, id| helpers::array_concat_sql(g, id, "ARRAY_CAT"),
        Kind::ArrayFilter => helpers::filter_array_using_unnest,
        Kind::ArrayAppend => |g, id| helpers::array_append_sql(g, id, "ARRAY_APPEND", false),
        Kind::ArrayPrepend => |g, id| helpers::array_append_sql(g, id, "ARRAY_PREPEND", true),
        Kind::BitwiseXor => |g, id| g.binary(id, "#"),
        Kind::ColumnDef => |g, id| {
            let chain = [auto_increment_to_serial, serial_to_generated];
            preprocess(g, id, &chain, None)
        },
        Kind::ConvertToCharset => |g, id| {
            let [this, source, dest] = args(g, id, ["this", "source", "dest"]);
            g.func("CONVERT", &[this, source, dest])
        },
        Kind::CurrentDate => helpers::no_paren_current_date_sql,
        Kind::CurrentUser => |_, _| Ok("CURRENT_USER".to_owned()),
        Kind::DateAdd | Kind::DatetimeAdd | Kind::TimestampAdd | Kind::TsOrDsAdd => {
            |g, id| date_add(g, id, Kind::Add)
        }
        Kind::DateSub | Kind::DatetimeSub | Kind::TimestampSub => {
            |g, id| date_add(g, id, Kind::Sub)
        }
        Kind::DateDiff | Kind::TsOrDsDiff => date_diff,
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::Day | Kind::Month | Kind::Year => day_month_year,
        Kind::DayOfWeekIso => |g, id| extract_of(g, id, "ISODOW"),
        Kind::GenerateSeries => {
            |g, id| helpers::generate_series_sql(g, id, "GENERATE_SERIES", None)
        }
        Kind::Getbit => helpers::getbit_sql,
        Kind::GroupConcat => |g, id| {
            let options = GroupConcat {
                func_name: "STRING_AGG",
                within_group: false,
                ..GroupConcat::default()
            };
            helpers::groupconcat_sql(g, id, options)
        },
        Kind::JSONArrayAgg => |g, id| {
            let this = g.sql_key(id, "this")?;
            let order = g.sql_key(id, "order")?;
            let name = g.normalize_func("JSON_AGG");
            Ok(format!("{name}({this}{order})"))
        },
        Kind::JSONExtract => |g, id| json_extract(g, id, "JSON_EXTRACT_PATH", "->"),
        Kind::JSONExtractScalar => |g, id| json_extract(g, id, "JSON_EXTRACT_PATH_TEXT", "->>"),
        Kind::JSONBExtract => |g, id| helpers::arrow_json_extract_sql(g, id, Some("#>")),
        Kind::JSONBExtractScalar => |g, id| helpers::arrow_json_extract_sql(g, id, Some("#>>")),
        Kind::ParseJSON => |g, id| cast_of(g, id, DType::JSON),
        Kind::JSONPathKey => helpers::json_path_key_only_name,
        Kind::JSONPathRoot => |_, _| Ok(String::new()),
        Kind::JSONPathSubscript => |g, id| {
            let part = g.ast.this(id).clone();
            g.json_path_value(&part)
        },
        Kind::LastDay => helpers::no_last_day_sql,
        Kind::Left | Kind::Right => left_right,
        Kind::Max => helpers::max_or_greatest,
        Kind::MapFromEntries => helpers::no_map_from_entries_sql,
        Kind::Min => helpers::min_or_least,
        Kind::Merge => merge_without_target,
        Kind::PartitionedByProperty => {
            |g, id| Ok(format!("PARTITION BY {}", g.sql_key(id, "this")?))
        }
        Kind::PercentileCont | Kind::PercentileDisc => |g, id| {
            preprocess(g, id, &[transforms::add_within_group_for_percentiles], None)
        },
        Kind::Pivot => helpers::no_pivot_sql,
        Kind::RegexpILike => |g, id| g.binary(id, "~*"),
        Kind::RegexpReplace => regexp_replace,
        Kind::Round => round,
        Kind::SHA2 => |g, id| {
            let digest = helpers::sha256_sql(g, id)?;
            g.func("ENCODE", &[digest.into(), "'hex'".into()])
        },
        Kind::SHA2Digest => helpers::sha2_digest_sql,
        Kind::StrPosition => |g, id| {
            let options = StrPosition {
                func_name: "POSITION",
                ..StrPosition::default()
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::StrToDate => |g, id| with_format(g, id, "TO_DATE"),
        Kind::StrToTime => |g, id| with_format(g, id, "TO_TIMESTAMP"),
        Kind::StructExtract => helpers::struct_extract_sql,
        Kind::Substring => substring,
        Kind::TimestampTrunc => |g, id| helpers::timestamptrunc_sql(g, id, "DATE_TRUNC", true),
        Kind::TimeStrToTime => |g, id| helpers::timestrtotime_sql(g, id, false),
        Kind::TimeToStr => |g, id| with_format(g, id, "TO_CHAR"),
        Kind::ToChar => |g, id| match g.flag(id, "format") {
            true => g.function_fallback_sql(id),
            false => cast_of(g, id, DType::TEXT),
        },
        Kind::Trim => |g, id| helpers::trim_sql(g, id, ""),
        Kind::TryCast => helpers::no_trycast_sql,
        Kind::Uuid => |_, _| Ok("GEN_RANDOM_UUID()".to_owned()),
        Kind::TimeToUnix => |g, id| {
            let this = g.ast.get(id, "this").clone();
            g.func("DATE_PART", &["'epoch'".into(), this])
        },
        Kind::Xor => helpers::bool_xor_sql,
        Kind::UnixToTime => unix_to_time,
        Kind::Levenshtein => |g, id| {
            let name = match g.flag(id, "max_dist") {
                true => "LEVENSHTEIN_LESS_EQUAL",
                false => "LEVENSHTEIN",
            };
            g.rename_func_sql(name, id)
        },
        Kind::CountIf => helpers::count_if_to_sum,
        Kind::FileFormatProperty => |g, id| Ok(format!("USING {}", g.sql_key(id, "this")?)),
        Kind::TableSpaceProperty => {
            |g, id| Ok(format!("TABLESPACE {}", g.sql_key(id, "this")?))
        }
        _ => return None,
    };
    Some(entry)
}

// ---- small shared shapes ----

fn args<const N: usize>(g: &Generator, id: NodeId, keys: [&str; N]) -> [Value; N] {
    keys.map(|key| g.ast.get(id, key).clone())
}

fn unsupported(g: &mut Generator, message: &str) -> Sql {
    g.unsupported(message)?;
    Ok(String::new())
}

/// `self.func(name, e.this, self.format_time(e))`.
fn with_format(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = g.ast.get(id, "this").clone();
    let format = helpers::generator_format_time(g, id)?;
    g.func(name, &[this, format.map_or(Value::None, Value::Str)])
}

/// `self.sql(exp.cast(e.this, to))`.
fn cast_of(g: &mut Generator, id: NodeId, to: DType) -> Sql {
    let Some(this) = g.ast.child(id, "this") else {
        return Err(SqlglotError::Value("'this'".to_owned()));
    };
    let cast = g.ast.cast(this, &Value::DType(to), &[], true)?;
    g.sql(cast)
}

/// `self.sql(exp.Extract(this=exp.var(part), expression=e.this))`.
fn extract_of(g: &mut Generator, id: NodeId, part: &str) -> Sql {
    let value = g.ast.get(id, "this").clone();
    let part = g.ast.var(Name::Str(part))?;
    let pair = [("this", part.into()), ("expression", value)];
    let extract = g.ast.create(Kind::Extract, pair);
    g.sql(extract)
}

/// `exp.Interval(this=exp.Literal.string(text), unit=unit)`.
fn interval_of(ast: &mut Ast, text: &str, unit: Value) -> NodeId {
    let literal = ast.string(text);
    ast.create(Kind::Interval, [("this", literal.into()), ("unit", unit)])
}

// ---- TRANSFORMS functions ----

// py: generators/postgres.py::_date_add_sql
fn date_add(g: &mut Generator, id: NodeId, operator: Kind) -> Sql {
    let expression = match g.ast.is(id, Kind::TsOrDsAdd) {
        true => helpers::ts_or_ds_add_cast(&mut g.ast, id)?,
        false => id,
    };
    let (Some(this), Some(amount)) = (
        g.ast.child(expression, "this"),
        g.ast.child(expression, "expression"),
    ) else {
        return Err(SqlglotError::Value("'expression'".to_owned()));
    };
    let unit = g.ast.get(expression, "unit").clone();

    let e = g.simplify_unless_literal(amount)?;
    let interval = if g.ast.is(e, Kind::Interval) {
        e
    } else if g.ast.is_number(e) || g.ast.is_string(e) {
        let text = number_or_string(&g.ast, e)?;
        interval_of(&mut g.ast, &text, unit)
    } else {
        let one = g.ast.number("1");
        let one = g.ast.create(Kind::Interval, [("this", one.into()), ("unit", unit)]);
        g.ast.binop(one, Kind::Mul, &Convert::Node(e), false)
    };
    let binary = g
        .ast
        .binop(this, operator, &Convert::Node(interval), false);
    helpers::date_delta_to_binary_sql(g, expression, binary)
}

/// `str(e.to_py())` of a literal; only the spellings `str` keeps.
fn number_or_string(ast: &Ast, id: NodeId) -> Result<String, SqlglotError> {
    if ast.is_string(id) {
        return Ok(ast.name(id).to_owned());
    }
    let (sign, literal) = match ast.is(id, Kind::Neg) {
        true => ("-", ast.child(id, "this").unwrap_or(id)),
        false => ("", id),
    };
    let text = ast.name(literal);
    let plain = text.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        && !text.starts_with('.')
        && !text.ends_with('.')
        && (!text.starts_with('0') || text == "0" || text.starts_with("0."));
    match plain {
        true => Ok(format!("{sign}{text}")),
        false => Err(not_ported("generators/postgres.py::_date_add_sql (to_py)")),
    }
}

// py: generators/postgres.py::_day_month_year_sql
fn day_month_year(g: &mut Generator, id: NodeId) -> Sql {
    let Some(mut this) = g.ast.child(id, "this") else {
        return Err(SqlglotError::Value("'this'".to_owned()));
    };
    let value = match g.ast.is(this, Kind::TsOrDsToDate) {
        true => g.ast.child(this, "this").unwrap_or(this),
        false => this,
    };
    if g.ast.is_type(value, &crate::generator::INTEGER_TYPES)
        && let Some(default_date) = g.ast.child(this, "default_date")
    {
        let date = g
            .ast
            .cast(default_date, &Value::DType(DType::DATE), &[], true)?;
        this = g.ast.binop(date, Kind::Add, &Convert::Node(value), false);
    }
    let name = g.ast[id].kind.info().sql_names.first().copied().unwrap_or("");
    let part = g.ast.var(Name::Str(name))?;
    let pair = [("this", part.into()), ("expression", this.into())];
    let extract = g.ast.create(Kind::Extract, pair);
    g.sql(extract)
}

/// `DATE_DIFF_FACTOR`.
const DATE_DIFF_FACTOR: [(&str, &str); 6] = [
    ("MICROSECOND", " * 1000000"),
    ("MILLISECOND", " * 1000"),
    ("SECOND", ""),
    ("MINUTE", " / 60"),
    ("HOUR", " / 3600"),
    ("DAY", " / 86400"),
];

/// `DATE_DIFF_BOUNDARY_UNITS`.
const DATE_DIFF_BOUNDARY_UNITS: [&str; 9] = [
    "MICROSECOND",
    "MILLISECOND",
    "SECOND",
    "MINUTE",
    "HOUR",
    "WEEK",
    "MONTH",
    "QUARTER",
    "YEAR",
];

// py: generators/postgres.py::_date_diff_sql
fn date_diff(g: &mut Generator, id: NodeId) -> Sql {
    let week_start = g
        .ast
        .child(id, "unit")
        .and_then(|unit| helpers::week_unit_to_dow(&g.ast, unit))
        .filter(|&day| day != 0);
    let unit = match week_start {
        Some(_) => "WEEK".to_owned(),
        None => match g.ast.text(id, "unit").to_uppercase() {
            unit if unit.is_empty() => "DAY".to_owned(),
            unit => unit,
        },
    };
    let boundary = g.flag(id, "date_part_boundary");
    let (Some(this), Some(other)) = (g.ast.child(id, "this"), g.ast.child(id, "expression"))
    else {
        return Err(SqlglotError::Value("'expression'".to_owned()));
    };

    // Dialects like MySQL count crossed day boundaries, which maps to DATE subtraction
    if unit == "DAY" && boundary {
        let date = Value::DType(DType::DATE);
        let left = g.ast.cast(this, &date, &[], true)?;
        let right = g.ast.cast(other, &date, &[], true)?;
        let difference = g.ast.binop(left, Kind::Sub, &Convert::Node(right), false);
        let paren = g.ast.paren(difference, true);
        return g.sql(paren);
    }

    let timestamp_sql = |g: &mut Generator, operand: NodeId| -> Sql {
        let mut value = g
            .ast
            .cast(operand, &Value::DType(DType::TIMESTAMP), &[], true)?;
        if boundary && DATE_DIFF_BOUNDARY_UNITS.contains(&unit.as_str()) {
            if let Some(start) = week_start.filter(|&start| start != 1) {
                // Shift the requested week start onto Monday before truncating both operands
                let shift = (1 - start).rem_euclid(7).to_string();
                let day = g.ast.var(Name::Str("DAY"))?;
                let interval = interval_of(&mut g.ast, &shift, day.into());
                value = g
                    .ast
                    .binop(value, Kind::Add, &Convert::Node(interval), false);
            }
            let literal = g.ast.string(&unit);
            let pair = [("this", value.into()), ("unit", literal.into())];
            value = g.ast.create(Kind::DateTrunc, pair);
        }
        g.sql(value)
    };
    let end = timestamp_sql(g, this)?;
    let start = timestamp_sql(g, other)?;

    if let Some((_, factor)) = DATE_DIFF_FACTOR.iter().find(|(name, _)| *name == unit) {
        return Ok(format!(
            "CAST(EXTRACT(epoch FROM {end} - {start}){factor} AS BIGINT)"
        ));
    }
    let age = format!("AGE({end}, {start})");
    let result = match unit.as_str() {
        "WEEK" => format!("EXTRACT(days FROM ({end} - {start})) / 7"),
        "MONTH" => format!("EXTRACT(year FROM {age}) * 12 + EXTRACT(month FROM {age})"),
        "QUARTER" => format!("EXTRACT(year FROM {age}) * 4 + EXTRACT(month FROM {age}) / 3"),
        "YEAR" => format!("EXTRACT(year FROM {age})"),
        _ => age,
    };
    Ok(format!("CAST({result} AS BIGINT)"))
}

// py: generators/postgres.py::_substring_sql
fn substring(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let start = g.sql_key(id, "start")?;
    let length = g.sql_key(id, "length")?;
    let from = match start.is_empty() {
        true => start,
        false => format!(" FROM {start}"),
    };
    let count = match length.is_empty() {
        true => length,
        false => format!(" FOR {length}"),
    };
    Ok(format!("SUBSTRING({this}{from}{count})"))
}

// py: generators/postgres.py::_auto_increment_to_serial
fn auto_increment_to_serial(ast: &mut Ast, expression: NodeId) -> Result<NodeId, SqlglotError> {
    let auto = ast.find(expression, &[Kind::AutoIncrementColumnConstraint], true);
    let Some(constraint) = auto.and_then(|auto| ast[auto].parent) else {
        return Ok(expression);
    };
    ast.pop(constraint);
    let Some(kind) = ast.child(expression, "kind") else {
        return Err(SqlglotError::Value("'kind'".to_owned()));
    };
    let serial = match ast.this(kind).as_dtype() {
        Some(DType::INT) => DType::SERIAL,
        Some(DType::SMALLINT) => DType::SMALLSERIAL,
        Some(DType::BIGINT) => DType::BIGSERIAL,
        _ => return Ok(expression),
    };
    let serial = ast.data_type(serial);
    ast.replace(kind, serial);
    Ok(expression)
}

// py: generators/postgres.py::_serial_to_generated
fn serial_to_generated(ast: &mut Ast, expression: NodeId) -> Result<NodeId, SqlglotError> {
    if !ast.is(expression, Kind::ColumnDef) {
        return Ok(expression);
    }
    let Some(kind) = ast.child(expression, "kind") else {
        return Ok(expression);
    };
    let data_type = match ast.this(kind).as_dtype() {
        Some(DType::SERIAL) => DType::INT,
        Some(DType::SMALLSERIAL) => DType::SMALLINT,
        Some(DType::BIGSERIAL) => DType::BIGINT,
        _ => return Ok(expression),
    };
    let data_type = ast.data_type(data_type);
    ast.replace(kind, data_type);

    let pair = [("this", false.into())];
    let identity = ast.create(Kind::GeneratedAsIdentityColumnConstraint, pair);
    let generated = ast.create(Kind::ColumnConstraint, [("kind", identity.into())]);
    let not_null = ast.create(Kind::NotNullColumnConstraint, []);
    let not_null = ast.create(Kind::ColumnConstraint, [("kind", not_null.into())]);

    let mut constraints = helpers::nodes(ast, expression, "constraints");
    for wanted in [not_null, generated] {
        if !constraints.iter().any(|&found| ast.eq(found, wanted)) {
            constraints.insert(0, wanted);
        }
    }
    ast.set(expression, "constraints", constraints);
    Ok(expression)
}

// py: generators/postgres.py::_json_extract_sql
fn json_extract(g: &mut Generator, id: NodeId, name: &str, op: &str) -> Sql {
    let path = g.ast.child(id, "expression");
    // A single non literal segment is rendered infix, JSON_EXTRACT_PATH[_TEXT] is jsonb unsafe
    let is_path = path.is_some_and(|p| g.ast.is_any(p, &[Kind::JSONPath, Kind::Variadic]));
    if !is_path && !g.flag(id, "expressions") {
        return helpers::arrow_json_extract_sql(g, id, Some(op));
    }

    // JSON_EXTRACT_PATH requires a key, so the root path is an empty variadic array
    if let Some(path) = path
        && let [Value::Node(only)] = g.ast.expressions(path)
        && g.ast.is(*only, Kind::JSONPathRoot)
    {
        let empty = g.ast.string("{}");
        let variadic = g.ast.create(Kind::Variadic, [("this", empty.into())]);
        g.ast.set(id, "expression", variadic);
    }

    match g.flag(id, "only_json_types") {
        true => helpers::json_extract_segments(g, id, name, false, Some(op)),
        false => helpers::json_extract_segments(g, id, name, true, None),
    }
}

// py: generators/postgres.py::_unix_to_time_sql
fn unix_to_time(g: &mut Generator, id: NodeId) -> Sql {
    let scale = g.ast.child(id, "scale");
    let Some(timestamp) = g.ast.child(id, "this") else {
        return Err(SqlglotError::Value("'this'".to_owned()));
    };
    let format = helpers::generator_format_time(g, id)?.map_or(Value::None, Value::Str);
    let seconds = |g: &Generator, scale: NodeId| {
        g.ast.is(scale, Kind::Literal) && !g.ast.is_string(scale) && g.ast.name(scale) == "0"
    };
    let timestamp = match scale.filter(|&scale| !seconds(g, scale)) {
        None => timestamp,
        Some(scale) => {
            let ten = g.ast.number("10");
            let pair = [("this", ten.into()), ("expression", scale.into())];
            let power = g.ast.create(Kind::Pow, pair);
            let pair = [("this", timestamp.into()), ("expression", power.into())];
            g.ast.create(Kind::Div, pair)
        }
    };
    g.func("TO_TIMESTAMP", &[timestamp.into(), format])
}

// py: generators/postgres.py::_versioned_anyvalue_sql
fn versioned_anyvalue(g: &mut Generator, id: NodeId) -> Sql {
    // https://www.postgresql.org/about/featurematrix/
    match g.dialect.version < (16, 0, 0) {
        true => helpers::any_value_to_max_sql(g, id),
        false => g.rename_func_sql("ANY_VALUE", id),
    }
}

// py: generators/postgres.py::_round_sql
fn round(g: &mut Generator, id: NodeId) -> Sql {
    let Some(mut this) = g.ast.child(id, "this") else {
        return Err(SqlglotError::Value("'this'".to_owned()));
    };
    if g.sql_key(id, "decimals")?.is_empty() {
        return g.func("ROUND", &[this.into()]);
    }
    // ROUND(double precision, integer) is not permitted, so it is cast to decimal first
    if inferred_type(&mut g.ast, this, &g.dialect)? == DType::DOUBLE {
        let decimal = g.ast.data_type(DType::DECIMAL);
        let params = g.ast.get(id, "expressions").clone();
        g.ast.set(decimal, "expressions", params);
        this = g.ast.cast(this, &decimal.into(), &[], true)?;
    }
    let decimals = g.ast.get(id, "decimals").clone();
    g.func("ROUND", &[this.into(), decimals])
}

// py: generators/postgres.py::_left_right_sql
fn left_right(g: &mut Generator, id: NodeId) -> Sql {
    let Some(mut length) = g.ast.child(id, "expression") else {
        return Err(SqlglotError::Value("'expression'".to_owned()));
    };
    // A negative length drops characters from the other end, so it is clamped to 0
    if g.flag(id, "negative_length_returns_empty") {
        let zero = g.ast.number("0");
        let negative = g
            .ast
            .binop(length, Kind::LT, &Convert::Number("0"), false);
        let pairs = [
            ("this", negative.into()),
            ("true", zero.into()),
            ("false", length.into()),
        ];
        length = g.ast.create(Kind::If, pairs);
    }
    let name = g.ast[id].kind.info().sql_names.first().copied().unwrap_or("");
    let this = g.ast.get(id, "this").clone();
    g.func(name, &[this, length.into()])
}

// py: generators/postgres.py::PostgresGenerator.TRANSFORMS
fn regexp_replace(g: &mut Generator, id: NodeId) -> Sql {
    let [this, expression, mut replacement, position, occurrence] = args(
        g,
        id,
        [
            "this",
            "expression",
            "replacement",
            "position",
            "occurrence",
        ],
    );
    if !replacement.truthy() {
        replacement = g.ast.string("").into();
    }
    let modifiers = helpers::regexp_replace_global_modifier(&mut g.ast, id);
    let args = [
        this,
        expression,
        replacement,
        position,
        occurrence,
        modifiers.into(),
    ];
    g.func("REGEXP_REPLACE", &args)
}

/// `self.dialect.normalize_identifier(identifier).name`, for the strategies these dialects and
/// their `normalization_strategy` setting can have.
// py: dialects/dialect.py::Dialect.normalize_identifier
fn normalized(g: &mut Generator, identifier: Option<NodeId>) -> Result<Option<String>, SqlglotError> {
    let Some(identifier) = identifier else {
        return Ok(None);
    };
    let name = g.ast.name(identifier);
    let quoted = g.flag(identifier, "quoted");
    let normalized = match g.dialect.normalization_strategy {
        NormalizationStrategy::CaseSensitive => name.to_owned(),
        NormalizationStrategy::Lowercase if quoted => name.to_owned(),
        NormalizationStrategy::Uppercase if quoted => name.to_owned(),
        NormalizationStrategy::Lowercase | NormalizationStrategy::CaseInsensitive => {
            name.to_lowercase()
        }
        NormalizationStrategy::Uppercase | NormalizationStrategy::CaseInsensitiveUppercase => {
            name.to_uppercase()
        }
        NormalizationStrategy::CaseInsensitiveExceptTables => {
            return Err(not_ported("dialects/dialect.py::Dialect.normalize_identifier"));
        }
    };
    // It rewrites the identifier in place
    g.ast.set(identifier, "this", normalized.clone());
    Ok(Some(normalized))
}

/// Removes references to the target table from the columns written in `WHEN` clauses.
// py: dialects/dialect.py::merge_without_target_sql
pub(super) fn merge_without_target(g: &mut Generator, id: NodeId) -> Sql {
    let (Some(table), Some(whens)) = (g.ast.child(id, "this"), g.ast.child(id, "whens")) else {
        return Err(SqlglotError::Value("'whens'".to_owned()));
    };
    let name = g.ast.child(table, "this");
    let mut targets = vec![normalized(g, name)?];
    if let Some(alias) = g.ast.child(table, "alias") {
        let name = g.ast.child(alias, "this");
        targets.push(normalized(g, name)?);
    }
    for when in helpers::nodes(&g.ast, whens, "expressions") {
        let Some(then) = g.ast.child(when, "then") else {
            continue;
        };
        let columns = if g.ast.is(then, Kind::Update) {
            let equals = transforms::find_all_in_scope(&g.ast, then, Kind::EQ);
            let left = equals.into_iter().filter_map(|eq| g.ast.child(eq, "this"));
            left.filter(|&node| g.ast.is(node, Kind::Column)).collect()
        } else if g.ast.is(then, Kind::Insert)
            && let Some(list) = g.ast.child(then, "this")
            && g.ast.is(list, Kind::Tuple)
        {
            helpers::nodes(&g.ast, list, "expressions")
        } else {
            Vec::new()
        };
        for column in columns {
            let table = g.ast.child(column, "table");
            if targets.contains(&normalized(g, table)?) {
                let this = g.ast.get(column, "this").clone();
                let bare = g.ast.create(Kind::Column, [("this", this)]);
                g.ast.replace(column, bare);
            }
        }
    }
    g.merge_sql(id)
}

// ---- methods ----

// py: generators/postgres.py::PostgresGenerator.attimezone_sql
fn attimezone(g: &mut Generator, id: NodeId) -> Sql {
    match helpers::session_at_time_zone_sql(g, id)? {
        Some(sql) if !sql.is_empty() => Ok(sql),
        _ => g.attimezone_sql(id),
    }
}

// py: generators/postgres.py::PostgresGenerator.timestamp_sql
fn timestamp(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(zone) = g.ast.child(id, "zone") {
        let name = g.ast.name(zone).to_lowercase();
        if !crate::time::TIMEZONES.contains(&name.as_str()) {
            // AT TIME ZONE reads an offset like '+05:30' with the POSIX sign, the reverse of ISO
            g.unsupported("TIMESTAMP is only supported with a literal named time zone")?;
        }
    }
    helpers::no_timestamp_sql(g, id)
}

// py: generators/postgres.py::PostgresGenerator.lateral_sql
fn lateral(g: &mut Generator, id: NodeId) -> Sql {
    let sql = g.lateral_sql(id)?;
    Ok(match g.ast.get(id, "cross_apply").is_none() {
        true => sql,
        false => format!("{sql} ON TRUE"),
    })
}

// py: generators/postgres.py::PostgresGenerator.arraysize_sql
fn arraysize(g: &mut Generator, id: NodeId) -> Sql {
    // ARRAY_LENGTH(arr, 1) returns NULL for an empty array, CARDINALITY returns 0
    if g.flag(id, "expression") {
        return g.arraysize_sql(id);
    }
    let this = g.ast.get(id, "this").clone();
    g.func("CARDINALITY", &[this])
}

// py: generators/postgres.py::PostgresGenerator.star_sql
fn star(g: &mut Generator, id: NodeId) -> Sql {
    if g.flags.star_except == "EXCEPT" && g.flag(id, "except_") {
        g.unsupported("PostgreSQL does not support EXCEPT in the SELECT projection")?;
    }
    g.star_sql(id)
}

// py: generators/postgres.py::PostgresGenerator.with_properties
fn with_properties(g: &mut Generator, id: NodeId) -> Sql {
    let mut with = Vec::new();
    let mut post = Vec::new();
    for property in g.nodes(id, "expressions") {
        let kinds = [Kind::OnCommitProperty, Kind::TableSpaceProperty];
        match g.ast.is_any(property, &kinds) {
            true => post.push(property),
            false => with.push(property),
        }
    }
    post.sort_by_key(|&property| g.ast.is(property, Kind::TableSpaceProperty));
    let with = g.ast.create(Kind::Properties, [("expressions", with.into())]);
    let sql = g.with_properties_base(with)?;
    let post = g.ast.create(Kind::Properties, [("expressions", post.into())]);
    let options = Expressions {
        sep: " ",
        indent: false,
        ..Expressions::default()
    };
    let post_sql = g.expressions(post, options)?;
    if post_sql.is_empty() {
        return Ok(sql);
    }
    let sep = if sql.is_empty() { "" } else { " " };
    Ok(format!("{sql}{}", g.seg(&post_sql, sep)))
}

// py: generators/postgres.py::PostgresGenerator.extract_sql
fn extract(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "date_part") {
        return g.extract_sql(id);
    }
    let Some(mut part) = g.ast.child(id, "this") else {
        return Err(SqlglotError::Value("'this'".to_owned()));
    };
    let mut name = g.flags.date_part_with_expression.unwrap_or("DATE_PART");
    if g.ast.is(part, Kind::Var) {
        name = "DATE_PART";
        let text = g.ast.name(part).to_lowercase();
        part = g.ast.string(&text);
    }
    let expression = g.ast.get(id, "expression").clone();
    g.func(name, &[part.into(), expression])
}

// py: generators/postgres.py::PostgresGenerator._native_dayofweek_sql
fn native_dayofweek(g: &mut Generator, id: NodeId) -> Sql {
    let part = g.ast.var(Name::Str("DOW"))?;
    let expression = g.ast.get(id, "this").clone();
    let extract = g.ast.create(
        Kind::Extract,
        [("this", part.into()), ("expression", expression)],
    );
    g.sql(extract)
}

// py: generators/postgres.py::PostgresGenerator.bytestring_sql
pub(super) fn bytestring(g: &mut Generator, id: NodeId) -> Sql {
    if !g.flag(id, "is_bytes") {
        return g.bytestring_sql(id);
    }
    let hex = latin1_hex(g.ast.this(id).as_str().unwrap_or(""))?;
    let value = g.ast.string(&hex);
    g.func("DECODE", &[value.into(), "'hex'".into()])
}

/// `text.encode("latin-1").hex()`.
pub(crate) fn latin1_hex(text: &str) -> Sql {
    text.chars()
        .map(|c| match u8::try_from(c) {
            Ok(byte) => Ok(format!("{byte:02x}")),
            Err(_) => Err(SqlglotError::Value(
                "'latin-1' codec can't encode character".to_owned(),
            )),
        })
        .collect()
}

// py: generators/postgres.py::PostgresGenerator.hexstring_sql
fn hexstring(g: &mut Generator, id: NodeId) -> Sql {
    // PostgreSQL's X'...' syntax denotes bits, even when the digits form whole bytes
    let binary = !(g.flag(id, "is_character") || g.flag(id, "is_integer") || g.flag(id, "is_bit"));
    if g.dialect.hex_start.is_some_and(|start| !start.is_empty()) && binary {
        let mut digits = g.ast.this(id).as_str().unwrap_or("").to_owned();
        if digits.chars().count() % 2 == 1 {
            digits.insert(0, '0');
        }
        let value = g.ast.string(&digits);
        return g.func("DECODE", &[value.into(), "'hex'".into()]);
    }
    g.hexstring_sql(id)
}

// py: generators/postgres.py::PostgresGenerator.encode_sql
fn encode(g: &mut Generator, id: NodeId) -> Sql {
    // PostgreSQL ENCODE takes a binary output format, CONVERT_TO encodes text as bytes
    if let Some(charset) = g.ast.child(id, "charset")
        && g.ast.is_string(charset)
        && ["utf-8", "utf8"].contains(&g.ast.name(charset).to_lowercase().as_str())
    {
        let this = g.ast.get(id, "this").clone();
        return g.func("CONVERT_TO", &[this, charset.into()]);
    }
    g.function_fallback_sql(id)
}

// py: generators/postgres.py::PostgresGenerator._hex_md5_sql
fn hex_md5(g: &mut Generator, id: NodeId) -> Result<Option<String>, SqlglotError> {
    let Some(this) = g.ast.child(id, "this") else {
        return Ok(None);
    };
    let digest = g.ast.unnest(this);
    if !g.ast.is(digest, Kind::MD5Digest) || g.flag(digest, "expressions") {
        return Ok(None);
    }
    let value = g.ast.get(digest, "this").clone();
    g.func("MD5", &[value]).map(Some)
}

// py: generators/postgres.py::PostgresGenerator.hex_sql
fn hex(g: &mut Generator, id: NodeId) -> Sql {
    g.warn_unsupported_arg(id, "case")?;
    match hex_md5(g, id)? {
        Some(md5) => g.func("UPPER", &[md5.into()]),
        None => g.hex_sql(id),
    }
}

// py: generators/postgres.py::PostgresGenerator.jsonobjectagg_sql
fn jsonobjectagg(g: &mut Generator, id: NodeId) -> Sql {
    let mut args = g.ast.get(id, "expressions").items().to_vec();
    let pair = match args.as_slice() {
        [Value::Node(pair)] => Some(*pair),
        _ => None,
    };
    // Only the SQL/JSON spelling, JSON_OBJECTAGG, accepts these clauses
    if pair.is_some_and(|pair| g.ast.is(pair, Kind::FormatJson))
        || g.flag(id, "null_handling")
        || !g.ast.get(id, "unique_keys").is_none()
        || g.flag(id, "return_type")
        || g.flag(id, "encoding")
    {
        return g.jsonobject_sql(id);
    }
    if let Some(pair) = pair.filter(|&pair| g.ast.is(pair, Kind::JSONKeyValue)) {
        args = vec![
            g.ast.get(pair, "this").clone(),
            g.ast.get(pair, "expression").clone(),
        ];
    }
    g.func("JSON_OBJECT_AGG", &args)
}

// py: generators/postgres.py::PostgresGenerator.columndef_sql
fn columndef(g: &mut Generator, id: NodeId) -> Sql {
    // PostgreSQL places parameter modes before the parameter name
    let Some(mode) = g.ast.find(id, &[Kind::InOutColumnConstraint], true) else {
        return g.columndef_sql(id);
    };
    let mode_sql = g.sql(mode)?;
    g.ast.pop(mode); // Remove to prevent double rendering
    Ok(format!("{mode_sql} {}", g.columndef_sql(id)?))
}

// py: generators/postgres.py::PostgresGenerator.unnest_sql
fn unnest(g: &mut Generator, id: NodeId) -> Sql {
    if let [Value::Node(mut arg)] = *g.ast.expressions(id) {
        if g.ast.is(arg, Kind::GenerateDateArray) {
            return unnest_date_array(g, id, arg);
        }

        // Repeated casts to the same type hide a JSON source behind an array typed cast
        let mut inner = arg;
        while g.ast.is(inner, Kind::Cast)
            && let Some(cast) = g.ast.child(inner, "this")
            && g.ast.is(cast, Kind::Cast)
            && let (Some(a), Some(b)) = (g.ast.child(cast, "to"), g.ast.child(inner, "to"))
            && g.ast.eq(a, b)
        {
            inner = cast;
        }
        if inner != arg
            && let Some(source) = g.ast.child(inner, "this")
            && g.ast.is_type(source, &[DType::JSON])
        {
            arg = inner;
        }

        if g.ast.is(arg, Kind::Cast)
            && let Some(to) = g.ast.child(arg, "to")
            && let Some(source) = g.ast.child(arg, "this")
            && is_json_array(&mut g.ast, to)?
            && !g.ast.is_type(source, &[DType::ARRAY])
        {
            let json = g
                .ast
                .cast(source, &Value::DType(DType::JSON), &[], true)?;
            let json = g.sql(json)?;
            let mut alias = g.sql_key(id, "alias")?;
            if !alias.is_empty() {
                alias = format!(" AS {alias}");
            }
            if g.flag(id, "offset") {
                g.unsupported("Unsupported JSON_ARRAY_ELEMENTS with offset")?;
            }
            return Ok(format!("JSON_ARRAY_ELEMENTS({json}){alias}"));
        }

        // PostgreSQL before 16 requires an alias for subqueries in FROM
        if let Some(query) = transforms::unnest_with_offset(&mut g.ast, id, true, None)? {
            let joined = g.ast[id]
                .parent
                .is_some_and(|parent| g.ast.is(parent, Kind::Join));
            if joined {
                let lateral = g.ast.create(Kind::Lateral, [("this", query.into())]);
                return g.sql(lateral);
            }
            return g.sql(query);
        }
    }
    g.unnest_sql(id)
}

fn unnest_date_array(g: &mut Generator, id: NodeId, array: NodeId) -> Sql {
    let pairs: Vec<(&'static str, Value)> = g
        .ast[array]
        .kind
        .info()
        .arg_types
        .iter()
        .map(|&(key, _)| (key, g.ast.get(array, key).clone()))
        .filter(|(_, value)| !value.is_none())
        .collect();
    let series = g.ast.create(Kind::GenerateSeries, []);
    for (key, value) in pairs {
        g.ast.set(series, key, value);
    }
    let in_source = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast.is_any(parent, &[Kind::From, Kind::Join]));
    if !in_source {
        return g.sql(series);
    }
    let table = g.ast.create(Kind::Table, [("this", series.into())]);
    let columns = [Name::Str("value")];
    let table = g
        .ast
        .alias_(table, Some(Name::Str("_t")), Some(&columns), None, false)?;
    let dialect = Dialect::get_or_raise("")?;
    let (parsed, root) = dialect.parse_one("SELECT value::date", ParserOptions::default())?;
    let query = g.ast.copy_from(&parsed, root);
    g.ast.from_(query, table, false);
    let alias = match g.ast.child(id, "alias") {
        Some(alias) => Name::Node(alias),
        None => Name::Str("_unnested_generate_series"),
    };
    let subquery = g.ast.subquery(query, Some(alias), false)?;
    g.sql(subquery)
}

/// `to.is_type("array<json>")`.
fn is_json_array(ast: &mut Ast, to: NodeId) -> Result<bool, SqlglotError> {
    let json = ast.data_type(DType::JSON);
    let array = ast.data_type(DType::ARRAY);
    ast.set(array, "expressions", vec![json]);
    ast.set(array, "nested", true);
    Ok(ast.data_type_is_type(to, &[array.into()], false)?)
}

// py: generators/postgres.py::PostgresGenerator.bracket_sql
fn bracket(g: &mut Generator, id: NodeId) -> Sql {
    // Forms like ARRAY[1, 2, 3][3] aren't allowed, the ARRAY has to be wrapped
    if let Some(this) = g.ast.child(id, "this")
        && g.ast.is(this, Kind::Array)
    {
        let paren = g.ast.paren(this, false);
        g.ast.set(id, "this", paren);
    }
    g.bracket_sql(id)
}

// py: generators/postgres.py::PostgresGenerator.matchagainst_sql
fn matchagainst(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let mut parts = Vec::new();
    for node in g.nodes(id, "expressions") {
        parts.push(format!("{} @@ {this}", g.sql(node)?));
    }
    let sql = parts.join(" OR ");
    Ok(match parts.len() > 1 {
        true => format!("({sql})"),
        false => sql,
    })
}

// py: generators/postgres.py::PostgresGenerator.alterset_sql
fn alterset(g: &mut Generator, id: NodeId) -> Sql {
    let mut exprs = g.expressions(id, Expressions::flat("expressions"))?;
    if !exprs.is_empty() {
        exprs = format!("({exprs})");
    }
    let mut access_method = g.sql_key(id, "access_method")?;
    if !access_method.is_empty() {
        access_method = format!("ACCESS METHOD {access_method}");
    }
    let mut tablespace = g.sql_key(id, "tablespace")?;
    if !tablespace.is_empty() {
        tablespace = format!("TABLESPACE {tablespace}");
    }
    let option = g.sql_key(id, "option")?;
    Ok(format!("SET {exprs}{access_method}{tablespace}{option}"))
}

// py: generators/postgres.py::PostgresGenerator.datatype_sql
pub(super) fn datatype(g: &mut Generator, id: NodeId) -> Sql {
    let dtype = g.ast.this(id).as_dtype();
    let parameters = g.flag(id, "expressions");
    match dtype {
        Some(DType::ARRAY) => {
            if !parameters {
                return Ok("ARRAY".to_owned());
            }
            let values = g.expressions(id, Expressions::flat("values"))?;
            let exprs = g.expressions(id, Expressions::flat("expressions"))?;
            Ok(format!("{exprs}[{values}]"))
        }
        Some(DType::ENUM) => {
            let exprs = g.expressions(id, Expressions::flat("expressions"))?;
            Ok(format!("ENUM ({exprs})"))
        }
        // Postgres doesn't support precision for REAL and DOUBLE PRECISION types
        Some(DType::DOUBLE | DType::FLOAT) if parameters => {
            let exprs = g.expressions(id, Expressions::flat("expressions"))?;
            Ok(format!("FLOAT({exprs})"))
        }
        _ => g.datatype_sql(id),
    }
}

// py: generators/postgres.py::PostgresGenerator.cast_sql
pub(super) fn cast(g: &mut Generator, id: NodeId, safe_prefix: Option<&str>) -> Sql {
    // Postgres casts DIV() to decimal for transpilation, superfluous when roundtripping
    if let Some(this) = g.ast.child(id, "this")
        && g.ast.is(this, Kind::IntDiv)
        && !matches!(
            g.class.entry(|flags| flags.transforms, &Kind::IntDiv),
            None | Some(Entry::Null)
        )
        && let Some(to) = g.ast.child(id, "to")
    {
        let decimal = g.ast.data_type(DType::DECIMAL);
        if g.ast.eq(to, decimal) {
            return g.sql(this);
        }
    }
    g.cast_sql_base(id, safe_prefix)
}

// py: generators/postgres.py::PostgresGenerator.array_sql
pub(super) fn array(g: &mut Generator, id: NodeId) -> Sql {
    let name = g.normalize_func("ARRAY");
    if let Some(&Value::Node(first)) = g.ast.expressions(id).first()
        && g.ast.is(first, Kind::Query)
    {
        return Ok(format!("{name}({})", g.sql(first)?));
    }
    Ok(format!("{name}{}", helpers::inline_array_sql(g, id)?))
}

// py: generators/postgres.py::PostgresGenerator.struct_sql
pub(super) fn struct_literal(g: &mut Generator, id: NodeId) -> Sql {
    let fields = g.nodes(id, "expressions");
    let kinds = [Kind::PropertyEQ, Kind::Alias];
    if fields.iter().any(|&field| g.ast.is_any(field, &kinds)) {
        g.unsupported("PostgreSQL does not support named structs")?;
    }
    let values: Vec<Value> = fields
        .into_iter()
        .map(|field| {
            if g.ast.is(field, Kind::PropertyEQ) {
                g.ast.get(field, "expression").clone()
            } else if g.ast.is(field, Kind::Alias) {
                g.ast.get(field, "this").clone()
            } else {
                field.into()
            }
        })
        .collect();
    g.func("ROW", &values)
}

// py: generators/postgres.py::PostgresGenerator.computedcolumnconstraint_sql
fn computedcolumnconstraint(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    Ok(format!("GENERATED ALWAYS AS ({this}) STORED"))
}

// py: generators/postgres.py::PostgresGenerator.ignorenulls_sql
// py: generators/postgres.py::PostgresGenerator.respectnulls_sql
fn ignored_nulls(g: &mut Generator, id: NodeId, which: &str) -> Sql {
    // https://www.postgresql.org/docs/current/functions-window.html
    g.unsupported(&format!("PostgreSQL does not support {which} NULLS."))?;
    g.sql_key(id, "this")
}

/// `_REGEXP_FULL_MATCH_METACHARS`.
const REGEXP_FULL_MATCH_METACHARS: &str = r"\|*+?{}()[].^$%_";

// py: generators/postgres.py::PostgresGenerator.regexpfullmatch_sql
fn regexpfullmatch(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["options"])?;
    let (Some(this), Some(expression)) =
        (g.ast.child(id, "this"), g.ast.child(id, "expression"))
    else {
        return Err(SqlglotError::Value("'expression'".to_owned()));
    };
    let pattern = g.ast.unnest(expression);
    if !g.ast.is_string(pattern)
        || g.ast
            .name(pattern)
            .chars()
            .any(|c| REGEXP_FULL_MATCH_METACHARS.contains(c))
    {
        g.unsupported("Only plain literal REGEXP_FULL_MATCH patterns translate to SIMILAR TO")?;
    }
    let pair = [("this", this.into()), ("expression", expression.into())];
    let predicate = g.ast.create(Kind::SimilarTo, pair);
    let paren = g.ast.paren(predicate, false);
    g.sql(paren)
}

// py: generators/postgres.py::PostgresGenerator.bitwisenot_sql
fn bitwisenot(g: &mut Generator, id: NodeId) -> Sql {
    let operand = g.sql_key(id, "this")?;
    let space = if operand.starts_with('+') { " " } else { "" };
    Ok(format!("~{space}{operand}"))
}

// py: generators/postgres.py::PostgresGenerator.regexplike_sql
fn regexplike(g: &mut Generator, id: NodeId) -> Sql {
    let Some(flag) = g.ast.child(id, "flag") else {
        return g.binary(id, "~");
    };
    // There is no flags argument for ~, only the ~* operator. The last case flag wins
    let is_string = g.ast.is_string(flag);
    let flags = match is_string {
        true => g.ast.name(flag).to_owned(),
        false => String::new(),
    };
    if !is_string || flags.chars().any(|c| !matches!(c, 'i' | 'c')) {
        g.unsupported("Only the case flags 'i' and 'c' are supported for ~ in Postgres")?;
    }
    let op = if flags.rfind('i') > flags.rfind('c') {
        "~*"
    } else {
        "~"
    };
    g.binary(id, op)
}

// py: generators/postgres.py::PostgresGenerator.currenttimestamp_sql
fn currenttimestamp(g: &mut Generator, id: NodeId) -> Sql {
    // Other dialects can use this argument for a time zone instead of a precision
    match g.ast.child(id, "this") {
        Some(precision) if g.ast.is_int(precision) => {
            g.func("CURRENT_TIMESTAMP", &[precision.into()])
        }
        _ => Ok("CURRENT_TIMESTAMP".to_owned()),
    }
}

// py: generators/postgres.py::PostgresGenerator.interval_sql
fn interval(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.text(id, "unit").to_lowercase();
    if unit.starts_with("quarter")
        && let Some(this) = g.ast.child(id, "this")
        && g.ast.is(this, Kind::Literal)
    {
        // Postgres has no QUARTER unit and no exponents in interval strings
        let text = g.ast.name(this);
        let quarters = crate::helper::to_int(text, 4300).ok().flatten();
        match quarters.and_then(|n| n.checked_mul(3)) {
            None => g.unsupported("Postgres intervals need a whole number of quarters")?,
            Some(months) => {
                let literal = g.ast.string(&months.to_string());
                g.ast.replace(this, literal);
                if let Some(unit) = g.ast.child(id, "unit") {
                    let month = g.ast.var(Name::Str("MONTH"))?;
                    g.ast.replace(unit, month);
                }
            }
        }
    }
    g.interval_sql(id)
}

// py: generators/postgres.py::PostgresGenerator.placeholder_sql
fn placeholder(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "jdbc") {
        return Ok("?".to_owned());
    }
    let this = match g.flag(id, "this") {
        true => format!("({})", g.ast.name(id)),
        false => String::new(),
    };
    Ok(format!("{}{this}s", g.flags.named_placeholder_token))
}

// py: generators/postgres.py::PostgresGenerator.arraycontains_sql
fn arraycontains(g: &mut Generator, id: NodeId) -> Sql {
    // LIST_CONTAINS(array, value): NULL for a NULL value, else COALESCE(value = ANY(array), FALSE)
    let (Some(array), Some(value)) = (g.ast.child(id, "this"), g.ast.child(id, "expression"))
    else {
        return Err(SqlglotError::Value("'expression'".to_owned()));
    };
    let paren = g.ast.paren(array, false);
    let any = g.ast.create(Kind::Any, [("this", paren.into())]);
    let equals = g.ast.binop(value, Kind::EQ, &Convert::Node(any), false);
    let no = g.ast.create(Kind::Boolean, [("this", false.into())]);
    let pair = [("this", equals.into()), ("expressions", vec![no].into())];
    let coalesce = g.ast.create(Kind::Coalesce, pair);

    let null = g.ast.create(Kind::Null, []);
    let pair = [("this", value.into()), ("expression", null.into())];
    let is_null = g.ast.create(Kind::Is, pair);
    let case = g.ast.create(Kind::Case, [("ifs", Vec::<NodeId>::new().into())]);
    let null = g.ast.create(Kind::Null, []);
    let case = g.ast.when(case, is_null, null, false);
    let case = g.ast.else_(case, coalesce, false);
    g.sql(case)
}
