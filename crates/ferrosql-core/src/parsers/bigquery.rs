//! Port of `sqlglot/parsers/bigquery.py`.

use super::hive::{arg, of_first};
use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{Ast, DType, Kind, NodeId, Value};
use crate::dialects::{Dialect, helpers};
use crate::expressions::{Name, PyScalar};
use crate::helper::split_num_words;
use crate::errors::SqlglotError;
use crate::generator::{Generator, GeneratorOptions};
use crate::parser::port::json_with_path;
use crate::parser::query::TableArgs;
use crate::parser::statement::SelectArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_bracket",
        "_parse_cluster_property",
        "_parse_column",
        "_parse_column_ops",
        "_parse_json_object",
        "_parse_lambda",
        "_parse_table_part",
        "_parse_table_parts",
        "_parse_unnest",
        "_pivot_column_value_name",
    ],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.primary.parse_column = parse_column;
    hooks.primary.parse_column_ops = parse_column_ops;
    hooks.primary.parse_bracket = parse_bracket;
    hooks.ddl.parse_cluster_property = parse_cluster_property;
    hooks.query.parse_table_part = parse_table_part;
    hooks.query.parse_table_parts = parse_table_parts;
    hooks.query.parse_table_parts_fast = parse_table_parts_fast;
    hooks.query.parse_unnest = parse_unnest;
    hooks.query.pivot_column_value_name = pivot_column_value_name;
    hooks.functions.parse_lambda = parse_lambda;
    hooks.functions.parse_json_object = parse_json_object;
}

// py: parsers/bigquery.py::BigQueryParser.STATEMENT_PARSERS
// py: parsers/bigquery.py::BigQueryParser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Statement, Key::Token(TokenType::ELSE | TokenType::END)) => |p| {
            let start = p.prev().clone();
            p.parse_as_command(&start).map(Some)
        },
        (Table::Statement, Key::Token(TokenType::FOR)) => parse_for_in,
        (Table::Statement, Key::Token(TokenType::EXPORT)) => parse_export_data,
        (Table::Constraint, Key::Str("OPTIONS")) => |p| {
            let expressions = p.parse_with_property()?;
            p.expression(Kind::Properties, [("expressions", expressions.into())])
                .map(Some)
        },
        (Table::FunctionParser, Key::Str(name)) => function_parser(name)?,
        _ => return None,
    })
}

fn function_parser(name: &str) -> Option<ParseFn> {
    Some(match name {
        "ARRAY" => |p| {
            let statement = p.parse_statement()?;
            let expressions: Vec<NodeId> = statement.into_iter().collect();
            p.expression(
                Kind::Array,
                [
                    ("expressions", expressions.into()),
                    ("struct_name_inheritance", true.into()),
                ],
            )
            .map(Some)
        },
        "JSON_ARRAY" => |p| {
            let expressions = p.parse_csv(|p| p.parse_bitwise())?;
            p.expression(Kind::JSONArray, [("expressions", expressions.into())])
                .map(Some)
        },
        "MAKE_INTERVAL" => parse_make_interval,
        "PREDICT" => |p| parse_ml(p, Kind::Predict, None),
        "TRANSLATE" => parse_translate,
        "FEATURES_AT_TIME" => parse_features_at_time,
        "GENERATE_EMBEDDING" => |p| parse_ml(p, Kind::GenerateEmbedding, None),
        "GENERATE_TEXT_EMBEDDING" => |p| parse_ml(p, Kind::GenerateEmbedding, Some(true)),
        "GENERATE_TEXT" => |p| parse_generate(p, Kind::GenerateText),
        "GENERATE_TABLE" => |p| parse_generate(p, Kind::GenerateTable),
        "GENERATE_BOOL" => |p| parse_generate(p, Kind::GenerateBool),
        "GENERATE_INT" => |p| parse_generate(p, Kind::GenerateInt),
        "GENERATE_DOUBLE" => |p| parse_generate(p, Kind::GenerateDouble),
        "VECTOR_SEARCH" => parse_vector_search,
        "FORECAST" => parse_forecast,
        _ => return None,
    })
}

