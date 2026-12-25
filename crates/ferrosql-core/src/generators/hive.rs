//! Port of `sqlglot/generators/hive.py`. The base generator lacks the hooks of
//! `_jsonpathkey_sql`, so that override is not here.

use super::GeneratorPort;
use crate::helper::is_int;
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, TEMPORAL_TYPES};
use crate::errors::SqlglotError;
use crate::expressions::{Convert, PyScalar};
use crate::generator::{Expressions, Generator, GeneratorHooks, Sql, SqlFn};
use crate::not_ported;
use crate::time::format_time;
use crate::transforms;

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &["format_time"],
    hooks: |_: &mut GeneratorHooks| {},
    method,
    transform,
};

const HIVE_TIME_FORMAT: &str = "'yyyy-MM-dd HH:mm:ss'";
const HIVE_DATE_FORMAT: &str = "'yyyy-MM-dd'";
const HIVE_DATEINT_FORMAT: &str = "'yyyyMMdd'";
/// The default formats as rendered by the lenient rewrite.
const HIVE_NON_PADDED_TIME_FORMATS: [&str; 2] = ["'yyyy-M-d H:m:s'", "'yyyy-M-d'"];

/// Expressions that parse a string with a format.
const PARSE_TIME_EXPRESSIONS: [Kind; 4] = [
    Kind::StrToTime,
    Kind::StrToDate,
    Kind::StrToUnix,
    Kind::TsOrDsToDate,
];

pub(crate) const LAX_TO_NON_PADDED_FORMATS: [(&str, &str); 6] = [
    ("%m", "%-m"),
    ("%d", "%-d"),
    ("%H", "%-H"),
    ("%I", "%-I"),
    ("%M", "%-M"),
    ("%S", "%-S"),
];

/// The pattern [`specifier`] matches, for callers that read it.
// py: generators/hive.py::CANONICAL_TIME_FORMAT
pub(crate) const CANONICAL_TIME_FORMAT: &str = r"%(?:[mdHIMS]strict|[-:].|.)";

/// The length of the specifier `CANONICAL_TIME_FORMAT` matches at the start of `text`.
// py: generators/hive.py::CANONICAL_TIME_FORMAT
fn specifier(text: &str) -> Option<usize> {
    let mut chars = text.strip_prefix('%')?.chars();
    let first = chars.next().filter(|&c| c != '\n')?;
    if "mdHIMS".contains(first) && chars.as_str().starts_with("strict") {
        return Some(8);
    }
    if matches!(first, '-' | ':')
        && let Some(second) = chars.next().filter(|&c| c != '\n')
    {
        return Some(2 + second.len_utf8());
    }
    Some(1 + first.len_utf8())
}

