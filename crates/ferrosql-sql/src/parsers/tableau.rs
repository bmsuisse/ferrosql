use super::{FunctionFn, ParserPort};
use crate::ast::{Kind, NodeId, Value};
use crate::parser::{Parser, Res};

pub const PORT: ParserPort = ParserPort {
    function,
    ..ParserPort::NONE
};

// py: parsers/tableau.py::TableauParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "COUNTD" => countd,
        "FINDNTH" => find_nth,
        _ => return None,
    })
}

fn countd(parser: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let distinct = make!(parser.ast, Kind::Distinct, expressions = args);
    Ok(make!(parser.ast, Kind::Count, this = distinct))
}

fn find_nth(parser: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let arg = |i: usize| Value::from(args.get(i).copied());
    Ok(make!(
        parser.ast,
        Kind::StrPosition,
        this = arg(0),
        substr = arg(1),
        occurrence = arg(2)
    ))
}