// py: parsers/bigquery.py::BigQueryParser.FUNCTIONS
// py: parsers/bigquery.py::BigQueryParser.EXTRACT_FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "DAYOFWEEK" => |p, args| {
            let args = args.into_iter().map(Value::Node).collect();
            Ok(p.ast.from_arg_list(Kind::DayOfWeek, args))
        },
        "CONTAINS_SUBSTR" => build_contains_substring,
        "DATE" => |p, args| {
            let kind = match args.len() {
                3 => Kind::DateFromParts,
                _ => Kind::Date,
            };
            Ok(from_args(p, kind, args))
        },
        "DATE_ADD" => |p, args| date_delta(p, &args, Kind::DateAdd),
        "DATE_SUB" => |p, args| date_delta(p, &args, Kind::DateSub),
        "DATETIME_ADD" => |p, args| date_delta(p, &args, Kind::DatetimeAdd),
        "DATETIME_SUB" => |p, args| date_delta(p, &args, Kind::DatetimeSub),
        "TIME_ADD" => |p, args| date_delta(p, &args, Kind::TimeAdd),
        "TIME_SUB" => |p, args| date_delta(p, &args, Kind::TimeSub),
        "TIMESTAMP_ADD" => |p, args| date_delta(p, &args, Kind::TimestampAdd),
        "TIMESTAMP_SUB" => |p, args| date_delta(p, &args, Kind::TimestampSub),
        "DATE_DIFF" => |p, args| Ok(date_diff(p, &args, Kind::DateDiff)),
        "DATETIME_DIFF" => |p, args| Ok(date_diff(p, &args, Kind::DatetimeDiff)),
        "DATE_TRUNC" => |p, args| {
            let node = p.ast.create(
                Kind::DateTrunc,
                [
                    ("unit", arg(&args, 1)),
                    ("this", arg(&args, 0)),
                    ("zone", arg(&args, 2)),
                ],
            );
            normalize_bare_week(p, node)
        },
        "DATETIME" => |p, args| {
            let kind = match args.len() {
                1 => Kind::TsOrDsToDatetime,
                2 => Kind::Datetime,
                _ => Kind::TimestampFromParts,
            };
            Ok(from_args(p, kind, args))
        },
        "DATETIME_TRUNC" => |p, args| {
            let node = from_args(p, Kind::DatetimeTrunc, args);
            normalize_bare_week(p, node)
        },
        "TIMESTAMP_TRUNC" => |p, args| {
            let node = from_args(p, Kind::TimestampTrunc, args);
            normalize_bare_week(p, node)
        },
        "LAST_DAY" => |p, args| {
            let node = from_args(p, Kind::LastDay, args);
            normalize_bare_week(p, node)
        },
        "DIV" => |p, args| {
            let pair = [("this", arg(&args, 0)), ("expression", arg(&args, 1))];
            Ok(p.ast.create(Kind::IntDiv, pair))
        },
        "EDIT_DISTANCE" => build_levenshtein,
        "FORMAT_DATE" => |p, args| format_time(p, &args, Kind::TsOrDsToDate),
        "FORMAT_DATETIME" => |p, args| format_time(p, &args, Kind::TsOrDsToDatetime),
        "FORMAT_TIMESTAMP" => |p, args| format_time(p, &args, Kind::TsOrDsToTimestamp),
        "FORMAT_TIME" => |p, args| format_time(p, &args, Kind::TsOrDsToTime),
        "JSON_EXTRACT_SCALAR" | "JSON_VALUE" => {
            |p, args| json_default_path(p, Kind::JSONExtractScalar, args)
        }
        "JSON_EXTRACT_ARRAY" | "JSON_QUERY_ARRAY" => {
            |p, args| json_default_path(p, Kind::JSONExtractArray, args)
        }
        "JSON_EXTRACT_STRING_ARRAY" | "JSON_VALUE_ARRAY" => {
            |p, args| json_default_path(p, Kind::JSONValueArray, args)
        }
        "JSON_QUERY" => |p, args| json_with_path(p, Kind::JSONExtract, args),
        "JSON_STRIP_NULLS" => build_json_strip_nulls,
        "LENGTH" => |p, args| {
            let pair = [("this", arg(&args, 0)), ("binary", true.into())];
            Ok(p.ast.create(Kind::Length, pair))
        },
        "NORMALIZE_AND_CASEFOLD" => |p, args| {
            Ok(p.ast.create(
                Kind::Normalize,
                [
                    ("this", arg(&args, 0)),
                    ("form", arg(&args, 1)),
                    ("is_casefold", true.into()),
                ],
            ))
        },
        "TO_HEX" => |p, args| {
            let value = args.first().copied();
            Ok(match value {
                Some(md5) if p.ast.is(md5, Kind::MD5Digest) => {
                    let this = p.ast.get(md5, "this").clone();
                    p.ast.create(Kind::MD5, [("this", this)])
                }
                _ => of_first(p, Kind::LowerHex, &args),
            })
        },
        "PARSE_DATE" => |p, args| {
            let node = parsed(p, &args, Kind::StrToDate);
            Ok(with_default_year(p, node))
        },
        "PARSE_TIME" => |p, args| Ok(parsed(p, &args, Kind::ParseTime)),
        "PARSE_TIMESTAMP" => |p, args| {
            let node = parsed(p, &args, Kind::StrToTime);
            p.ast.set(node, "zone", arg(&args, 2));
            Ok(with_default_year(p, node))
        },
        "PARSE_DATETIME" => |p, args| {
            let node = parsed(p, &args, Kind::ParseDatetime);
            Ok(with_default_year(p, node))
        },
        "REGEXP_EXTRACT" | "REGEXP_SUBSTR" => {
            |p, args| Ok(regexp_extract(p, &args, Kind::RegexpExtract))
        }
        "REGEXP_EXTRACT_ALL" => |p, args| Ok(regexp_extract(p, &args, Kind::RegexpExtractAll)),
        "SHA256" => |p, args| Ok(sha2(p, &args, "256")),
        "SHA512" => |p, args| Ok(sha2(p, &args, "512")),
        "SPLIT" => |p, args| {
            let delimiter = match args.get(1) {
                Some(&delimiter) => delimiter,
                None => p.ast.string(","),
            };
            let pair = [("this", arg(&args, 0)), ("expression", delimiter.into())];
            Ok(p.ast.create(Kind::Split, pair))
        },
        "TIME" => |p, args| {
            let kind = match args.len() {
                1 => return Ok(of_first(p, Kind::TsOrDsToTime, &args)),
                2 => Kind::Time,
                _ => Kind::TimeFromParts,
            };
            Ok(from_args(p, kind, args))
        },
        "TIMESTAMP" => |p, args| {
            let node = from_args(p, Kind::Timestamp, args);
            p.ast.set(node, "with_tz", true);
            Ok(node)
        },
        "TIMESTAMP_DIFF" => |p, args| {
            let node = p.ast.create(
                Kind::TimestampDiff,
                [
                    ("this", arg(&args, 0)),
                    ("expression", arg(&args, 1)),
                    ("unit", arg(&args, 2)),
                    ("boundary_for_date", true.into()),
                ],
            );
            normalize_bare_week(p, node)
        },
        "TIMESTAMP_MICROS" => |p, args| Ok(unix_to_time(p, &args, Some("6"))),
        "TIMESTAMP_MILLIS" => |p, args| Ok(unix_to_time(p, &args, Some("3"))),
        "TIMESTAMP_SECONDS" => |p, args| Ok(unix_to_time(p, &args, None)),
        "TO_JSON" => |p, args| {
            Ok(p.ast.create(
                Kind::JSONFormat,
                [
                    ("this", arg(&args, 0)),
                    ("options", arg(&args, 1)),
                    ("to_json", true.into()),
                ],
            ))
        },
        "WEEK" => |p, args| {
            let name = match args.first() {
                Some(&node) => Name::Node(node),
                None => Name::Str(""),
            };
            let var = p.ast.var(name)?;
            Ok(p.ast.create(Kind::WeekStart, [("this", var.into())]))
        },
        _ => return None,
    })
}