// py: generators/hive.py::_lenient_parse_format
fn lenient_parse_format(fmt: &str) -> String {
    let (mut parts, mut formats, mut part) = (Vec::new(), Vec::new(), String::new());
    let mut rest = fmt;
    while let Some(c) = rest.chars().next() {
        if let Some(length) = specifier(rest) {
            formats.push(rest[..length].to_owned());
            parts.push(std::mem::take(&mut part));
            rest = &rest[length..];
        } else {
            part.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    parts.push(part);
    let count = formats.len();
    for (i, format) in formats.iter_mut().enumerate() {
        let lax = LAX_TO_NON_PADDED_FORMATS
            .iter()
            .find(|(from, _)| from == format);
        let Some(&(_, non_padded)) = lax else {
            continue;
        };
        let (left, right) = (&parts[i], &parts[i + 1]);
        let left_adjacent =
            (left.is_empty() && i > 0) || left.ends_with(|c: char| c.is_numeric());
        let right_adjacent = (right.is_empty() && i + 1 < count)
            || right.starts_with(|c: char| c.is_numeric());
        if !left_adjacent && !right_adjacent {
            *format = non_padded.to_owned();
        }
    }
    formats.push(String::new());
    parts
        .into_iter()
        .zip(formats)
        .map(|(part, format)| part + &format)
        .collect()
}

// py: generators/hive.py::HiveGenerator.format_time
pub(super) fn hive_format_time(g: &mut Generator, id: NodeId) -> Result<Option<String>, SqlglotError> {
    // Inferred property because this method is reused by other dialects under Hive
    let is_dialect_strict = g
        .dialect
        .time_mapping
        .iter()
        .any(|&(from, to)| from == "MM" && to == "%mstrict");
    if is_dialect_strict && g.ast.is_any(id, &PARSE_TIME_EXPRESSIONS) {
        // Render a lenient %m/%d non-padded (M/d) so single-digit sources stay parseable
        let text = lenient_parse_format(&g.sql_key(id, "format")?);
        let mapping = g
            .dialect
            .inverse_time_mapping
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        return Ok(format_time(&text, &mapping, None));
    }
    helpers::generator_format_time(g, id)
}

/// `time_format("hive")`, which goes through the generator's own `format_time`.
fn time_format(g: &mut Generator, id: NodeId) -> Result<Option<String>, SqlglotError> {
    let format = hive_format_time(g, id)?;
    let default = crate::dialects::Dialect::get_or_raise("hive")?.time_format;
    Ok(format.filter(|format| format != default))
}

pub(super) fn value(g: &Generator, id: NodeId, key: &str) -> Value {
    g.ast.get(id, key).clone()
}

/// `self.func(name, expression.this)` and friends.
pub(super) fn func_of(g: &mut Generator, id: NodeId, name: &str, keys: &[&str]) -> Sql {
    let args: Vec<Value> = keys.iter().map(|key| value(g, id, key)).collect();
    g.func(name, &args)
}

/// The product of two unsigned integers, the first of any size.
fn times(digits: &str, factor: u64) -> String {
    let mut carry = 0;
    let mut product: Vec<u8> = digits
        .bytes()
        .rev()
        .map(|digit| {
            let value = u64::from(digit - b'0') * factor + carry;
            carry = value / 10;
            b'0' + (value % 10) as u8
        })
        .collect();
    while carry > 0 {
        product.push(b'0' + (carry % 10) as u8);
        carry /= 10;
    }
    while product.len() > 1 && product.last() == Some(&b'0') {
        product.pop();
    }
    product.into_iter().rev().map(char::from).collect()
}

/// `str(value * multiplier)` for an `int` or a `Decimal` written as `number`.
fn scaled(number: &str, multiplier: i64) -> Result<String, SqlglotError> {
    let error = || not_ported("generators/hive.py::_add_date_sql with such an exponent");
    let negative = number.starts_with('-') != (multiplier < 0);
    let unsigned = number.trim_start_matches('-');
    if unsigned == "Infinity" {
        let sign = if negative { "-" } else { "" };
        return Ok(format!("{sign}Infinity"));
    }
    // a NaN keeps its sign
    if unsigned.ends_with("NaN") {
        return Ok(number.to_owned());
    }
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (int, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits = times(&format!("{int}{fraction}"), multiplier.unsigned_abs());
    let places = i64::try_from(fraction.len()).map_err(|_| error())?;
    let exponent = exponent.parse::<i64>().ok();
    let mut exponent = exponent.and_then(|e| e.checked_sub(places)).ok_or_else(error)?;
    let is_int = !number.contains(['.', 'e', 'E']);
    // A zero Decimal keeps its sign, an int has no negative zero
    let sign = if negative && (!is_int || digits != "0") {
        "-"
    } else {
        ""
    };
    // A Decimal keeps the 28 digits of Python's default context, rounded half to even
    if !is_int && digits.len() > 28 {
        let dropped = digits.split_off(28);
        let half = format!("{:0<width$}", "5", width = dropped.len());
        let mut kept: u128 = digits.parse().map_err(|_| error())?;
        let up = dropped > half || (dropped == half && kept % 2 == 1);
        kept += u128::from(up);
        digits = kept.to_string();
        let carried = digits.len() > 28;
        digits.truncate(28);
        exponent += (dropped.len() + usize::from(carried)) as i64;
    }
    if exponent == 0 {
        return Ok(format!("{sign}{digits}"));
    }
    let adjusted = exponent.saturating_add(digits.len() as i64 - 1);
    let places = usize::try_from(exponent.saturating_neg()).unwrap_or(0);
    if exponent < 0 && adjusted >= -6 {
        let digits = format!("{digits:0>width$}", width = places + 1);
        let (int, fraction) = digits.split_at(digits.len() - places);
        return Ok(format!("{sign}{int}.{fraction}"));
    }
    let (head, tail) = digits.split_at(1);
    let point = if tail.is_empty() { "" } else { "." };
    Ok(format!("{sign}{head}{point}{tail}E{adjusted:+}"))
}

pub(super) fn py_text(ast: &Ast, id: NodeId) -> Result<String, SqlglotError> {
    match ast.to_py(id)? {
        PyScalar::Int(text) | PyScalar::Decimal(text) | PyScalar::Str(text) => Ok(text),
        _ => Err(not_ported("expressions/core.py::Expression.to_py of this node")),
    }
}

fn delta(unit: &str) -> (&'static str, i64) {
    match unit {
        "YEAR" => ("ADD_MONTHS", 12),
        "MONTH" => ("ADD_MONTHS", 1),
        "QUARTER" => ("ADD_MONTHS", 3),
        "WEEK" => ("DATE_ADD", 7),
        _ => ("DATE_ADD", 1),
    }
}

// py: generators/hive.py::_add_date_sql
pub(super) fn add_date_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.ast.is(id, Kind::TsOrDsAdd) && !g.flag(id, "unit") {
        return func_of(g, id, "DATE_ADD", &["this", "expression"]);
    }
    let unit = g.ast.text(id, "unit").to_uppercase();
    let (func, mut multiplier) = delta(&unit);
    if g.ast.is(id, Kind::DateSub) {
        multiplier *= -1;
    }
    let mut increment = value(g, id, "expression");
    if let Some(node) = increment.as_node() {
        if g.ast.is(node, Kind::Literal) {
            let number = match g.ast.is_number(node) {
                true => py_text(&g.ast, node)?,
                false => {
                    let text = g.ast.name(node).trim().to_owned();
                    if !is_int(&text) {
                        return Err(SqlglotError::Value(format!(
                            "invalid literal for int() with base 10: '{text}'"
                        )));
                    }
                    let args = [("this", text.into()), ("is_string", false.into())];
                    let literal = g.ast.create(Kind::Literal, args);
                    py_text(&g.ast, literal)?
                }
            };
            increment = g.ast.number(&scaled(&number, multiplier)?).into();
        } else if multiplier != 1 {
            let factor = g.ast.number(&multiplier.to_string());
            let factor = Convert::Node(factor);
            increment = g.ast.binop(node, Kind::Mul, &factor, false).into();
        }
    }
    let this = value(g, id, "this");
    g.func(func, &[this, increment])
}

// py: generators/hive.py::_date_diff_sql
fn date_diff_sql(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.text(id, "unit").to_uppercase();
    let factor = match unit.as_str() {
        "MILLISECOND" => Some(" * 1000"),
        "SECOND" => Some(""),
        "MINUTE" => Some(" / 60"),
        "HOUR" => Some(" / 3600"),
        _ => None,
    };
    if let Some(factor) = factor {
        let left = g.sql_key(id, "this")?;
        let right = g.sql_key(id, "expression")?;
        let sec_diff = format!("UNIX_TIMESTAMP({left}) - UNIX_TIMESTAMP({right})");
        return Ok(match factor.is_empty() {
            true => sec_diff,
            false => format!("({sec_diff}){factor}"),
        });
    }
    let months_between = matches!(unit.as_str(), "YEAR" | "QUARTER" | "MONTH");
    let sql_func = if months_between {
        "MONTHS_BETWEEN"
    } else {
        "DATEDIFF"
    };
    let multiplier = match unit.as_str() {
        "YEAR" | "MONTH" | "QUARTER" | "WEEK" | "DAY" => delta(&unit).1,
        _ => 1,
    };
    let multiplier_sql = match multiplier > 1 {
        true => format!(" / {multiplier}"),
        false => String::new(),
    };
    let args = [value(g, id, "this"), value(g, id, "expression")];
    let mut diff_sql = format!("{sql_func}({})", g.format_args(&args, ", ")?);
    if months_between || !multiplier_sql.is_empty() {
        // MONTHS_BETWEEN returns a float, so we need to truncate the fractional part.
        diff_sql = format!("CAST({diff_sql}{multiplier_sql} AS INT)");
    }
    Ok(diff_sql)
}

// py: generators/hive.py::_array_sort_sql
fn array_sort_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "expression") {
        g.unsupported("Hive's SORT_ARRAY does not support a comparator.")?;
    }
    let (asc, nulls_first) = helpers::array_sort_order(&g.ast, id).unwrap_or((false, Some(false)));
    if !asc || nulls_first == Some(false) {
        g.unsupported("Hive's SORT_ARRAY only sorts ascending with NULLs first")?;
    }
    func_of(g, id, "SORT_ARRAY", &["this"])
}

