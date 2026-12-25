//! Port of `sqlglot/parsers/presto.py`.

use super::arg;
use super::hive::{of_first};
use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{Dialect, helpers};
use crate::parser::{Parser, ParserHooks, Res};
use crate::time::format_time;
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_interval_span"],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.expr.parse_interval_span = parse_interval_span;
}

// py: parsers/presto.py::PrestoParser.STATEMENT_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    match (table, key) {
        (Table::Statement, Key::Token(TokenType::SHOW)) => Some(parse_show),
        _ => None,
    }
}

/// `binary_from_function(kind)`.
// py: dialects/dialect.py::binary_from_function
fn binary(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let pair = [("this", arg(args, 0)), ("expression", arg(args, 1))];
    p.ast.create(kind, pair)
}

/// The node of `kind` whose arguments are the positional `args`, in the order of `names`.
fn positional(p: &mut Parser, kind: Kind, names: &[&'static str], args: &[NodeId]) -> NodeId {
    let node = p.ast.create(kind, []);
    for (at, name) in names.iter().enumerate() {
        p.ast.set(node, name, arg(args, at));
    }
    node
}

fn charset(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let node = of_first(p, kind, args);
    if kind == Kind::Decode {
        p.ast.set(node, "replace", arg(args, 1));
    }
    let utf8 = p.ast.string("utf-8");
    p.ast.set(node, "charset", utf8);
    node
}

fn sha2(p: &mut Parser, args: &[NodeId], length: &str) -> NodeId {
    let node = of_first(p, Kind::SHA2Digest, args);
    let length = p.ast.number(length);
    p.ast.set(node, "length", length);
    node
}

fn formatted(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    helpers::build_formatted_time(&mut p.ast, args, kind, &p.dialect, None)
}

fn regexp(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    helpers::build_regexp_extract(&mut p.ast, args, kind, &p.dialect)
}

// py: parsers/presto.py::PrestoParser.FUNCTIONS
pub(super) fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "APPROX_PERCENTILE" => |p, args| Ok(build_approx_percentile(p, args)),
        "ARRAY_SORT" => |p, args| Ok(array_sort_nulls_last(p, &args)),
        "AT_TIMEZONE" => |p, args| {
            let node = positional(p, Kind::AtTimeZone, &["this", "zone"], &args);
            p.ast.set(node, "session_zone", true);
            Ok(node)
        },
        "BITWISE_AND" => |p, args| Ok(binary(p, Kind::BitwiseAnd, &args)),
        "BITWISE_NOT" => |p, args| Ok(of_first(p, Kind::BitwiseNot, &args)),
        "BITWISE_OR" => |p, args| Ok(binary(p, Kind::BitwiseOr, &args)),
        "BITWISE_XOR" => |p, args| Ok(binary(p, Kind::BitwiseXor, &args)),
        "DATE_ADD" => |p, args| Ok(date_call(p, Kind::DateAdd, &args)),
        "DATE_DIFF" => |p, args| Ok(date_call(p, Kind::DateDiff, &args)),
        "DATE_FORMAT" => |p, args| Ok(formatted(p, &args, Kind::TimeToStr)),
        "DATE_PARSE" => |p, args| Ok(formatted(p, &args, Kind::StrToTime)),
        "DATE_TRUNC" => |p, args| Ok(build_date_trunc(p, &args)),
        "ELEMENT_AT" => |p, args| {
            let index = args.get(1).copied();
            let index = index.map_or(Value::List(vec![Value::None]), |i| vec![i].into());
            let parts = [
                ("this", arg(&args, 0)),
                ("expressions", index),
                ("source_offset", Value::Int(1)),
                ("safe", true.into()),
            ];
            Ok(p.ast.create(Kind::Bracket, parts))
        },
        "FORMAT_DATETIME" => build_format_datetime,
        "FROM_UNIXTIME" => |p, args| Ok(build_from_unixtime(p, args)),
        "FROM_UTF8" => |p, args| Ok(charset(p, Kind::Decode, &args)),
        "JSON_FORMAT" => |p, args| {
            let node = positional(p, Kind::JSONFormat, &["this", "options"], &args);
            p.ast.set(node, "is_json", true);
            Ok(node)
        },
        "REGEXP_EXTRACT" => |p, args| Ok(regexp(p, &args, Kind::RegexpExtract)),
        "REGEXP_EXTRACT_ALL" => |p, args| Ok(regexp(p, &args, Kind::RegexpExtractAll)),
        "REGEXP_REPLACE" => |p, args| {
            let replacement = match args.get(2) {
                Some(&replacement) => replacement,
                None => p.ast.string(""),
            };
            let names = ["this", "expression"];
            let node = positional(p, Kind::RegexpReplace, &names, &args);
            p.ast.set(node, "replacement", replacement);
            Ok(node)
        },
        "REPLACE" => |p, args| {
            Ok(helpers::build_replace_with_optional_replacement(
                &mut p.ast, &args,
            ))
        },
        "STRPOS" => |p, args| {
            let names = ["this", "substr", "occurrence"];
            Ok(positional(p, Kind::StrPosition, &names, &args))
        },
        "SLICE" => |p, args| {
            let names = ["this", "start", "end"];
            let node = positional(p, Kind::ArraySlice, &names, &args);
            p.ast.set(node, "is_length", true);
            Ok(node)
        },
        "TO_CHAR" => build_to_char,
        "TO_UTF8" => |p, args| Ok(charset(p, Kind::Encode, &args)),
        "SHA256" => |p, args| Ok(sha2(p, &args, "256")),
        "SHA512" => |p, args| Ok(sha2(p, &args, "512")),
        "WITH_TIMEZONE" => |p, args| {
            let node = positional(p, Kind::Timestamp, &["this", "zone"], &args);
            p.ast.set(node, "with_tz", true);
            Ok(node)
        },
        _ => return None,
    })
}