fn from_args(p: &mut Parser, kind: Kind, args: Vec<NodeId>) -> NodeId {
    let args = args.into_iter().map(Value::Node).collect();
    p.ast.from_arg_list(kind, args)
}

/// The key of `kind` which equals `name`.
fn arg_key(kind: Kind, name: &str) -> Res<&'static str> {
    let found = kind.info().arg_types.iter().find(|(key, _)| *key == name);
    found
        .map(|(key, _)| *key)
        .ok_or_else(|| crate::not_ported("parsers/bigquery.py with an unknown named argument"))
}

// py: parsers/bigquery.py::_build_contains_substring
fn build_contains_substring(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let this = of_first(p, Kind::Lower, &args);
    let expression = p.ast.create(Kind::Lower, [("this", arg(&args, 1))]);
    Ok(p.ast.create(
        Kind::Contains,
        [
            ("this", this.into()),
            ("expression", expression.into()),
            ("json_scope", arg(&args, 2)),
        ],
    ))
}

// py: parsers/bigquery.py::_normalize_bare_week
fn normalize_bare_week(p: &mut Parser, node: NodeId) -> Res<NodeId> {
    let bare_week = p.ast.child(node, "unit").is_some_and(|unit| {
        p.ast.is_any(unit, &[Kind::Literal, Kind::Var])
            && p.ast.name(unit).eq_ignore_ascii_case("WEEK")
    });
    if bare_week {
        let sunday = p.ast.var(Name::Str("SUNDAY"))?;
        let start = p.ast.create(Kind::WeekStart, [("this", sunday.into())]);
        p.ast.set(node, "unit", start);
    }
    Ok(node)
}

// py: parsers/bigquery.py::build_date_diff
fn date_diff(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let node = p.ast.create(
        kind,
        [
            ("this", arg(args, 0)),
            ("expression", arg(args, 1)),
            ("unit", arg(args, 2)),
            ("date_part_boundary", true.into()),
        ],
    );
    // the unit is only rewritten, which cannot fail for a fixed name
    normalize_bare_week(p, node).unwrap_or(node)
}

fn date_delta(p: &mut Parser, args: &[NodeId], kind: Kind) -> Res<NodeId> {
    helpers::build_date_delta_with_interval(&mut p.ast, args, kind, None)
}

// py: parsers/bigquery.py::_build_extract_json_with_default_path
fn json_default_path(p: &mut Parser, kind: Kind, mut args: Vec<NodeId>) -> Res<NodeId> {
    if args.len() == 1 {
        args.push(p.ast.string("$"));
    }
    json_with_path(p, kind, args)
}

/// `build_formatted_time(kind)([seq_get(args, 1), seq_get(args, 0)], dialect)`.
fn parsed(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let format = args
        .first()
        .map(|&format| helpers::target_format_time(&mut p.ast, format, &p.dialect));
    let pair = [("this", arg(args, 1)), ("format", format.into())];
    p.ast.create(kind, pair)
}

// py: parsers/bigquery.py::_build_parse_date
// py: parsers/bigquery.py::_build_parse_timestamp
// py: parsers/bigquery.py::_build_parse_datetime
fn with_default_year(p: &mut Parser, node: NodeId) -> NodeId {
    let year = p.ast.number("1970");
    p.ast.set(node, "default_year", year);
    node
}

// py: parsers/bigquery.py::_build_format_time
fn format_time(p: &mut Parser, args: &[NodeId], kind: Kind) -> Res<NodeId> {
    let value = p.ast.create(kind, [("this", arg(args, 1))]);
    let format = args
        .first()
        .map(|&format| helpers::target_format_time(&mut p.ast, format, &p.dialect));
    let pair = [("this", value.into()), ("format", format.into())];
    let node = p.ast.create(Kind::TimeToStr, pair);
    p.ast.set(node, "zone", arg(args, 2));
    Ok(node)
}

// py: parsers/bigquery.py::_build_json_strip_nulls
fn build_json_strip_nulls(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let node = of_first(p, Kind::JSONStripNulls, &args);
    for &value in args.iter().skip(1) {
        let key = match p.ast.is(value, Kind::Kwarg) {
            true => {
                let this = p.ast.child(value, "this");
                let name = this.map_or_else(String::new, |this| p.ast.name(this).to_lowercase());
                arg_key(Kind::JSONStripNulls, &name)?
            }
            false => "expression",
        };
        p.ast.set(node, key, value);
    }
    Ok(node)
}