// py: generators/hive.py::_str_to_unix_sql
fn str_to_unix_sql(g: &mut Generator, id: NodeId) -> Sql {
    let format = time_format(g, id)?;
    let this = value(g, id, "this");
    g.func("UNIX_TIMESTAMP", &[this, format.into()])
}

// py: generators/hive.py::_unix_to_time_sql
fn unix_to_time_sql(g: &mut Generator, id: NodeId) -> Sql {
    let timestamp = g.sql_key(id, "this")?;
    let seconds = g.ast.child(id, "scale").is_none_or(|scale| {
        g.ast.is_number(scale) && g.ast.name(scale) == "0"
    });
    if seconds {
        return g.rename_func_sql("FROM_UNIXTIME", id);
    }
    let scale = g.sql_key(id, "scale")?;
    Ok(format!("FROM_UNIXTIME({timestamp} / POW(10, {scale}))"))
}

// py: generators/hive.py::_is_cast_time_format
fn is_cast_time_format(g: &mut Generator, id: NodeId, format: &str) -> Result<bool, SqlglotError> {
    if [HIVE_TIME_FORMAT, HIVE_DATE_FORMAT].contains(&format) {
        return Ok(true);
    }
    if HIVE_NON_PADDED_TIME_FORMATS.contains(&format) {
        // The base render skips the lenient rewrite: a lax specifier pads back
        let padded = helpers::generator_format_time(g, id)?;
        return Ok(padded
            .is_some_and(|padded| [HIVE_TIME_FORMAT, HIVE_DATE_FORMAT].contains(&padded.as_str())));
    }
    Ok(false)
}

