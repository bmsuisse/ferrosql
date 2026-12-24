//! Port of `sqlglot/parsers/exasol.py`.

use super::{FunctionFn, Key, ParseFn, ParserPort, RangeFn, Table};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::parser::query::TableArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_column", "_parse_statement"],
    hooks,
    parser,
    function,
    range,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.statement.parse_statement = parse_statement;
    hooks.primary.parse_column = parse_column;
}

// py: parsers/exasol.py::ExasolParser.FUNCTION_PARSERS
// py: parsers/exasol.py::ExasolParser.CONSTRAINT_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::FunctionParser, Key::Str("GROUP_CONCAT")) => |p| p.parse_group_concat(),
        (Table::FunctionParser, Key::Str("LISTAGG")) => |p| p.parse_string_agg(),
        (Table::FunctionParser, Key::Str("JSON_VALUE")) => |p| p.parse_json_value(false),
        (Table::FunctionParser, Key::Str("JSON_EXTRACT")) => parse_json_extract,
        (Table::Constraint, Key::Str("COMMENT")) => |p| {
            let this = match p.match_(TokenType::IS) {
                true => Value::from(p.parse_string()?),
                false => false.into(),
            };
            p.expression(Kind::CommentColumnConstraint, [("this", this)])
                .map(Some)
        },
        _ => return None,
    })
}

// py: parsers/exasol.py::ExasolParser.RANGE_PARSERS
fn range(token: TokenType) -> Option<RangeFn> {
    match token {
        TokenType::RLIKE => Some(|p, this| {
            let expression = p.parse_bitwise()?;
            let pairs = [
                ("this", this.into()),
                ("expression", expression.into()),
                ("full_match", true.into()),
            ];
            p.expression(Kind::RegexpLike, pairs).map(Some)
        }),
        _ => None,
    }
}

fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

/// `build_date_delta(exp_class, default_unit=unit)`.
fn delta(p: &mut Parser, args: &[NodeId], kind: Kind, unit: &str) -> NodeId {
    helpers::build_date_delta(&mut p.ast, args, kind, &[], Some(unit), false)
}

fn from_values(p: &mut Parser, kind: Kind, args: Vec<NodeId>) -> NodeId {
    let args = args.into_iter().map(Value::Node).collect();
    p.ast.from_arg_list(kind, args)
}

/// `binary_from_function(exp_class)`.
fn binary(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let pairs = [("this", arg(args, 0)), ("expression", arg(args, 1))];
    p.ast.create(kind, pairs)
}

fn sha2(p: &mut Parser, args: &[NodeId], length: &str) -> NodeId {
    let length = p.ast.number(length);
    let pairs = [("this", arg(args, 0)), ("length", length.into())];
    p.ast.create(Kind::SHA2, pairs)
}

// py: parsers/exasol.py::_build_zeroifnull
// py: parsers/exasol.py::_build_nullifzero
fn zero_or_null(p: &mut Parser, args: &[NodeId], zero_if_null: bool) -> NodeId {
    let other = args.first().map(|&this| p.ast.copy(this));
    let zero = p.ast.number("0");
    let null = p.ast.create(Kind::Null, []);
    let (kind, right, then) = match zero_if_null {
        true => (Kind::Is, null, zero),
        false => (Kind::EQ, zero, null),
    };
    let pairs = [("this", arg(args, 0)), ("expression", right.into())];
    let condition = p.ast.create(kind, pairs);
    let pairs = [
        ("this", condition.into()),
        ("true", then.into()),
        ("false", other.into()),
    ];
    p.ast.create(Kind::If, pairs)
}