// py: parsers/bigquery.py::_build_levenshtein
fn build_levenshtein(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let max_dist = args
        .get(2)
        .map_or(Value::None, |&node| p.ast.get(node, "expression").clone());
    Ok(p.ast.create(
        Kind::Levenshtein,
        [
            ("this", arg(&args, 0)),
            ("expression", arg(&args, 1)),
            ("max_dist", max_dist),
        ],
    ))
}

// py: parsers/bigquery.py::_build_regexp_extract
fn regexp_extract(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let single_group = args.get(1).is_some_and(|&pattern| {
        (p.ast.is_string(pattern) || p.ast.is(pattern, Kind::RawString))
            && super::snowflake::capture_groups(p.ast.name(pattern)) == Some(1)
    });
    let group = match (single_group, kind) {
        (true, _) => Some(p.ast.number("1")),
        (false, Kind::RegexpExtractAll) => Some(p.ast.number("0")),
        (false, _) => None,
    };
    let mut parts = vec![
        ("this", arg(args, 0)),
        ("expression", arg(args, 1)),
        ("position", arg(args, 2)),
        ("occurrence", arg(args, 3)),
        ("group", group.into()),
    ];
    if kind == Kind::RegexpExtract {
        let dialect = &p.dialect;
        parts.extend([
            (
                "null_if_pos_overflow",
                dialect.regexp_extract_position_overflow_returns_null.into(),
            ),
            (
                "null_if_no_match",
                dialect.regexp_extract_no_match_returns_null.into(),
            ),
            (
                "empty_if_group_missing",
                dialect.regexp_extract_missing_group_returns_empty.into(),
            ),
        ]);
    }
    p.ast.create(kind, parts)
}

fn sha2(p: &mut Parser, args: &[NodeId], length: &str) -> NodeId {
    let length = p.ast.number(length);
    let pair = [("this", arg(args, 0)), ("length", length.into())];
    p.ast.create(Kind::SHA2Digest, pair)
}

fn unix_to_time(p: &mut Parser, args: &[NodeId], scale: Option<&str>) -> NodeId {
    let scale = scale.map(|scale| p.ast.number(scale));
    let pair = [("this", arg(args, 0)), ("scale", scale.into())];
    p.ast.create(Kind::UnixToTime, pair)
}

/// `split_num_words(name, ".", min_num_words)` which keeps the dots of a domain scoped project.
// py: parsers/bigquery.py::_split_qualified_name
fn split_qualified_name(name: &str, min_num_words: isize) -> Res<Vec<Option<String>>> {
    const DOMAIN_DOT: &str = "\0";
    let masked = match name.split_once(':') {
        Some((domain, rest)) if domain.contains('.') => {
            format!("{}:{rest}", domain.replace('.', DOMAIN_DOT))
        }
        _ => name.to_owned(),
    };
    let words = split_num_words(&masked, ".", min_num_words, true)
        .map_err(|error| SqlglotError::Value(error.to_string()))?;
    Ok(words
        .into_iter()
        .map(|word| word.map(|word| word.replace(DOMAIN_DOT, ".")))
        .collect())
}

/// `".".join(p.name for p in expression.parts)` and whether a part holds a dot.
fn joined_parts(p: &Parser, node: NodeId) -> Res<(String, bool)> {
    let parts = p.ast.parts(node)?;
    let names: Vec<&str> = parts.iter().map(|&part| p.ast.name(part)).collect();
    Ok((names.join("."), names.iter().any(|name| name.contains('.'))))
}

/// The quoted identifiers of the split name; the last `count - 1` parts stay apart.
fn split_identifiers(p: &mut Parser, name: &str, count: isize) -> Res<Vec<Option<NodeId>>> {
    let words = split_qualified_name(name, count)?;
    Ok(words
        .into_iter()
        .map(|word| word.map(|word| p.ast.identifier(&word, Some(true))))
        .collect())
}

/// `this_id`, or the `Dot` of it and what follows.
fn dotted(p: &mut Parser, parts: &[Option<NodeId>]) -> Res<Option<NodeId>> {
    let parts: Vec<NodeId> = parts.iter().copied().flatten().collect();
    Ok(match parts[..] {
        [] => None,
        [this] => Some(this),
        _ => Some(p.ast.dot_build(&parts)?),
    })
}

// py: parsers/bigquery.py::BigQueryParser._pivot_column_value_name
fn pivot_column_value_name(p: &mut Parser, field: NodeId, has_prefix: bool) -> Res<String> {
    let value = p.ast.unnest(field);
    if p.ast.is_int(value)
        && let PyScalar::Int(number) = p.ast.to_py(value)?
    {
        return Ok(match number.strip_prefix('-') {
            Some(positive) if positive != "0" => format!("minus_{positive}"),
            _ if has_prefix => number,
            _ => format!("_{number}"),
        });
    }
    if p.ast[value].kind == Kind::Cast
        && p.ast.is_type(value, &[DType::DATE])
        && p.ast
            .child(value, "this")
            .is_some_and(|this| p.ast.is_string(this))
    {
        let text = p.ast.name(value);
        let name = date_name(text).unwrap_or_else(|| text.replace('-', "_"));
        return Ok(match has_prefix {
            true => name,
            false => format!("_{name}"),
        });
    }
    p.pivot_column_value_name_base(field, has_prefix)
}

