//! Port of `sqlglot/parsers/dremio.py`.

use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers::{build_date_delta, build_formatted_time, build_timetostr_or_tochar};
use crate::errors::SqlglotError;
use crate::parser::{Parser, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    parser,
    function,
    ..ParserPort::NONE
};

// py: parsers/dremio.py::DremioParser.NO_PAREN_FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    match (table, key) {
        (Table::NoParenFunction, Key::Str("CURRENT_DATE_UTC")) => Some(parse_current_date_utc),
        _ => None,
    }
}

// py: parsers/dremio.py::DremioParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "DATETYPE" => datetype_handler,
        "DATE_ADD" => |p, args| Ok(date_delta_with_cast_interval(p, &args, Kind::DateAdd)),
        "DATE_SUB" => |p, args| Ok(date_delta_with_cast_interval(p, &args, Kind::DateSub)),
        "DATE_FORMAT" => |p, args| Ok(formatted_time(p, &args, Kind::TimeToStr)),
        "TO_DATE" => |p, args| Ok(formatted_time(p, &args, Kind::TsOrDsToDate)),
        "REGEXP_SPLIT" => |p, args| {
            let arg = |i: usize| Value::from(args.get(i).copied());
            let pairs = [
                ("this", arg(0)),
                ("expression", arg(1)),
                ("mode", arg(2)),
                ("limit", arg(3)),
            ];
            Ok(p.ast.create(Kind::RegexpSplit, pairs))
        },
        "TO_CHAR" => to_char_is_numeric_handler,
        _ => return None,
    })
}

fn formatted_time(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    build_formatted_time(&mut p.ast, args, kind, &p.dialect, None)
}

// py: parsers/dremio.py::to_char_is_numeric_handler
fn to_char_is_numeric_handler(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let expression = build_timetostr_or_tochar(&mut p.ast, &args, &p.dialect)?;
    if let Some(&format) = args.get(1)
        && p.ast.is(expression, Kind::ToChar)
        && p.ast.is_string(format)
        && p.ast.name(format).contains('#')
    {
        p.ast.set(expression, "is_numeric", true);
    }
    Ok(expression)
}

// py: parsers/dremio.py::build_date_delta_with_cast_interval
fn date_delta_with_cast_interval(p: &mut Parser, args: &[NodeId], kind: Kind) -> NodeId {
    let [date, interval] = *args else {
        return build_date_delta(&mut p.ast, args, kind, &[], Some("DAY"), false);
    };
    if p.ast.is(interval, Kind::Cast)
        && let Some(to) = p.ast.child(interval, "to")
        && p.ast.is(to, Kind::DataType)
        && let Some(span) = p.ast.this(to).as_node()
        && p.ast.is(span, Kind::Interval)
    {
        let pairs = [
            ("this", date.into()),
            ("expression", p.ast.this(interval).clone()),
            ("unit", p.ast.get(span, "unit").clone()),
        ];
        return p.ast.create(kind, pairs);
    }
    let pairs = [("this", date.into()), ("expression", interval.into())];
    p.ast.create(kind, pairs)
}

// py: parsers/dremio.py::datetype_handler
fn datetype_handler(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let [year, month, day] = *args else {
        let message = match args.len() {
            found @ ..3 => format!("not enough values to unpack (expected 3, got {found})"),
            _ => "too many values to unpack (expected 3)".to_owned(),
        };
        return Err(SqlglotError::Value(message));
    };
    let number = |id: NodeId| match p.ast.is(id, Kind::Literal) && p.ast.is_int(id) {
        true => p.ast.text(id, "this").parse::<i128>().ok(),
        false => None,
    };
    if let (Some(year), Some(month), Some(day)) = (number(year), number(month), number(day)) {
        let date = p.ast.string(&format!("{year:04}-{month:02}-{day:02}"));
        return Ok(p.ast.create(Kind::Date, [("this", date.into())]));
    }
    let first = p.ast.string("-");
    let second = p.ast.string("-");
    let parts = vec![year, first, month, second, day];
    let coalesce = p.dialect.data.flags.concat_coalesce;
    let pairs = [
        ("expressions", parts.into()),
        ("coalesce", Value::Bool(coalesce)),
    ];
    let concat = p.ast.create(Kind::Concat, pairs);
    let to = p.ast.data_type(DType::DATE);
    let pairs = [("this", concat.into()), ("to", to.into())];
    Ok(p.ast.create(Kind::Cast, pairs))
}

// py: parsers/dremio.py::DremioParser._parse_current_date_utc
fn parse_current_date_utc(p: &mut Parser) -> Res {
    if p.match_(TokenType::L_PAREN) {
        p.match_r_paren(None)?;
    }
    let now = p.ast.create(Kind::CurrentTimestamp, []);
    let zone = p.ast.string("UTC");
    let pairs = [("this", now.into()), ("zone", zone.into())];
    let at = p.ast.create(Kind::AtTimeZone, pairs);
    let to = p.ast.data_type(DType::DATE);
    let pairs = [("this", at.into()), ("to", to.into())];
    Ok(Some(p.ast.create(Kind::Cast, pairs)))
}
