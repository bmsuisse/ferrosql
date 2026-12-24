//! `ClickHouseGenerator.TRANSFORMS` and the module functions behind it.

use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, StrPosition};
use crate::errors::SqlglotError;
use crate::generator::{Expressions, Generator, Sql, SqlFn};
use crate::helper::is_iso_datetime;

// py: generators/clickhouse.py::ClickHouseGenerator.TRANSFORMS
pub(super) fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::ApproxQuantile => |g, id| {
            helpers::unsupported_args(g, id, &["accuracy", "weight", "error_tolerance"])?;
            quantile_sql(g, id)
        },
        Kind::ArgMax => |g, id| helpers::arg_max_or_min_no_count(g, id, "argMax"),
        Kind::ArgMin => |g, id| helpers::arg_max_or_min_no_count(g, id, "argMin"),
        Kind::Array => helpers::inline_array_sql,
        Kind::ArrayFilter => |g, id| swapped(g, id, "arrayFilter"),
        Kind::Transform => |g, id| swapped(g, id, "arrayMap"),
        Kind::ArraySort => array_sort_sql,
        Kind::CompressColumnConstraint => |g, id| {
            let codecs = g.expressions(id, Expressions::flat("this"))?;
            Ok(format!("CODEC({codecs})"))
        },
        Kind::ComputedColumnConstraint => |g, id| {
            let keyword = match g.flag(id, "persisted") {
                true => "MATERIALIZED",
                false => "ALIAS",
            };
            Ok(format!("{keyword} {}", g.sql_key(id, "this")?))
        },
        Kind::CurrentDate => |g, _| g.func("CURRENT_DATE", &[]),
        Kind::DateAdd => |g, id| datetime_delta_sql(g, id, "DATE_ADD"),
        Kind::DateDiff => |g, id| datetime_delta_sql(g, id, "DATE_DIFF"),
        Kind::DateSub => |g, id| datetime_delta_sql(g, id, "DATE_SUB"),
        Kind::TimestampAdd => |g, id| datetime_delta_sql(g, id, "TIMESTAMP_ADD"),
        Kind::TimestampSub => |g, id| datetime_delta_sql(g, id, "TIMESTAMP_SUB"),
        Kind::Final => |g, id| Ok(format!("{} FINAL", g.sql_key(id, "this")?)),
        Kind::JarowinklerSimilarity => {
            |g, id| helpers::jarowinkler_similarity(g, id, "jaroWinklerSimilarity")
        }
        Kind::JSONCast => json_cast_sql,
        Kind::JSONExtract => {
            |g, id| helpers::json_extract_segments(g, id, "JSONExtractRaw", false, None)
        }
        Kind::JSONExtractScalar => {
            |g, id| helpers::json_extract_segments(g, id, "JSONExtractString", false, None)
        }
        Kind::JSONPathKey => helpers::json_path_key_only_name,
        Kind::JSONPathRoot => |_, _| Ok(String::new()),
        Kind::Length => helpers::length_or_char_length_sql,
        Kind::Levenshtein => |g, id| {
            let unsupported = ["ins_cost", "del_cost", "sub_cost", "max_dist"];
            helpers::unsupported_args(g, id, &unsupported)?;
            g.rename_func_sql("editDistance", id)
        },
        Kind::LogicalAnd => |g, id| or_null(g, id, "minOrNull"),
        Kind::LogicalOr => |g, id| or_null(g, id, "maxOrNull"),
        Kind::Map | Kind::VarMap => map_sql,
        Kind::PartitionedByProperty => {
            |g, id| Ok(format!("PARTITION BY {}", g.sql_key(id, "this")?))
        }
        Kind::Pivot => helpers::no_pivot_sql,
        Kind::Quantile => quantile_sql,
        Kind::RegexpLike => |g, id| {
            let args = ["this", "expression"].map(|key| arg(g, id, key));
            g.func("match", &args)
        },
        Kind::Xor => |g, id| {
            let args = ["this", "expression"].map(|key| arg(g, id, key));
            g.func("xor", &args)
        },
        Kind::StrPosition => |g, id| {
            let options = StrPosition {
                func_name: "POSITION",
                supports_position: true,
                supports_occurrence: false,
                use_ansi_position: false,
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::TimeToStr => timetostr_sql,
        Kind::TimeStrToTime => timestrtotime_sql,
        Kind::MD5 => |g, id| hex_digest(g, id, "MD5"),
        Kind::SHA => |g, id| hex_digest(g, id, "SHA1"),
        Kind::SHA2 => |g, id| {
            let digest = helpers::sha256_sql(g, id)?;
            lower_hex(g, digest.into())
        },
        Kind::SHA2Digest => helpers::sha2_digest_sql,
        Kind::Split => |g, id| split_by(g, id, "splitByString"),
        Kind::RegexpSplit => |g, id| split_by(g, id, "splitByRegexp"),
        Kind::UnixToTime => unix_to_time_sql,
        Kind::Trim => |g, id| helpers::trim_sql(g, id, "BOTH"),
        Kind::SchemaCommentProperty => Generator::naked_property,
        Kind::ParseDatetime => |g, id| {
            let format = helpers::generator_format_time(g, id)?;
            let args = [arg(g, id, "this"), format.into(), arg(g, id, "zone")];
            g.func("parseDateTime", &args)
        },
        _ => return None,
    })
}