// py: parsers/exasol.py::ExasolParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ADD_DAYS" => |p, a| Ok(delta(p, &a, Kind::DateAdd, "DAY")),
        "ADD_WEEKS" => |p, a| Ok(delta(p, &a, Kind::DateAdd, "WEEK")),
        "ADD_MONTHS" => |p, a| Ok(delta(p, &a, Kind::DateAdd, "MONTH")),
        "ADD_YEARS" => |p, a| Ok(delta(p, &a, Kind::DateAdd, "YEAR")),
        "ADD_HOURS" => |p, a| Ok(delta(p, &a, Kind::DateAdd, "HOUR")),
        "ADD_MINUTES" => |p, a| Ok(delta(p, &a, Kind::DateAdd, "MINUTE")),
        "ADD_SECONDS" => |p, a| Ok(delta(p, &a, Kind::DateAdd, "SECOND")),
        "DAYS_BETWEEN" => |p, a| Ok(delta(p, &a, Kind::DateDiff, "DAY")),
        "WEEKS_BETWEEN" => |p, a| Ok(delta(p, &a, Kind::DateDiff, "WEEK")),
        "MONTHS_BETWEEN" => |p, a| Ok(delta(p, &a, Kind::DateDiff, "MONTH")),
        "YEARS_BETWEEN" => |p, a| Ok(delta(p, &a, Kind::DateDiff, "YEAR")),
        "HOURS_BETWEEN" => |p, a| Ok(delta(p, &a, Kind::DateDiff, "HOUR")),
        "MINUTES_BETWEEN" => |p, a| Ok(delta(p, &a, Kind::DateDiff, "MINUTE")),
        "SECONDS_BETWEEN" => |p, a| Ok(delta(p, &a, Kind::DateDiff, "SECOND")),
        "APPROXIMATE_COUNT_DISTINCT" => |p, a| Ok(from_values(p, Kind::ApproxDistinct, a)),
        "BIT_AND" => |p, a| Ok(binary(p, Kind::BitwiseAnd, &a)),
        "BIT_OR" => |p, a| Ok(binary(p, Kind::BitwiseOr, &a)),
        "BIT_XOR" => |p, a| Ok(binary(p, Kind::BitwiseXor, &a)),
        "BIT_NOT" => |p, a| Ok(p.ast.create(Kind::BitwiseNot, [("this", arg(&a, 0))])),
        "BIT_LSHIFT" => |p, a| Ok(binary(p, Kind::BitwiseLeftShift, &a)),
        "BIT_RSHIFT" => |p, a| Ok(binary(p, Kind::BitwiseRightShift, &a)),
        "CONVERT_TZ" => |p, a| {
            let pairs = [
                ("source_tz", arg(&a, 1)),
                ("target_tz", arg(&a, 2)),
                ("timestamp", arg(&a, 0)),
                ("options", arg(&a, 3)),
            ];
            Ok(p.ast.create(Kind::ConvertTimezone, pairs))
        },
        "CURDATE" => |p, a| Ok(from_values(p, Kind::CurrentDate, a)),
        "DATE_TRUNC" => |p, a| {
            let pairs = [("this", arg(&a, 1)), ("unit", arg(&a, 0))];
            Ok(p.ast.create(Kind::TimestampTrunc, pairs))
        },
        "DIV" => |p, a| Ok(binary(p, Kind::IntDiv, &a)),
        "EVERY" => |p, a| Ok(p.ast.create(Kind::All, [("this", arg(&a, 0))])),
        "EDIT_DISTANCE" => |p, a| Ok(from_values(p, Kind::Levenshtein, a)),
        "FROM_POSIX_TIME" => |p, a| Ok(from_values(p, Kind::UnixToTime, a)),
        "HASH_SHA" | "HASH_SHA1" => |p, a| Ok(from_values(p, Kind::SHA, a)),
        "HASH_MD5" => |p, a| Ok(from_values(p, Kind::MD5, a)),
        "HASHTYPE_MD5" => |p, a| Ok(from_values(p, Kind::MD5Digest, a)),
        "HASH_SHA256" => |p, a| Ok(sha2(p, &a, "256")),
        "HASH_SHA512" => |p, a| Ok(sha2(p, &a, "512")),
        "NOW" => |p, a| Ok(from_values(p, Kind::CurrentTimestamp, a)),
        "NULLIFZERO" => |p, a| Ok(zero_or_null(p, &a, false)),
        "ZEROIFNULL" => |p, a| Ok(zero_or_null(p, &a, true)),
        "REGEXP_LIKE" => |p, a| {
            let pairs = [
                ("this", arg(&a, 0)),
                ("expression", arg(&a, 1)),
                ("flag", arg(&a, 2)),
                ("full_match", true.into()),
            ];
            Ok(p.ast.create(Kind::RegexpLike, pairs))
        },
        "REGEXP_SUBSTR" => |p, a| Ok(from_values(p, Kind::RegexpExtract, a)),
        "REGEXP_REPLACE" => |p, a| {
            let pairs = [
                ("this", arg(&a, 0)),
                ("expression", arg(&a, 1)),
                ("replacement", arg(&a, 2)),
                ("position", arg(&a, 3)),
                ("occurrence", arg(&a, 4)),
            ];
            Ok(p.ast.create(Kind::RegexpReplace, pairs))
        },
        "TRUNC" | "TRUNCATE" => |p, a| {
            Ok(helpers::build_formatted_trunc(
                &mut p.ast, &a, &p.dialect,
            )?)
        },
        "TO_CHAR" => |p, a| {
            Ok(helpers::build_timetostr_or_tochar(
                &mut p.ast, &a, &p.dialect,
            )?)
        },
        "TO_DATE" => |p, a| {
            let kind = Kind::TsOrDsToDate;
            Ok(helpers::build_formatted_time(
                &mut p.ast, &a, kind, &p.dialect, None,
            ))
        },
        "USER" => |p, a| Ok(from_values(p, Kind::CurrentUser, a)),
        "VAR_POP" => |p, a| Ok(from_values(p, Kind::VariancePop, a)),
        _ => return None,
    })
}

// py: parsers/exasol.py::ExasolParser._parse_statement
fn parse_statement(p: &mut Parser) -> Res {
    // https://docs.exasol.com/db/latest/sql/open_schema.htm
    if p.match_text_seq(&["OPEN", "SCHEMA"]) {
        let this = p.parse_table(TableArgs::default())?;
        return p.expression(Kind::Use, [("this", this.into())]).map(Some);
    }
    p.parse_statement_base()
}

// py: parsers/exasol.py::ExasolParser._parse_column
fn parse_column(p: &mut Parser) -> Res {
    let column = p.parse_column_base()?;
    if let Some(node) = column
        && p.ast.is(node, Kind::Column)
        && let Some(table) = p.ast.child(node, "table")
        && p.ast.is(table, Kind::Identifier)
        && p.ast.name(table).eq_ignore_ascii_case("LOCAL")
        && !p.ast.get(table, "quoted").truthy()
    {
        p.ast.set(node, "table", Value::None);
    }
    Ok(column)
}

// py: parsers/exasol.py::ExasolParser._parse_json_extract
fn parse_json_extract(p: &mut Parser) -> Res {
    let args = p.parse_expressions()?;
    p.match_r_paren(None)?;
    let node = p
        .ast
        .create(Kind::JSONExtract, [("expressions", args.into())]);
    if p.match_text_seq(&["EMITS"]) {
        let emits = p.parse_schema(None)?;
        p.ast.set(node, "emits", emits);
    }
    Ok(Some(node))
}
