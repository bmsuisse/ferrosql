//! Port of `sqlglot/parsers/tableau.py`.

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
    let distinct = parser
        .ast
        .create(Kind::Distinct, [("expressions", args.into())]);
    Ok(parser.ast.create(Kind::Count, [("this", distinct.into())]))
}

fn find_nth(parser: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let arg = |i: usize| Value::from(args.get(i).copied());
    let args = [("this", arg(0)), ("substr", arg(1)), ("occurrence", arg(2))];
    Ok(parser.ast.create(Kind::StrPosition, args))
}