fn arg(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

fn swapped(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let args = ["expression", "this"].map(|key| arg(g, id, key));
    g.func(name, &args)
}

fn split_by(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let args = ["expression", "this", "limit"].map(|key| arg(g, id, key));
    g.func(name, &args)
}

fn or_null(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = helpers::required(&g.ast, id, "this")?;
    let zero = crate::expressions::Convert::Number("0".into());
    let condition = g.ast.binop(this, Kind::NEQ, &zero, false);
    g.func(name, &[condition.into()])
}

/// `LOWER(HEX(value))`.
fn lower_hex(g: &mut Generator, value: Value) -> Sql {
    let hex = g.func("HEX", &[value])?;
    g.func("LOWER", &[hex.into()])
}

fn hex_digest(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    let this = arg(g, id, "this");
    let digest = g.func(name, &[this])?;
    lower_hex(g, digest.into())
}

// py: generators/clickhouse.py::_array_sort_sql
fn array_sort_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "expression") {
        g.unsupported("ClickHouse's arraySort does not support a comparator.")?;
    }
    let this = arg(g, id, "this");
    let Some((asc, nulls_first)) = helpers::array_sort_order(&g.ast, id) else {
        g.unsupported("arraySort only takes literal orders")?;
        return g.func("arraySort", &[this]);
    };
    if nulls_first == Some(true) {
        g.unsupported("arraySort and arrayReverseSort put NULLs last")?;
    }
    let name = if asc { "arraySort" } else { "arrayReverseSort" };
    g.func(name, &[this])
}

fn bigint(g: &mut Generator, id: NodeId) -> Result<Value, SqlglotError> {
    Ok(helpers::cast(&mut g.ast, id, DType::BIGINT)?.into())
}

// py: generators/clickhouse.py::_unix_to_time_sql
fn unix_to_time_sql(g: &mut Generator, id: NodeId) -> Sql {
    let timestamp = helpers::required(&g.ast, id, "this")?;
    let Some(scale) = g.ast.child(id, "scale") else {
        let value = bigint(g, timestamp)?;
        return g.func("fromUnixTimestamp", &[value]);
    };
    let number = (g.ast.is(scale, Kind::Literal) && !g.ast.is_string(scale))
        .then(|| g.ast.name(scale));
    let name = match number {
        Some("0") => Some("fromUnixTimestamp"),
        Some("3") => Some("fromUnixTimestamp64Milli"),
        Some("6") => Some("fromUnixTimestamp64Micro"),
        Some("9") => Some("fromUnixTimestamp64Nano"),
        _ => None,
    };
    if let Some(name) = name {
        let value = bigint(g, timestamp)?;
        return g.func(name, &[value]);
    }
    let ten = g.ast.number("10");
    let scale = g.ast.copy(scale);
    let power = g
        .ast
        .create(Kind::Pow, [("this", ten.into()), ("expression", scale.into())]);
    let timestamp = g.ast.copy(timestamp);
    let args = [("this", timestamp.into()), ("expression", power.into())];
    let quotient = g.ast.create(Kind::Div, args);
    let value = bigint(g, quotient)?;
    g.func("fromUnixTimestamp", &[value])
}