fn str_to(g: &mut Generator, id: NodeId, to: &str) -> Sql {
    let mut this = g.sql_key(id, "this")?;
    if let Some(format) = hive_format_time(g, id)?.filter(|format| !format.is_empty())
        && !is_cast_time_format(g, id, &format)?
    {
        this = format!("FROM_UNIXTIME(UNIX_TIMESTAMP({this}, {format}))");
    }
    Ok(format!("CAST({this} AS {to})"))
}

// py: generators/hive.py::_str_to_date_sql
fn str_to_date_sql(g: &mut Generator, id: NodeId) -> Sql {
    str_to(g, id, "DATE")
}

// py: generators/hive.py::_str_to_time_sql
fn str_to_time_sql(g: &mut Generator, id: NodeId) -> Sql {
    str_to(g, id, "TIMESTAMP")
}

// py: generators/hive.py::_to_date_sql
fn to_date_sql(g: &mut Generator, id: NodeId) -> Sql {
    if let Some(format) = hive_format_time(g, id)?.filter(|format| !format.is_empty())
        && !is_cast_time_format(g, id, &format)?
    {
        let this = value(g, id, "this");
        return g.func("TO_DATE", &[this, format.into()]);
    }
    let consumed = g.ast[id].parent.is_some_and(|parent| {
        let kind = g.ast[parent].kind;
        g.flags
            .ts_or_ds_expressions
            .is_some_and(|kinds| kinds.contains(&kind))
    });
    if consumed {
        return g.sql_key(id, "this");
    }
    func_of(g, id, "TO_DATE", &["this"])
}