/// `DATE_ADD(unit, value, this)` and `DATE_DIFF(unit, start, this)`.
fn date_call(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let parts = [
        ("this", arg(args, 2)),
        ("expression", arg(args, 1)),
        ("unit", arg(args, 0)),
    ];
    p.ast.create(kind, parts)
}

fn from_args(p: &mut Parser, kind: Kind, args: Vec<NodeId>) -> NodeId {
    let args = args.into_iter().map(Value::Node).collect();
    p.ast.from_arg_list(kind, args)
}

// py: parser.py::build_array_sort_nulls_last
fn array_sort_nulls_last(p: &mut Parser, args: &[NodeId]) -> NodeId {
    let nulls_first = match args.get(1) {
        Some(_) => None,
        None => Some(
            p.ast
                .create(Kind::Boolean, [("this", false.into())]),
        ),
    };
    let node = positional(p, Kind::ArraySort, &["this", "expression"], args);
    p.ast.set(node, "nulls_first", Value::from(nulls_first));
    node
}

// py: parsers/presto.py::_build_approx_percentile
pub(super) fn build_approx_percentile(p: &mut Parser, args: Vec<NodeId>) -> NodeId {
    let names: &[&'static str] = match args.len() {
        4 => &["this", "weight", "quantile", "accuracy"],
        3 => &["this", "quantile", "accuracy"],
        _ => return from_args(p, Kind::ApproxQuantile, args),
    };
    positional(p, Kind::ApproxQuantile, names, &args)
}

// py: parsers/presto.py::_build_date_trunc
fn build_date_trunc(p: &mut Parser, args: &[NodeId]) -> NodeId {
    // Presto/Trino DATE_TRUNC returns the type of its input
    let trunc = helpers::date_trunc_to_time(&mut p.ast, args);
    p.ast.set(trunc, "input_type_preserved", true);
    trunc
}

// py: parsers/presto.py::_build_from_unixtime
fn build_from_unixtime(p: &mut Parser, args: Vec<NodeId>) -> NodeId {
    let names: &[&'static str] = match args.len() {
        3 => &["this", "hours", "minutes"],
        2 => &["this", "zone"],
        _ => return from_args(p, Kind::UnixToTime, args),
    };
    positional(p, Kind::UnixToTime, names, &args)
}

