use super::arg;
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
        (Table::FunctionParser, Key::Str("JSON_VALUE")) => |p| p.parse_json_value(true),
        (Table::FunctionParser, Key::Str("JSON_EXTRACT")) => parse_json_extract,
        (Table::Constraint, Key::Str("COMMENT")) => |p| {
            let this = match p.match_(TokenType::IS) {
                true => Value::from(p.parse_string()?),
                false => false.into(),
            };
            node!(p, Kind::CommentColumnConstraint, this).map(Some)
        },
        _ => return None,
    })
}

// py: parsers/exasol.py::ExasolParser.RANGE_PARSERS
fn range(token: TokenType) -> Option<RangeFn> {
    match token {
        TokenType::RLIKE => Some(|p, this| {
            let expression = p.parse_bitwise()?;
            node!(p, Kind::RegexpLike, this, expression, full_match = true).map(Some)
        }),
        _ => None,
    }
}

fn delta(p: &mut Parser, args: &[NodeId], kind: Kind, unit: &str) -> NodeId {
    helpers::build_date_delta(&mut p.ast, args, kind, &[], Some(unit), false)
}

/// `binary_from_function(exp_class)`.
fn binary(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    make!(p.ast, kind, this = arg(args, 0), expression = arg(args, 1))
}

fn sha2(p: &mut Parser, args: &[NodeId], length: &str) -> NodeId {
    let length = p.ast.number(length);
    make!(p.ast, Kind::SHA2, this = arg(args, 0), length)
}

// py: parsers/exasol.py::_build_zeroifnull
// py: parsers/exasol.py::_build_nullifzero
fn zero_or_null(p: &mut Parser, args: &[NodeId], zero_if_null: bool) -> NodeId {
    let other = args.first().map(|&this| p.ast.copy(this));
    let zero = p.ast.number("0");
    let null = make!(p.ast, Kind::Null);
    let (kind, right, then) = match zero_if_null {
        true => (Kind::Is, null, zero),
        false => (Kind::EQ, zero, null),
    };
    let condition = make!(p.ast, kind, this = arg(args, 0), expression = right);
    make!(
        p.ast,
        Kind::If,
        this = condition,
        true = then,
        false = other
    )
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
        "BIT_AND" => |p, a| Ok(binary(p, Kind::BitwiseAnd, &a)),
        "BIT_OR" => |p, a| Ok(binary(p, Kind::BitwiseOr, &a)),
        "BIT_XOR" => |p, a| Ok(binary(p, Kind::BitwiseXor, &a)),
        "BIT_NOT" => |p, a| Ok(make!(p.ast, Kind::BitwiseNot, this = arg(&a, 0))),
        "BIT_LSHIFT" => |p, a| Ok(binary(p, Kind::BitwiseLeftShift, &a)),
        "BIT_RSHIFT" => |p, a| Ok(binary(p, Kind::BitwiseRightShift, &a)),
        "CONVERT_TZ" => |p, a| {
            Ok(make!(
                p.ast,
                Kind::ConvertTimezone,
                source_tz = arg(&a, 1),
                target_tz = arg(&a, 2),
                timestamp = arg(&a, 0),
                options = arg(&a, 3)
            ))
        },
        "DATE_TRUNC" => |p, a| {
            Ok(make!(
                p.ast,
                Kind::TimestampTrunc,
                this = arg(&a, 1),
                unit = arg(&a, 0)
            ))
        },
        "DIV" => |p, a| Ok(binary(p, Kind::IntDiv, &a)),
        "EVERY" => |p, a| Ok(make!(p.ast, Kind::All, this = arg(&a, 0))),
        "HASH_SHA256" => |p, a| Ok(sha2(p, &a, "256")),
        "HASH_SHA512" => |p, a| Ok(sha2(p, &a, "512")),
        "NULLIFZERO" => |p, a| Ok(zero_or_null(p, &a, false)),
        "ZEROIFNULL" => |p, a| Ok(zero_or_null(p, &a, true)),
        "REGEXP_LIKE" => |p, a| {
            Ok(make!(
                p.ast,
                Kind::RegexpLike,
                this = arg(&a, 0),
                expression = arg(&a, 1),
                flag = arg(&a, 2),
                full_match = true
            ))
        },
        "REGEXP_REPLACE" => |p, a| {
            Ok(make!(
                p.ast,
                Kind::RegexpReplace,
                this = arg(&a, 0),
                expression = arg(&a, 1),
                replacement = arg(&a, 2),
                position = arg(&a, 3),
                occurrence = arg(&a, 4)
            ))
        },
        "TRUNC" | "TRUNCATE" => |p, a| helpers::build_formatted_trunc(&mut p.ast, &a, &p.dialect),
        "TO_CHAR" => |p, a| helpers::build_timetostr_or_tochar(&mut p.ast, &a, &p.dialect),
        "TO_DATE" => |p, a| {
            let kind = Kind::TsOrDsToDate;
            Ok(helpers::build_formatted_time(
                &mut p.ast, &a, kind, &p.dialect, None,
            ))
        },
        _ => return None,
    })
}

// py: parsers/exasol.py::ExasolParser._parse_statement
fn parse_statement(p: &mut Parser) -> Res {
    // https://docs.exasol.com/db/latest/sql/open_schema.htm
    if p.match_text_seq(&["OPEN", "SCHEMA"]) {
        let this = p.parse_table(TableArgs::default())?;
        return node!(p, Kind::Use, this).map(Some);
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
    let node = make!(p.ast, Kind::JSONExtract, expressions = args);
    if p.match_text_seq(&["EMITS"]) {
        let emits = p.parse_schema(None)?;
        p.ast.set(node, "emits", emits);
    }
    Ok(Some(node))
}