// py: generators/clickhouse.py::_quantile_sql
fn quantile_sql(g: &mut Generator, id: NodeId) -> Sql {
    let quantile = helpers::required(&g.ast, id, "quantile")?;
    let approx = g.ast.is(id, Kind::ApproxQuantile);
    let args = format!("({})", g.sql_key(id, "this")?);
    let function = if g.ast.is(quantile, Kind::Array) {
        let name = if approx { "quantiles" } else { "quantilesExact" };
        let levels = g.ast.expressions(quantile).to_vec();
        g.func(name, &levels)?
    } else {
        let name = if approx { "quantile" } else { "quantileExact" };
        g.func(name, &[quantile.into()])?
    };
    Ok(function + &args)
}

// py: generators/clickhouse.py::_datetime_delta_sql
fn datetime_delta_sql(g: &mut Generator, id: NodeId, name: &str) -> Sql {
    if !g.flag(id, "unit") {
        return g.rename_func_sql(name, id);
    }
    let unit = helpers::unit_to_var(&mut g.ast, id, "DAY");
    let [expression, this, zone] = ["expression", "this", "zone"].map(|key| arg(g, id, key));
    g.func(name, &[unit.into(), expression, this, zone])
}

fn timetostr_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = arg(g, id, "this");
    if let Some(node) = this.as_node()
        && g.ast.is(node, Kind::TsOrDsToTimestamp)
    {
        this = arg(g, node, "this");
    }
    let format = helpers::generator_format_time(g, id)?;
    let zone = arg(g, id, "zone");
    g.func("formatDateTime", &[this, format.into(), zone])
}

// py: generators/clickhouse.py::_timestrtotime_sql
fn timestrtotime_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut ts = helpers::required(&g.ast, id, "this")?;
    let zone = g.ast.child(id, "zone");

    if zone.is_some() && g.ast.is(ts, Kind::Literal) {
        // Clickhouse will not accept timestamps that include a UTC offset
        let text = without_zone(g.ast.name(ts).trim())?;
        ts = g.ast.literal_string(&text);
    }

    // Non-nullable DateTime64 with microsecond precision
    let six = g.ast.number("6");
    let mut params = vec![g.ast.create(Kind::DataTypeParam, [("this", six.into())])];
    if let Some(zone) = zone {
        params.push(g.ast.create(Kind::DataTypeParam, [("this", zone.into())]));
    }
    let datatype = g.ast.data_type(DType::DATETIME64);
    g.ast.set(datatype, "expressions", params);
    g.ast.set(datatype, "nullable", false);

    let cast = g.ast.cast(ts, &datatype.into(), &[], true)?;
    g.sql(cast)
}

/// `datetime.fromisoformat(text).replace(tzinfo=None).isoformat(sep=" ")`, after padding the
/// fraction to six digits.
fn without_zone(text: &str) -> Result<String, SqlglotError> {
    let mut text = text.to_owned();
    if let [head, tail] = text.split('.').collect::<Vec<_>>()[..] {
        let separator = if tail.contains('+') { "+" } else { "-" };
        let mut parts: Vec<String> = tail.split(separator).map(str::to_owned).collect();
        if let Some(fraction) = parts.first_mut() {
            *fraction = format!("{fraction:0<6}");
        }
        let offset = match parts.get(1) {
            Some(offset) => format!("{separator}{offset}"),
            None => String::new(),
        };
        let fraction = parts.first().map_or("", String::as_str);
        text = format!("{head}.{fraction}{offset}");
    }
    if !is_iso_datetime(&text) {
        return Err(SqlglotError::Value(format!(
            "Invalid isoformat string: '{text}'"
        )));
    }
    reformat(&text)
        .ok_or_else(|| crate::not_ported("generators/clickhouse.py::_timestrtotime_sql ISO week"))
}