/// Whether every `JODA_FIELD_RE` match of `format` has a mapping.
// py: parsers/presto.py::JODA_FIELD_RE
fn all_mapped(format: &str, mapping: &[(&str, &str)]) -> bool {
    let mut rest = format;
    while let Some(first) = rest.chars().next() {
        let length = if rest.starts_with("ss.SSS") {
            6
        } else if first.is_ascii_alphabetic() {
            rest.len() - rest.trim_start_matches(first).len()
        } else {
            rest = &rest[first.len_utf8()..];
            continue;
        };
        if !mapping.iter().any(|(field, _)| *field == &rest[..length]) {
            return false;
        }
        rest = &rest[length..];
    }
    true
}

// py: parsers/presto.py::_build_format_datetime
fn build_format_datetime(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let mapping = Dialect::get_or_raise("presto")?.joda_time_mapping;
    let mapping = mapping.unwrap_or_default();
    // Formats with quoted text, a literal % or a field without a mapping are left as is
    let format = match args[..] {
        [_, format] if p.ast.is_string(format) => p.ast.name(format).to_owned(),
        _ => String::new(),
    };
    if format.is_empty()
        || format.contains('\'')
        || format.contains('%')
        || !all_mapped(&format, mapping)
    {
        let parts = [
            ("this", "FORMAT_DATETIME".into()),
            ("expressions", args.into()),
        ];
        return Ok(p.ast.create(Kind::Anonymous, parts));
    }
    let mapping = mapping
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let converted = format_time(&format, &mapping, None).unwrap_or_default();
    let converted = p.ast.string(&converted);
    let parts = [
        ("this", arg(&args, 0)),
        ("format", converted.into()),
        ("joda", true.into()),
    ];
    Ok(p.ast.create(Kind::TimeToStr, parts))
}

// py: parsers/presto.py::_build_to_char
fn build_to_char(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    if let Some(&format) = args.get(1)
        && p.ast.is(format, Kind::Literal)
    {
        // We uppercase this to match Teradata's format mapping keys
        let upper = p.ast.name(format).to_uppercase();
        p.ast.set(format, "this", upper);
    }
    // "teradata" on purpose: the time formats are different in Presto
    let teradata = Dialect::get_or_raise("teradata")?;
    Ok(helpers::build_formatted_time(
        &mut p.ast,
        &args,
        Kind::TimeToStr,
        &teradata,
        None,
    ))
}

// py: parsers/presto.py::PrestoParser.SHOW_NAME_PARTS
const SHOW_NAME_PARTS: [(&str, usize); 5] = [
    ("CATALOGS", 0),
    ("SCHEMAS", 1),
    ("TABLES", 2),
    ("COLUMNS", 3),
    ("STATS", 3),
];

// py: parsers/presto.py::PrestoParser._parse_show
fn parse_show(p: &mut Parser) -> Res {
    let start = p.prev().clone();
    let names = SHOW_NAME_PARTS.map(|(name, _)| name);
    if p.match_texts(&names) {
        let this = p.prev_upper();
        if let Some(show) = parse_show_presto(p, &this)?
            && !p.has_curr()
        {
            return Ok(Some(show));
        }
    }
    // `include_trailing_comments`: they lie between the last token and the statement delimiter
    let command = p.parse_as_command(&start)?;
    let last = p.prev();
    if !last.comments.is_empty() && last.start != start.start {
        let tail: String = p.sql.chars().skip(last.end + 1).collect();
        let tail = &tail[..delimiter(&tail)];
        let expression = format!("{}{tail}", p.ast.text(command, "expression"));
        p.ast.set(command, "expression", expression);
    }
    Ok(Some(command))
}