/// `YYYY_MM_DD` of a `YYYY-M-D` date string.
fn date_name(text: &str) -> Option<String> {
    let mut parts = text.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    let number = |part: &str, lengths: std::ops::RangeInclusive<usize>| {
        let digits = part.bytes().all(|byte| byte.is_ascii_digit());
        (digits && lengths.contains(&part.len())).then(|| part.parse::<u32>().ok())?
    };
    if parts.next().is_some() {
        return None;
    }
    let (year, month, day) = (number(year, 4..=4)?, number(month, 1..=2)?, number(day, 1..=2)?);
    Some(format!("{year}_{month:02}_{day:02}"))
}

// py: parsers/bigquery.py::BigQueryParser._parse_for_in
fn parse_for_in(p: &mut Parser) -> Res {
    let index = p.index;
    let this = p.parse_range(None, true)?;
    p.match_text_seq(&["DO"]);
    if p.match_(TokenType::COMMAND) {
        p.retreat(index);
        let start = p.prev().clone();
        return p.parse_as_command(&start).map(Some);
    }
    let expression = p.parse_statement()?;
    p.expression(
        Kind::ForIn,
        [("this", this.into()), ("expression", expression.into())],
    )
    .map(Some)
}

// py: parsers/bigquery.py::BigQueryParser._parse_table_part
fn parse_table_part(p: &mut Parser, schema: bool) -> Res {
    let this = match p.parse_table_part_base(schema)? {
        Some(this) => Some(this),
        None => p.parse_number()?,
    };
    let Some(this) = this else {
        return Ok(None);
    };

    // https://cloud.google.com/bigquery/docs/reference/standard-sql/lexical#table_names
    let (name, quoted) = if p.ast.is(this, Kind::Identifier) {
        let mut name = p.ast.name(this).to_owned();
        while p.peek(TokenType::DASH) && p.has_next() {
            let start = p.index;
            while p.is_connected()
                && !matches!(
                    p.curr_type(),
                    TokenType::DOT | TokenType::L_PAREN | TokenType::R_PAREN
                )
            {
                p.advance();
            }
            if start == p.index {
                break;
            }
            name += &p.find_sql(p.token(start), p.prev());
        }
        (name, p.ast.get(this, "quoted").clone())
    } else if p.ast.is(this, Kind::Literal) {
        let mut name = p.ast.name(this).to_owned();
        if p.is_connected() && p.parse_var(true, None, false)?.is_some() {
            name += &p.prev().text;
        }
        (name, Value::Bool(true))
    } else {
        return Ok(Some(this));
    };

    let identifier = p
        .ast
        .create(Kind::Identifier, [("this", name.into()), ("quoted", quoted)]);
    p.ast.copy_positions(identifier, this);
    Ok(Some(identifier))
}

// py: parsers/bigquery.py::BigQueryParser._parse_table_parts
fn parse_table_parts(p: &mut Parser, schema: bool, is_db_reference: bool, _: bool) -> Res {
    let table = p.parse_table_parts_base(schema, is_db_reference, true)?;
    requalify_table(p, table)
}

/// `_parse_table_parts(fast=True)`.
fn parse_table_parts_fast(p: &mut Parser, allow_keywords: bool) -> Res {
    let table = p.parse_table_parts_fast_base(allow_keywords)?;
    requalify_table(p, table)
}

/// `Identifier(this=part)` for both halves of a `a.b` name, at the position of `previous`.
fn split_in_two(p: &mut Parser, previous: NodeId) -> Option<[NodeId; 2]> {
    if p.ast.get(previous, "quoted").truthy() {
        return None;
    }
    let name = p.ast.name(previous).to_owned();
    let (first, second) = name.split_once('.')?;
    if second.contains('.') {
        return None;
    }
    Some([first, second].map(|part| {
        let identifier = p.ast.create(Kind::Identifier, [("this", part.into())]);
        p.ast.copy_positions(identifier, previous);
        identifier
    }))
}

/// What `BigQueryParser._parse_table_parts` does with the base method's table.
fn requalify_table(p: &mut Parser, table: Option<NodeId>) -> Res {
    let Some(mut table) = table.filter(|&node| p.ast.is(node, Kind::Table)) else {
        return Ok(table);
    };

    // proj-1.db.tbl -- `1.` is tokenized as a float so we need to unravel it here
    if p.ast.text(table, "catalog").is_empty() {
        if !p.ast.text(table, "db").is_empty() {
            if let Some([catalog, db]) = p.ast.child(table, "db").and_then(|db| split_in_two(p, db))
            {
                p.ast.set(table, "catalog", catalog);
                p.ast.set(table, "db", db);
            }
        } else if let Some(this) = p.ast.child(table, "this")
            // `Table.name` is empty for a function
            && !p.ast.is(this, Kind::Func)
            && let Some([db, this]) = split_in_two(p, this)
        {
            p.ast.set(table, "db", db);
            p.ast.set(table, "this", this);
        }
    }

    let mut alias = None;
    if let Some(this) = p.ast.child(table, "this")
        && p.ast.is(this, Kind::Identifier)
    {
        let (name, dots) = joined_parts(p, table)?;
        if dots {
            alias = Some(this);
            let parts = split_identifiers(p, &name, 3)?;
            for &part in parts.iter().take(3).flatten() {
                p.ast.copy_positions(part, this);
            }
            let this = dotted(p, parts.get(2..).unwrap_or_default())?;
            let pivots = p.ast.get(table, "pivots").clone();
            table = p.ast.create(
                Kind::Table,
                [
                    ("this", this.into()),
                    ("db", parts.get(1).copied().flatten().into()),
                    ("catalog", parts.first().copied().flatten().into()),
                    ("pivots", pivots),
                ],
            );
            p.ast[table].meta.insert("quoted_table".into(), true);
        }
    }

    // `INFORMATION_SCHEMA.X` is a single quoted identifier, so that the table has three parts
    let parts = p.ast.parts(table)?;
    if let [.., schema, view] = parts[..]
        && p.ast.name(schema).eq_ignore_ascii_case("INFORMATION_SCHEMA")
    {
        let alias = Name::Node(alias.unwrap_or(view));
        p.ast
            .alias_(table, Some(alias), Some(&[]), None, false)?;
        let name = format!("{}.{}", p.ast.name(schema), p.ast.name(view));
        let new_this = p.ast.identifier(&name, Some(true));
        let positions = [(schema, "line"), (view, "col"), (schema, "start"), (view, "end")]
            .map(|(part, key)| p.ast[part].meta.get(key).clone());
        p.ast.update_positions(new_this, positions);
        let before = |back: usize| {
            let at = parts.len().checked_sub(back)?;
            parts.get(at).copied()
        };
        let (db, catalog) = (before(3), before(4));
        p.ast.set(table, "this", new_this);
        p.ast.set(table, "db", db);
        p.ast.set(table, "catalog", catalog);
        p.ast[table].meta.insert("quoted_table".into(), true);
    }

    Ok(Some(table))
}

