use super::{FunctionFn, ParserPort};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::helpers::build_formatted_time;
use crate::parser::{Parser, Res};

pub const PORT: ParserPort = ParserPort {
    function,
    ..ParserPort::NONE
};

fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ILIKE" => build_ilike,
        "TO_CHAR" => |p, args| {
            Ok(build_formatted_time(
                &mut p.ast,
                &args,
                Kind::TimeToStr,
                &p.dialect,
                None,
            ))
        },
        _ => return None,
    })
}

fn build_ilike(parser: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let arg = |i: usize| Value::from(args.get(i).copied());
    let pairs = [("this", arg(0)), ("expression", arg(1))];
    let ilike = parser.ast.create(Kind::ILike, pairs);
    Ok(match args.get(2) {
        Some(&escape) => {
            let pairs = [("this", ilike.into()), ("expression", escape.into())];
            parser.ast.create(Kind::Escape, pairs)
        }
        None => ilike,
    })
}
