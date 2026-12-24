//! Port of `sqlglot/parsers/materialize.py`.

use super::ParserPort;
use crate::parser::{Parser, ParserHooks, Res};

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_lambda_arg"],
    hooks,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.functions.parse_lambda_arg = parse_lambda_arg;
}

// py: parsers/materialize.py::MaterializeParser._parse_lambda_arg
fn parse_lambda_arg(parser: &mut Parser) -> Res {
    parser.parse_field(false, None, false)
}