// py: generators/hive.py::HiveGenerator.TRANSFORMS
fn transform(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::Property => helpers::property_sql,
        Kind::ApproxDistinct => helpers::approx_count_distinct_sql,
        Kind::ArgMax => |g, id| helpers::arg_max_or_min_no_count(g, id, "MAX_BY"),
        Kind::ArgMin => |g, id| helpers::arg_max_or_min_no_count(g, id, "MIN_BY"),
        Kind::Array => |g, id| {
            transforms::preprocess(g, id, &[transforms::inherit_struct_field_names], None)
        },
        Kind::ArrayToString => |g, id| func_of(g, id, "CONCAT_WS", &["expression", "this"]),
        Kind::ArraySort => array_sort_sql,
        Kind::With => helpers::no_recursive_cte_sql,
        Kind::DateDiff | Kind::TsOrDsDiff => date_diff_sql,
        Kind::DateStrToDate => helpers::datestrtodate_sql,
        Kind::DateToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("CAST(DATE_FORMAT({this}, {HIVE_DATEINT_FORMAT}) AS INT)"))
        },
        Kind::DiToDate => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!("TO_DATE(CAST({this} AS STRING), {HIVE_DATEINT_FORMAT})"))
        },
        Kind::StorageHandlerProperty => {
            |g, id| Ok(format!("STORED BY {}", g.sql_key(id, "this")?))
        }
        Kind::GenerateSeries | Kind::GenerateDateArray => helpers::sequence_sql,
        Kind::If => |g, id| helpers::if_sql(g, id, "IF", Value::None),
        Kind::ILike => helpers::no_ilike_sql,
        Kind::JSONExtract | Kind::JSONExtractScalar => {
            |g, id| func_of(g, id, "GET_JSON_OBJECT", &["this", "expression"])
        }
        Kind::Left => helpers::left_to_substring_sql,
        Kind::Map | Kind::VarMap => |g, id| helpers::var_map_sql(g, id, "MAP"),
        Kind::Max => helpers::max_or_greatest,
        Kind::MD5Digest => |g, id| {
            let this = value(g, id, "this");
            let md5 = g.func("MD5", &[this])?;
            g.func("UNHEX", &[md5.into()])
        },
        Kind::Min => helpers::min_or_least,
        Kind::MonthsBetween => {
            |g, id| func_of(g, id, "MONTHS_BETWEEN", &["this", "expression"])
        }
        Kind::NotNullColumnConstraint => |g, id| {
            Ok(match g.flag(id, "allow_null") {
                true => String::new(),
                false => "NOT NULL".to_owned(),
            })
        },
        Kind::Create => |g, id| {
            let steps: [transforms::Transform; 3] = [
                transforms::remove_unique_constraints,
                |ast, id| {
                    transforms::ctas_with_tmp_tables_to_create_tmp_view(ast, id, |_, id| Ok(id))
                },
                transforms::move_schema_columns_to_partitioned_by,
            ];
            transforms::preprocess(g, id, &steps, None)
        },
        Kind::RegexpExtract | Kind::RegexpExtractAll => helpers::regexp_extract_sql,
        Kind::RegexpReplace => helpers::regexp_replace_sql,
        Kind::RegexpLike => |g, id| g.binary(id, "RLIKE"),
        Kind::Right => helpers::right_to_substring_sql,
        Kind::SchemaCommentProperty => |g, id| g.naked_property(id),
        Kind::Split => |g, id| {
            let pattern = [
                Value::from("'\\\\Q'"),
                value(g, id, "expression"),
                "'\\\\E'".into(),
            ];
            let pattern = g.func("CONCAT", &pattern)?;
            let this = value(g, id, "this");
            g.func("SPLIT", &[this, pattern.into()])
        },
        Kind::StrPosition => |g, id| {
            let options = helpers::StrPosition {
                func_name: "LOCATE",
                supports_position: true,
                ..Default::default()
            };
            helpers::strposition_sql(g, id, options)
        },
        Kind::StrToDate => str_to_date_sql,
        Kind::StrToTime => str_to_time_sql,
        Kind::StrToUnix => str_to_unix_sql,
        Kind::StructExtract => helpers::struct_extract_sql,
        Kind::Table => {
            |g, id| transforms::preprocess(g, id, &[transforms::unnest_generate_series], None)
        }
        Kind::TimeStrToTime => |g, id| helpers::timestrtotime_sql(g, id, false),
        Kind::TimestampTrunc => |g, id| {
            let unit = helpers::weekstart_unit_to_str(g, id, "DAY", false)?;
            let this = value(g, id, "this");
            g.func("TRUNC", &[this, unit.into()])
        },
        Kind::TsOrDiToDi => |g, id| {
            let this = g.sql_key(id, "this")?;
            Ok(format!(
                "CAST(SUBSTR(REPLACE(CAST({this} AS STRING), '-', ''), 1, 8) AS INT)"
            ))
        },
        Kind::TsOrDsAdd => add_date_sql,
        Kind::TsOrDsToDate => to_date_sql,
        Kind::TryCast => |g, id| g.cast_sql(id, None),
        Kind::Trim => |g, id| helpers::trim_sql(g, id, ""),
        Kind::UnixToStr => |g, id| {
            let format = time_format(g, id)?;
            let this = value(g, id, "this");
            g.func("FROM_UNIXTIME", &[this, format.into()])
        },
        Kind::UnixToTime => unix_to_time_sql,
        Kind::PartitionedByProperty => {
            |g, id| Ok(format!("PARTITIONED BY {}", g.sql_key(id, "this")?))
        }
        // `self.national_sql(e, prefix="")`
        Kind::National => |g, id| {
            let name = g.ast.name(id).to_owned();
            let string = g.ast.string(&name);
            g.sql(string)
        },
        Kind::ClusteredColumnConstraint | Kind::NonClusteredColumnConstraint => |g, id| {
            let args = Expressions {
                indent: false,
                ..Expressions::key("this")
            };
            Ok(format!("({})", g.expressions(id, args)?))
        },
        Kind::NotForReplicationColumnConstraint | Kind::OnProperty => |_, _| Ok(String::new()),
        Kind::PartitionedByBucket => {
            |g, id| func_of(g, id, "BUCKET", &["expression", "this"])
        }
        Kind::PartitionByTruncate => {
            |g, id| func_of(g, id, "TRUNCATE", &["expression", "this"])
        }
        Kind::PrimaryKeyColumnConstraint => |_, _| Ok("PRIMARY KEY".to_owned()),
        Kind::Levenshtein => |g, id| {
            helpers::unsupported_args(g, id, &["ins_cost", "del_cost", "sub_cost", "max_dist"])?;
            g.rename_func_sql("LEVENSHTEIN", id)
        },
        _ => return None,
    })
}

// py: generators/hive.py::HiveGenerator (the `<key>_sql` methods)
fn method(kind: Kind) -> Option<SqlFn> {
    Some(match kind {
        Kind::DateAdd => dateadd_sql,
        // py: generators/hive.py::HiveGenerator.datesub_sql
        Kind::DateSub => |g, id| {
            let sql = g.class_method_sql(Kind::DateAdd, id);
            sql.unwrap_or_else(|| dateadd_sql(g, id))
        },
        Kind::Is => is_sql,
        Kind::Unnest => |g, id| g.rename_func_sql("EXPLODE", id),
        Kind::Parameter => parameter_sql,
        Kind::Schema => schema_sql,
        Kind::Constraint => constraint_sql,
        Kind::RowFormatSerdeProperty => rowformatserdeproperty_sql,
        Kind::ArrayAgg => arrayagg_sql,
        Kind::Trunc => trunc_sql,
        Kind::DataType => datatype_sql,
        Kind::Struct => struct_sql,
        Kind::ColumnDef => columndef_sql,
        Kind::AlterColumn => altercolumn_sql,
        Kind::RenameColumn => renamecolumn_sql,
        Kind::AlterSet => alterset_sql,
        Kind::SerdeProperties => serdeproperties_sql,
        Kind::Exists => exists_sql,
        Kind::TimeToStr => timetostr_sql,
        Kind::UsingProperty => usingproperty_sql,
        Kind::FileFormatProperty => fileformatproperty_sql,
        Kind::IgnoreNulls => ignorenulls_sql,
        Kind::Version => version_sql,
        _ => return None,
    })
}

