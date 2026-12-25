//! Port of `sqlglot/parsers/materialize.py`.

use super::{Key, LambdaFn, ParseFn, ParserPort, Table};
use crate::ast::Kind;
use crate::parser::statement::SelectArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_lambda_arg"],
    hooks,
    parser,
    lambda,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.functions.parse_lambda_arg = parse_lambda_arg;
}

// py: parsers/materialize.py::MaterializeParser.NO_PAREN_FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    match (table, key) {
        (Table::NoParenFunction, Key::Str("MAP")) => Some(parse_map),
        _ => None,
    }
}

// py: parsers/materialize.py::MaterializeParser.LAMBDAS
fn lambda(token: TokenType) -> Option<LambdaFn> {
    match token {
        TokenType::FARROW => Some(|p, expressions| {
            let value = p.parse_assignment()?;
            let pairs = [
                ("this", expressions.first().copied().into()),
                ("expression", value.into()),
            ];
            p.expression(Kind::Kwarg, pairs).map(Some)
        }),
        _ => None,
    }
}

// py: parsers/materialize.py::MaterializeParser._parse_lambda_arg
fn parse_lambda_arg(parser: &mut Parser) -> Res {
    parser.parse_field(false, None, false)
}

// py: parsers/materialize.py::MaterializeParser._parse_map
fn parse_map(p: &mut Parser) -> Res {
    if p.match_(TokenType::L_PAREN) {
        let query = p.parse_select(SelectArgs::default())?;
        let to_map = p.expression(Kind::ToMap, [("this", query.into())])?;
        p.match_r_paren(None)?;
        return Ok(Some(to_map));
    }
    if !p.match_(TokenType::L_BRACKET) {
        p.raise_error("Expecting [")?;
    }
    let mut entries = Vec::new();
    for entry in p.parse_csv(|p| p.parse_lambda(false))? {
        let this = p.ast.get(entry, "this").clone();
        let value = p.ast.get(entry, "expression").clone();
        let pairs = [("this", this), ("expression", value)];
        entries.push(p.ast.create(Kind::PropertyEQ, pairs));
    }
    if !p.match_(TokenType::R_BRACKET) {
        p.raise_error("Expecting ]")?;
    }
    let entries = p.expression(Kind::Struct, [("expressions", entries.into())])?;
    p.expression(Kind::ToMap, [("this", entries.into())])
        .map(Some)
}