/// `YYYY-MM-DD HH:MM:SS[.ffffff]` of an accepted ISO datetime; `None` for week dates.
fn reformat(text: &str) -> Option<String> {
    let extended = text.get(4..5)? == "-";
    let date_length = if extended { 10 } else { 8 };
    let date = text.get(..date_length.min(text.len()))?;
    let digits: String = date.chars().filter(char::is_ascii_digit).collect();
    if digits.len() != 8 || date.contains('W') {
        return None;
    }
    let rest = text.get(date_length..).unwrap_or("");
    // any single character separates the date from the time
    let mut rest = rest.chars();
    rest.next();
    let time = rest.as_str();
    let time = time.split(['+', '-', 'Z']).next().unwrap_or("");
    let (clock, fraction) = match time.split_once(['.', ',']) {
        Some((clock, fraction)) => (clock, fraction),
        None => (time, ""),
    };
    let clock: String = clock.chars().filter(char::is_ascii_digit).collect();
    let clock = format!("{clock:0<6}");
    let microsecond: String = format!("{fraction:0<6}").chars().take(6).collect();
    let microsecond = match microsecond.as_str() {
        "000000" => String::new(),
        digits => format!(".{digits}"),
    };
    Some(format!(
        "{}-{}-{} {}:{}:{}{microsecond}",
        digits.get(..4)?,
        digits.get(4..6)?,
        digits.get(6..8)?,
        clock.get(..2)?,
        clock.get(2..4)?,
        clock.get(4..6)?,
    ))
}

// py: generators/clickhouse.py::_lower_func
fn lower_func(sql: &str) -> String {
    match sql.split_once('(') {
        Some((name, rest)) => format!("{}({rest}", name.to_lowercase()),
        None => sql.to_owned(),
    }
}

// py: generators/clickhouse.py::_map_sql
fn map_sql(g: &mut Generator, id: NodeId) -> Sql {
    let in_settings = g.ast[id]
        .parent
        .is_some_and(|parent| g.ast[parent].arg_key == Some("settings"));
    if !in_settings {
        return Ok(lower_func(&helpers::var_map_sql(g, id, "MAP")?));
    }

    let [keys, values] = ["keys", "values"].map(|key| {
        g.ast
            .child(id, key)
            .filter(|&node| g.ast.is(node, Kind::Array))
    });
    let (Some(keys), Some(values)) = (keys, values) else {
        g.unsupported("Cannot convert array columns into map.")?;
        return Ok(String::new());
    };

    let mut args = Vec::new();
    for (key, value) in g.nodes(keys, "expressions").into_iter().zip(g.nodes(values, "expressions")) {
        args.push(format!("{}: {}", g.sql(key)?, g.sql(value)?));
    }
    Ok(format!("{{{}}}", args.join(", ")))
}

// py: generators/clickhouse.py::_json_cast_sql
fn json_cast_sql(g: &mut Generator, id: NodeId) -> Sql {
    let this = g.sql_key(id, "this")?;
    let to = helpers::required(&g.ast, id, "to")?;
    let mut to_sql = g.sql(to)?;
    if !g.ast.expressions(to).is_empty() {
        let name = crate::expressions::Name::Str(&to_sql);
        let identifier = g.ast.to_identifier(name, None, true)?;
        to_sql = g.sql(identifier)?;
    }
    Ok(format!("{this}.:{to_sql}"))
}
