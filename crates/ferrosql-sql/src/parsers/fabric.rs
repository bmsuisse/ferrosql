//! Port of `sqlglot/parsers/fabric.py`.

use super::ParserPort;
use crate::ast::Kind;
use crate::parser::{Parser, ParserHooks, Res};

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_create"],
    hooks,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.ddl.parse_create = parse_create;
}

// py: parsers/fabric.py::FabricParser._parse_create
fn parse_create(p: &mut Parser) -> Res {
    let create = super::tsql::parse_create(p)?;
    if let Some(node) = create.filter(|&node| p.ast.is(node, Kind::Create)) {
        // VARCHAR/CHAR without precision in a data definition have length 1
        for column_type in crate::generators::fabric::bare_text_columns(&p.ast, node) {
            let one = p.ast.number("1");
            p.ast.set(column_type, "expressions", vec![one]);
        }
    }
    Ok(create)
}