// py: generators/hive.py::HiveGenerator.dateadd_sql
pub(super) fn dateadd_sql(g: &mut Generator, id: NodeId) -> Sql {
    let unit = g.ast.text(id, "unit").to_uppercase();
    if !matches!(unit.as_str(), "HOUR" | "MINUTE" | "SECOND") {
        return add_date_sql(g, id);
    }
    let original = super::operand(g.ast.child(id, "this"))?;
    let mut this = g.ast.cast(original, &DType::TIMESTAMP.into(), g.flags.type_mapping, true)?;
    let Some(mut amount) = g.ast.child(id, "expression") else {
        // sqlglot reads `None.is_number` here
        return Err(SqlglotError::Value("'expression'".to_owned()));
    };
    if g.ast.is_number(amount) {
        let text = py_text(&g.ast, amount)?;
        amount = g.ast.string(&text);
    } else if !g.ast.is_string(amount) {
        // Hive's interval constructor does not accept NULL amounts.
        let copy = g.ast.copy(amount);
        let condition = g.ast.is_(copy, &Convert::Null);
        let null = g.ast.create(Kind::Null, []);
        this = g.ast.create(
            Kind::If,
            [
                ("this", condition.into()),
                ("true", null.into()),
                ("false", this.into()),
            ],
        );
        let zero = g.ast.number("0");
        amount = g.ast.create(
            Kind::Coalesce,
            [("this", amount.into()), ("expressions", vec![zero].into())],
        );
    }
    let unit = value(g, id, "unit");
    let interval = g
        .ast
        .create(Kind::Interval, [("this", amount.into()), ("unit", unit)]);
    let operator = match g.ast.is(id, Kind::DateSub) {
        true => Kind::Sub,
        false => Kind::Add,
    };
    let binary = g
        .ast
        .binop(this, operator, &Convert::Node(interval), false);
    helpers::date_delta_to_binary_sql(g, id, binary)
}

// py: generators/hive.py::HiveGenerator.is_sql
fn is_sql(g: &mut Generator, id: NodeId) -> Sql {
    // A star can expand in ISNULL(t.*), but t.* IS NULL is invalid.
    if let Some(this) = g.ast.child(id, "this")
        && g.ast.is_any(this, &[Kind::Star, Kind::Column, Kind::Dot])
        && g.ast.is_star(this)
    {
        let name = match g.flag(id, "negate") {
            true => "ISNOTNULL",
            false => "ISNULL",
        };
        return g.func(name, &[this.into()]);
    }
    g.is_sql(id)
}

// py: generators/hive.py::HiveGenerator.parameter_sql
fn parameter_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = g.sql_key(id, "this")?;
    let expression = g.sql_key(id, "expression")?;
    if !expression.is_empty() {
        this = format!("{this}:{expression}");
    }
    let assigned = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::EQ)
            && g.ast[parent]
                .parent
                .is_some_and(|outer| g.ast.is(outer, Kind::SetItem))
    });
    // We need to produce SET key = value instead of SET ${key} = value
    Ok(match assigned {
        true => this,
        false => format!("${{{this}}}"),
    })
}

// py: generators/hive.py::HiveGenerator.schema_sql
fn schema_sql(g: &mut Generator, id: NodeId) -> Sql {
    let ordered: Vec<NodeId> = g.ast.find_all(id, &[Kind::Ordered], true).collect();
    for node in ordered {
        if *g.ast.get(node, "desc") == Value::Bool(false) {
            g.ast.set(node, "desc", Value::None);
        }
    }
    g.schema_sql(id)
}

// py: generators/hive.py::HiveGenerator.constraint_sql
fn constraint_sql(g: &mut Generator, id: NodeId) -> Sql {
    let properties: Vec<NodeId> = g.ast.find_all(id, &[Kind::Properties], true).collect();
    for node in properties {
        g.ast.pop(node);
    }
    let this = g.sql_key(id, "this")?;
    let args = Expressions {
        sep: " ",
        ..Expressions::flat("expressions")
    };
    let expressions = g.expressions(id, args)?;
    Ok(format!("CONSTRAINT {this} {expressions}"))
}

fn spaced(prefix: &str, sql: String) -> String {
    match sql.is_empty() {
        true => sql,
        false => format!("{prefix}{sql}"),
    }
}