// py: parsers/bigquery.py::BigQueryParser._parse_column
fn parse_column(p: &mut Parser) -> Res {
    let column = p.parse_column_base()?;
    let Some(node) = column.filter(|&node| p.ast.is(node, Kind::Column)) else {
        return Ok(column);
    };
    let (name, dots) = joined_parts(p, node)?;
    if !dots {
        return Ok(column);
    }
    let parts = split_identifiers(p, &name, 4)?;
    let this = dotted(p, parts.get(3..).unwrap_or_default())?;
    let part = |at: usize| Value::from(parts.get(at).copied().flatten());
    let column = p.ast.create(
        Kind::Column,
        [
            ("this", this.into()),
            ("table", part(2)),
            ("db", part(1)),
            ("catalog", part(0)),
        ],
    );
    p.ast[column].meta.insert("quoted_column".into(), true);
    Ok(Some(column))
}

// py: parsers/bigquery.py::BigQueryParser._parse_cluster_property
fn parse_cluster_property(p: &mut Parser) -> Res<NodeId> {
    let expressions = p.parse_csv(|p| p.parse_column())?;
    p.expression(Kind::ClusterProperty, [("expressions", expressions.into())])
}

/// Converts `JSON_OBJECT`'s "signature 2", two arrays, into key value pairs.
// py: parsers/bigquery.py::BigQueryParser._parse_json_object
fn parse_json_object(p: &mut Parser, _agg: bool) -> Res {
    let Some(object) = p.parse_json_object_base(false)? else {
        return Ok(None);
    };
    let first = p.ast.expressions(object).first().and_then(Value::as_node);
    let arrays = first.and_then(|pair| {
        let keys = p.ast.child(pair, "this")?;
        let values = p.ast.child(pair, "expression")?;
        (p.ast.is(keys, Kind::Array) && p.ast.is(values, Kind::Array)).then_some((keys, values))
    });
    if let Some((keys, values)) = arrays {
        let keys = helpers::nodes(&p.ast, keys, "expressions");
        let values = helpers::nodes(&p.ast, values, "expressions");
        let pairs: Vec<NodeId> = keys
            .into_iter()
            .zip(values)
            .map(|(key, value)| {
                let pair = [("this", key.into()), ("expression", value.into())];
                p.ast.create(Kind::JSONKeyValue, pair)
            })
            .collect();
        p.ast.set(object, "expressions", pairs);
    }
    Ok(Some(object))
}

// py: parsers/bigquery.py::BigQueryParser._parse_bracket
fn parse_bracket(p: &mut Parser, this: Option<NodeId>) -> Res {
    let bracket = p.parse_bracket_base(this)?;
    let Some(node) = bracket else {
        return Ok(None);
    };
    if p.ast.is(node, Kind::Array) {
        p.ast.set(node, "struct_name_inheritance", true);
    }
    if this == bracket || !p.ast.is(node, Kind::Bracket) {
        return Ok(bracket);
    }
    for expression in helpers::nodes(&p.ast, node, "expressions") {
        let found = match p.ast.name(expression).to_uppercase().as_str() {
            "OFFSET" => Some((0, false)),
            "ORDINAL" => Some((1, false)),
            "SAFE_OFFSET" => Some((0, true)),
            "SAFE_ORDINAL" => Some((1, true)),
            _ => None,
        };
        let inner = p.ast.expressions(expression).first().and_then(Value::as_node);
        let (Some((offset, safe)), Some(inner)) = (found, inner) else {
            break;
        };
        p.ast.set(node, "offset", offset);
        p.ast.set(node, "safe", safe);
        p.ast.replace(expression, inner);
    }
    Ok(bracket)
}