/// Where the first semicolon outside comments is, in text holding only comments and space.
fn delimiter(text: &str) -> usize {
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        at += if c == ';' {
            break;
        } else if rest.starts_with("--") {
            rest.find('\n').unwrap_or(rest.len())
        } else if let Some(comment) = rest.strip_prefix("/*") {
            comment.find("*/").map_or(rest.len(), |end| end + 4)
        } else {
            c.len_utf8()
        };
    }
    at
}

// py: parsers/presto.py::PrestoParser._parse_show_presto
fn parse_show_presto(p: &mut Parser, this: &str) -> Res {
    let show = p.expression(Kind::Show, [("this", this.into())])?;
    let max_parts = SHOW_NAME_PARTS
        .iter()
        .find(|(name, _)| *name == this)
        .map_or(0, |(_, parts)| *parts);
    let stats = this == "STATS";
    if stats && !p.match_expr(TokenType::FOR, Some(show)) {
        return Ok(None);
    }

    let from = |p: &mut Parser| p.match_(TokenType::FROM) || p.match_(TokenType::IN);
    if stats || (max_parts > 0 && from(p)) {
        p.add_comments(Some(show));
        // `catalog, db, name`, the last part read first
        let mut names = Vec::new();
        loop {
            if names.len() == max_parts {
                return Ok(None);
            }
            let excluded = p.flags.text_match_excluded_tokens;
            let any_token = !excluded.contains(p.curr_type());
            let Some(part) = p.parse_id_var(any_token, None)? else {
                return Ok(None);
            };
            names.push(part);
            if !p.match_expr(TokenType::DOT, Some(part)) {
                break;
            }
        }
        let mut parts = names.into_iter().rev();
        let table = [
            ("this", parts.next().into()),
            ("db", parts.next().into()),
            ("catalog", parts.next().into()),
        ];
        let table = p.expression(Kind::Table, table)?;
        p.ast
            .set(show, if stats { "target" } else { "from_" }, table);
    } else if this == "COLUMNS" {
        return Ok(None);
    }

    if !stats && p.match_expr(TokenType::LIKE, Some(show)) {
        let Some(mut like) = p.parse_string()? else {
            return Ok(None);
        };
        if p.match_expr(TokenType::ESCAPE, Some(like)) {
            let Some(escape) = p.parse_string()? else {
                return Ok(None);
            };
            let pair = [("this", like.into()), ("expression", escape.into())];
            like = p.expression(Kind::Escape, pair)?;
        }
        p.ast.set(show, "like", like);
    }
    Ok(Some(show))
}

/// A plain signed decimal, e.g. 6, -1.5 or +.5.
// py: parsers/presto.py::INTERVAL_DECIMAL_RE
fn is_interval_decimal(text: &str) -> bool {
    let text = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (int, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    digits(int) && digits(fraction) && !(int.is_empty() && fraction.is_empty())
}

// py: parsers/presto.py::PrestoParser._parse_interval_span
fn parse_interval_span(p: &mut Parser, this: NodeId, parse_function_unit: bool) -> Res {
    let result = p.parse_interval_span_base(this, parse_function_unit)?;
    let Some(interval) = result else {
        return Ok(result);
    };
    let spans = p
        .ast
        .child(interval, "unit")
        .is_some_and(|unit| p.ast.is(unit, Kind::IntervalSpan));
    if let Some(amount) = p.ast.child(interval, "this")
        && p.ast.is(amount, Kind::Neg)
        && !spans
        && let Some(literal) = p.ast.child(amount, "this")
        && p.ast.is_string(literal)
        && is_interval_decimal(p.ast.name(literal))
    {
        // Presto and Trino apply a sign before a quoted amount to the number, so fold it in.
        // MySQL negates the number itself, which rounds differently.
        let value = p.ast.name(literal).trim_start_matches('+');
        let folded = match value.strip_prefix('-') {
            Some(positive) => positive.to_owned(),
            None => format!("-{value}"),
        };
        p.ast.set(literal, "this", folded);
        let comments = p.ast.pop_comments(amount);
        if !comments.is_empty() {
            p.ast.add_comments(literal, &comments, true);
        }
        p.ast.set(interval, "this", literal);
    }
    Ok(result)
}