// py: generators/hive.py::HiveGenerator.rowformatserdeproperty_sql
fn rowformatserdeproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    let serde_props = spaced(" ", g.sql_key(id, "serde_properties")?);
    let this = g.sql_key(id, "this")?;
    Ok(format!("ROW FORMAT SERDE {this}{serde_props}"))
}

// py: generators/hive.py::HiveGenerator.arrayagg_sql
fn arrayagg_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = value(g, id, "this");
    if let Some(order) = this.as_node().filter(|&node| g.ast.is(node, Kind::Order)) {
        this = value(g, order, "this");
    }
    g.func("COLLECT_LIST", &[this])
}

// py: generators/hive.py::HiveGenerator.trunc_sql
fn trunc_sql(g: &mut Generator, id: NodeId) -> Sql {
    helpers::unsupported_args(g, id, &["decimals"])?;
    let this = super::operand(g.ast.child(id, "this"))?;
    let cast = g.ast.cast(this, &DType::BIGINT.into(), g.flags.type_mapping, true)?;
    g.sql(cast)
}

// py: generators/hive.py::HiveGenerator.datatype_sql
pub(super) fn datatype_sql(g: &mut Generator, id: NodeId) -> Sql {
    let dtype = g.ast.this(id).as_dtype();
    let parameters: Vec<NodeId> = g
        .ast
        .expressions(id)
        .iter()
        .filter_map(Value::as_node)
        .collect();
    let parameterizable = matches!(
        dtype,
        Some(DType::NVARCHAR | DType::VARCHAR | DType::CHAR | DType::NCHAR)
    );
    if parameterizable && parameters.first().is_none_or(|&p| g.ast.name(p) == "MAX") {
        g.ast.set(id, "this", DType::TEXT);
        g.ast.set(id, "expressions", Value::None);
    } else if g.ast.is_type(id, &[DType::TEXT]) && !parameters.is_empty() {
        g.ast.set(id, "this", DType::VARCHAR);
    } else if g.flags.supports_temporal_precision != Some(true)
        && dtype.is_some_and(|dtype| TEMPORAL_TYPES.contains(&dtype))
    {
        g.ast.set(id, "expressions", Value::None);
    } else if g.ast.is_type(id, &[DType::FLOAT])
        && let Some(size) = g.ast.find(id, &[Kind::DataTypeParam], true)
    {
        let text = g.ast.name(size);
        let size: i64 = text.parse().map_err(|_| {
            SqlglotError::Value(format!("invalid literal for int() with base 10: '{text}'"))
        })?;
        let to = if size <= 32 {
            DType::FLOAT
        } else {
            DType::DOUBLE
        };
        g.ast.set(id, "this", to);
        g.ast.set(id, "expressions", Value::None);
    }
    g.datatype_sql(id)
}

// py: generators/hive.py::HiveGenerator.struct_sql
fn struct_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut values = Vec::new();
    for item in g.ast.expressions(id).to_vec() {
        match item.as_node().filter(|&node| g.ast.is(node, Kind::PropertyEQ)) {
            Some(named) => {
                g.unsupported("Hive does not support named structs.")?;
                values.push(value(g, named, "expression"));
            }
            None => values.push(item),
        }
    }
    g.func("STRUCT", &values)
}

// py: generators/hive.py::HiveGenerator.columndef_sql
pub(super) fn columndef_sql(g: &mut Generator, id: NodeId) -> Sql {
    let sql = g.columndef_sql(id)?;
    let in_struct = g.ast[id].parent.is_some_and(|parent| {
        g.ast.is(parent, Kind::DataType) && g.ast.is_type(parent, &[DType::STRUCT])
    });
    if !in_struct {
        return Ok(sql);
    }
    // The base method has no `sep` argument: swap the separator after the column name
    let column = g.sql_key(id, "this")?;
    match sql.find(&format!("{column} ")) {
        Some(at) if !g.flag(id, "exists") || at > 0 => {
            let end = at + column.len();
            Ok(format!("{}: {}", &sql[..end], &sql[end + 1..]))
        }
        _ => Ok(sql),
    }
}

// py: generators/hive.py::HiveGenerator.altercolumn_sql
fn altercolumn_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "exists") {
        g.unsupported("ALTER COLUMN IF EXISTS is not supported by this dialect")?;
    }
    let this = g.sql_key(id, "this")?;
    let mut new_name = g.sql_key(id, "rename_to")?;
    if new_name.is_empty() {
        new_name.clone_from(&this);
    }
    let dtype = g.sql_key(id, "dtype")?;
    let comment = match g.sql_key(id, "comment")?.is_empty() {
        true => String::new(),
        false => format!(" COMMENT {}", g.sql_key(id, "comment")?),
    };
    let default = g.sql_key(id, "default")?;
    let others = !default.is_empty() || g.flag(id, "drop") || g.flag(id, "visible");
    if others || !g.ast.get(id, "allow_null").is_none() {
        g.unsupported("Unsupported CHANGE COLUMN syntax")?;
    }
    if dtype.is_empty() {
        g.unsupported("CHANGE COLUMN without a type is not supported")?;
    }
    Ok(format!("CHANGE COLUMN {this} {new_name} {dtype}{comment}"))
}