/// Whether `annotate_types` gives `node` an array of structs, for the nodes that say so
/// themselves.
fn is_struct_array(p: &Parser, node: NodeId) -> Res<bool> {
    let is_struct = |id: NodeId| match p.ast[id].kind {
        Kind::Struct => true,
        Kind::Cast | Kind::TryCast => p
            .ast
            .child(id, "to")
            .is_some_and(|to| p.ast.is_type(to, &[DType::STRUCT])),
        _ => false,
    };
    Ok(match p.ast[node].kind {
        Kind::Column | Kind::Literal | Kind::Anonymous | Kind::Placeholder | Kind::Parameter => {
            false
        }
        Kind::Split | Kind::GenerateSeries | Kind::GenerateDateArray => false,
        Kind::Cast | Kind::TryCast => p.ast.child(node, "to").is_some_and(|to| {
            let first = p.ast.expressions(to).first().and_then(Value::as_node);
            p.ast.is_type(to, &[DType::ARRAY])
                && first.is_some_and(|first| p.ast.is_type(first, &[DType::STRUCT]))
        }),
        Kind::Array => {
            let items = helpers::nodes(&p.ast, node, "expressions");
            if items.iter().any(|&item| is_struct(item)) {
                true
            } else if items.iter().all(|&item| p.ast.is(item, Kind::Literal)) {
                false
            } else {
                return Err(crate::not_ported(
                    "optimizer/annotate_types.py::annotate_types",
                ));
            }
        }
        _ => {
            return Err(crate::not_ported(
                "optimizer/annotate_types.py::annotate_types",
            ));
        }
    })
}

// py: parsers/bigquery.py::BigQueryParser._parse_unnest
fn parse_unnest(p: &mut Parser, with_alias: bool) -> Res {
    let Some(unnest) = p.parse_unnest_base(with_alias)? else {
        return Ok(None);
    };
    let first = p.ast.expressions(unnest).first().and_then(Value::as_node);
    // Unnesting an array of structs explodes the top level struct fields
    if let Some(first) = first
        && is_struct_array(p, first)?
    {
        p.ast.set(unnest, "explode_array", true);
    }
    Ok(Some(unnest))
}

// py: parsers/bigquery.py::BigQueryParser._parse_make_interval
fn parse_make_interval(p: &mut Parser) -> Res {
    let interval = p.ast.create(Kind::MakeInterval, []);
    for positional in ["year", "month", "day", "hour", "minute", "second"] {
        let Some(value) = p.parse_lambda(false)? else {
            break;
        };
        let key = match p.ast.is(value, Kind::Kwarg) {
            true => kwarg_key(p, Kind::MakeInterval, value)?,
            false => positional,
        };
        p.ast.set(interval, key, value);
        p.match_(TokenType::COMMA);
    }
    Ok(Some(interval))
}

/// `arg.this.name` as an argument key of `kind`.
fn kwarg_key(p: &Parser, kind: Kind, value: NodeId) -> Res<&'static str> {
    let this = p.ast.child(value, "this");
    arg_key(kind, this.map_or("", |this| p.ast.name(this)))
}

// py: parsers/bigquery.py::BigQueryParser._parse_lambda
fn parse_lambda(p: &mut Parser, alias: bool) -> Res {
    let start = p.index;
    let table = p.curr_type() == TokenType::TABLE;
    let parsed = p.parse_lambda_base(alias)?;
    // TABLE can also name a column, as in f(table + 1) or f(table IS NULL).
    if table && p.index == start + 1 && p.flags.id_var_tokens.contains(p.curr_type()) {
        p.retreat(start);
        return p.parse_table_argument();
    }
    Ok(parsed)
}

// py: parsers/bigquery.py::BigQueryParser._parse_ml
fn parse_ml(p: &mut Parser, kind: Kind, is_text: Option<bool>) -> Res {
    p.match_text_seq(&["MODEL"]);
    let this = p.parse_table(TableArgs::default())?;
    p.match_(TokenType::COMMA);
    // Some functions, like ML.FORECAST, take a STRUCT but no TABLE or SELECT argument
    let expression = match p.peek(TokenType::STRUCT) {
        true => None,
        false => p.parse_table_argument()?,
    };
    p.match_(TokenType::COMMA);
    let params = p.parse_bitwise()?;
    p.expression(
        kind,
        [
            ("this", this.into()),
            ("expression", expression.into()),
            ("params_struct", params.into()),
            ("is_text", is_text.into()),
        ],
    )
    .map(Some)
}

// py: parsers/bigquery.py::BigQueryParser._parse_generate
fn parse_generate(p: &mut Parser, kind: Kind) -> Res {
    p.match_text_seq(&["MODEL"]);
    let this = p.parse_table(TableArgs::default())?;
    p.match_(TokenType::COMMA);
    let expression = match p.curr_type() {
        TokenType::TABLE | TokenType::L_PAREN => p.parse_table_argument()?,
        _ => p.parse_bitwise()?,
    };
    let params: Value = match p.match_(TokenType::COMMA) {
        true => p.parse_bitwise()?.into(),
        false => false.into(),
    };
    p.expression(
        kind,
        [
            ("this", this.into()),
            ("expression", expression.into()),
            ("params_struct", params),
        ],
    )
    .map(Some)
}

/// `seq_get(self._tokens, self._index - 4).text.upper() == "ML"`.
fn follows_ml(p: &Parser) -> bool {
    let at = p.index - 4;
    let at = match at < 0 {
        true => at + p.tokens.len() as isize,
        false => at,
    };
    p.token(at).text.to_uppercase() == "ML"
}

// py: parsers/bigquery.py::BigQueryParser._parse_translate
fn parse_translate(p: &mut Parser) -> Res {
    if follows_ml(p) {
        return parse_ml(p, Kind::MLTranslate, None);
    }
    let args = p.parse_function_args(false)?;
    Ok(Some(from_args(p, Kind::Translate, args)))
}

