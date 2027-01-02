use super::arg;
use super::hive::build_named_struct;
use super::{FunctionFn, ParserPort};
use crate::ast::{Kind, NodeId};
use crate::parser::Parser;

pub const PORT: ParserPort = ParserPort {
    function,
    ..ParserPort::NONE
};

fn unix_to_time(p: &mut Parser, args: &[NodeId], scale: &str) -> NodeId {
    let scale = p.ast.number(scale);
    make!(p.ast, Kind::UnixToTime, this = arg(args, 0), scale)
}

fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "INSTR" => |p, args| {
            Ok(make!(
                p.ast,
                Kind::StrPosition,
                this = arg(&args, 0),
                substr = arg(&args, 1)
            ))
        },
        "LIST_PREPEND" => positional!(ArrayPrepend, ["this": 1, "expression": 0], []),
        "MAKE_ARRAY" => |p, args| Ok(make!(p.ast, Kind::Array, expressions = args)),
        "NAMED_STRUCT" => build_named_struct,
        "SHA256" => |p, args| {
            let length = p.ast.number("256");
            Ok(make!(p.ast, Kind::SHA2Digest, this = arg(&args, 0), length))
        },
        "TO_TIMESTAMP_SECONDS" => |p, args| Ok(unix_to_time(p, &args, "0")),
        "TO_TIMESTAMP_MILLIS" => |p, args| Ok(unix_to_time(p, &args, "3")),
        "TO_TIMESTAMP_MICROS" => |p, args| Ok(unix_to_time(p, &args, "6")),
        "TO_TIMESTAMP_NANOS" => |p, args| Ok(unix_to_time(p, &args, "9")),
        _ => return None,
    })
}