// py: generators/hive.py::HiveGenerator.renamecolumn_sql
fn renamecolumn_sql(g: &mut Generator, _: NodeId) -> Sql {
    g.unsupported("Cannot rename columns without data type defined in Hive")?;
    Ok(String::new())
}

// py: generators/hive.py::HiveGenerator.alterset_sql
fn alterset_sql(g: &mut Generator, id: NodeId) -> Sql {
    let exprs = spaced(" ", g.expressions(id, Expressions::flat("expressions"))?);
    let location = spaced(" LOCATION ", g.sql_key(id, "location")?);
    let file_format = Expressions {
        sep: " ",
        ..Expressions::flat("file_format")
    };
    let file_format = spaced(" FILEFORMAT ", g.expressions(id, file_format)?);
    let serde = spaced(" SERDE ", g.sql_key(id, "serde")?);
    let tags = Expressions {
        sep: "",
        ..Expressions::flat("tag")
    };
    let tags = spaced(" TAGS ", g.expressions(id, tags)?);
    Ok(format!("SET{serde}{exprs}{location}{file_format}{tags}"))
}

// py: generators/hive.py::HiveGenerator.serdeproperties_sql
fn serdeproperties_sql(g: &mut Generator, id: NodeId) -> Sql {
    let prefix = if g.flag(id, "with_") { "WITH " } else { "" };
    let exprs = g.expressions(id, Expressions::flat("expressions"))?;
    Ok(format!("{prefix}SERDEPROPERTIES ({exprs})"))
}

// py: generators/hive.py::HiveGenerator.exists_sql
fn exists_sql(g: &mut Generator, id: NodeId) -> Sql {
    if g.flag(id, "expression") {
        return g.function_fallback_sql(id);
    }
    g.exists_sql(id)
}

// py: generators/hive.py::HiveGenerator.timetostr_sql
fn timetostr_sql(g: &mut Generator, id: NodeId) -> Sql {
    let mut this = value(g, id, "this");
    if let Some(inner) = this
        .as_node()
        .filter(|&node| g.ast.is(node, Kind::TimeStrToTime))
    {
        this = value(g, inner, "this");
    }
    let format = hive_format_time(g, id)?;
    g.func("DATE_FORMAT", &[this, format.into()])
}

// py: generators/hive.py::HiveGenerator.usingproperty_sql
fn usingproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    let kind = g.ast.text(id, "kind").to_owned();
    Ok(format!("USING {kind} {}", g.sql_key(id, "this")?))
}

// py: generators/hive.py::HiveGenerator.fileformatproperty_sql
pub(super) fn fileformatproperty_sql(g: &mut Generator, id: NodeId) -> Sql {
    let formats = g
        .ast
        .child(id, "this")
        .is_some_and(|this| g.ast.is(this, Kind::InputOutputFormat));
    let this = match formats {
        true => g.sql_key(id, "this")?,
        false => g.ast.name(id).to_uppercase(),
    };
    Ok(format!("STORED AS {this}"))
}

// py: generators/hive.py::HiveGenerator.ignorenulls_sql
fn ignorenulls_sql(g: &mut Generator, id: NodeId) -> Sql {
    const IGNORE_NULLS_FUNCS: [Kind; 4] =
        [Kind::First, Kind::Last, Kind::FirstValue, Kind::LastValue];
    let Some(this) = g
        .ast
        .child(id, "this")
        .filter(|&this| g.ast.is_any(this, &IGNORE_NULLS_FUNCS))
    else {
        return g.nulls_sql(id);
    };
    let name = g.ast[this]
        .kind
        .info()
        .sql_names
        .first()
        .copied()
        .unwrap_or_default();
    let argument = value(g, this, "this");
    let ignore = g.ast.create(Kind::Boolean, [("this", true.into())]);
    g.func(name, &[argument, ignore.into()])
}

// py: generators/hive.py::HiveGenerator.version_sql
fn version_sql(g: &mut Generator, id: NodeId) -> Sql {
    Ok(g.version_sql(id)?.replacen("FOR ", "", 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    // to_py refuses such an exponent before `add_date_sql` sees it
    #[test]
    fn an_exponent_out_of_range_is_an_error() {
        assert!(scaled("1E+99999999999999999999", 7).is_err());
    }

    #[test]
    fn a_node_that_is_no_scalar_has_no_text() {
        let mut ast = Ast::new();
        let node = ast.create(Kind::Null, []);
        assert!(py_text(&ast, node).is_err());
    }
}