// py: parsers/bigquery.py::BigQueryParser._parse_forecast
fn parse_forecast(p: &mut Parser) -> Res {
    if follows_ml(p) {
        return parse_ml(p, Kind::MLForecast, None);
    }
    // AI.FORECAST is a TVF of TABLE <table> or a query, followed by named arguments
    let this = p.parse_table_argument()?;
    if this.is_none() {
        p.raise_error("Expected table or query statement")?;
    }
    let forecast = p.expression(Kind::AIForecast, [("this", this.into())])?;
    while p.match_(TokenType::COMMA) {
        match p.parse_lambda(false)? {
            Some(value) if p.ast.is(value, Kind::Kwarg) => {
                let key = kwarg_key(p, Kind::AIForecast, value)?;
                p.ast.set(forecast, key, value);
            }
            value => {
                let got = match value {
                    Some(value) => base_sql(p, value)?,
                    None => "None".to_owned(),
                };
                let message = format!("Expected key => value syntax for AI.FORECAST, got {got}");
                p.raise_error(&message)?;
                // Python only goes on here when errors are not raised at once
                if value.is_none() {
                    break;
                }
            }
        }
    }
    Ok(Some(forecast))
}

/// `str(expression)`: the node in the base dialect.
fn base_sql(p: &Parser, id: NodeId) -> Res<String> {
    let mut ast = Ast::new();
    let root = ast.copy_from(&p.ast, id);
    let dialect = Dialect::get_or_raise("")?;
    Generator::new(dialect, GeneratorOptions::default(), ast)?.generate(root)
}

// py: parsers/bigquery.py::BigQueryParser._parse_features_at_time
fn parse_features_at_time(p: &mut Parser) -> Res {
    let this = p.parse_table_argument()?;
    let features = p.expression(Kind::FeaturesAtTime, [("this", this.into())])?;
    while p.match_(TokenType::COMMA) {
        // "num_rows => 1" sets the `num_rows` arg
        if let Some(value) = p.parse_lambda(false)? {
            let key = kwarg_key(p, Kind::FeaturesAtTime, value)?;
            p.ast.set(features, key, value);
        }
    }
    Ok(Some(features))
}

// py: parsers/bigquery.py::BigQueryParser._parse_vector_search
fn parse_vector_search(p: &mut Parser) -> Res {
    let base = p.parse_table_argument()?;
    p.match_(TokenType::COMMA);
    let column = p.parse_bitwise()?;
    let search = p.ast.create(
        Kind::VectorSearch,
        [("this", base.into()), ("column_to_search", column.into())],
    );
    while p.match_(TokenType::COMMA) {
        if matches!(p.curr_type(), TokenType::TABLE | TokenType::L_PAREN) {
            let table = p.parse_table_argument()?;
            p.ast.set(search, "query_table", table);
        } else if p.peek(TokenType::STRING) {
            let column = p.parse_string()?;
            p.ast.set(search, "query_column_to_search", column);
        } else {
            let value = p.parse_lambda(false)?;
            let Some(value) = value.filter(|&value| p.ast.is(value, Kind::Kwarg)) else {
                p.raise_error("Expected a named argument for VECTOR_SEARCH")?;
                break;
            };
            let this = p.ast.child(value, "this");
            let name = this.map_or_else(String::new, |this| p.ast.name(this).to_lowercase());
            let known = arg_key(Kind::VectorSearch, &name).ok();
            match known.filter(|key| !["this", "alias"].contains(key)) {
                _ if name == "query_value" => p.ast.set(search, "query_table", value),
                Some(key) => p.ast.set(search, key, value),
                None => p.raise_error(&format!("Unknown VECTOR_SEARCH argument: {name}"))?,
            }
        }
    }
    p.validate_expression(search, None).map(Some)
}

// py: parsers/bigquery.py::BigQueryParser._parse_export_data
fn parse_export_data(p: &mut Parser) -> Res {
    p.match_text_seq(&["DATA"]);
    let connection: Value = match p.match_text_seq(&["WITH", "CONNECTION"]) {
        true => p.parse_table_parts(false, false, false)?.into(),
        false => false.into(),
    };
    let options = p.parse_properties(false)?;
    let this: Value = match p.match_text_seq(&["AS"]) {
        true => p
            .parse_select(SelectArgs {
                nested: true,
                ..Default::default()
            })?
            .into(),
        false => false.into(),
    };
    p.expression(
        Kind::Export,
        [
            ("connection", connection),
            ("options", options.into()),
            ("this", this),
        ],
    )
    .map(Some)
}

// py: parsers/bigquery.py::BigQueryParser._parse_column_ops
fn parse_column_ops(p: &mut Parser, this: Option<NodeId>) -> Res {
    let func_index = p.index + 1;
    let this = p.parse_column_ops_base(this)?;
    let Some(dot) = this.filter(|&node| p.ast.is(node, Kind::Dot)) else {
        return Ok(this);
    };
    let called = p.ast.child(dot, "expression");
    if !called.is_some_and(|node| p.ast.is(node, Kind::Func)) {
        return Ok(this);
    }
    let prefix = p.ast.child(dot, "this");
    let kind = match prefix.map(|node| p.ast.name(node).to_uppercase()).as_deref() {
        Some("NET") => Some(Kind::NetFunc),
        Some("SAFE") => Some(Kind::SafeFunc),
        Some("AI" | "ML") => None,
        _ => return Ok(this),
    };
    // Parse a known function instead of the anonymous one of the base method
    p.retreat(func_index);
    let function = p.parse_function(false, true, true)?;
    match kind {
        Some(kind) => Ok(Some(p.ast.create(kind, [("this", function.into())]))),
        None => match function {
            Some(function) => {
                let pair = [("this", prefix.into()), ("expression", function.into())];
                p.expression(Kind::Dot, pair).map(Some)
            }
            None => Ok(this),
        },
    }
}
