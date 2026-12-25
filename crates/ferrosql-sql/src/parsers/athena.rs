//! Port of `sqlglot/parsers/athena.py`.

use super::{Key, ParseFn, ParserPort, Table};
use crate::ast::{Ast, Kind, NodeId};
use crate::dialects::{Dialect, ParserClass};
use crate::errors::SqlglotError;
use crate::parser::{Parser, ParserHooks, ParserOptions, Res};
use crate::tokens::{Token, TokenType};

pub const ATHENA_TRINO: ParserPort = ParserPort {
    ported: &["_parse_ddl_select"],
    hooks,
    parser,
    ..ParserPort::NONE
};
pub const ATHENA: ParserPort = ParserPort {
    ported: &["parse", "parse_into"],
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.ddl.parse_ddl_select = parse_ddl_select;
}

// py: parsers/athena.py::AthenaTrinoParser.STATEMENT_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Statement, Key::Token(TokenType::EXECUTE)) => |p| p.parse_command().map(Some),
        (Table::Statement, Key::Token(TokenType::USING)) => parse_using,
        _ => return None,
    })
}

fn parse_using(p: &mut Parser) -> Res {
    let start = p.prev().clone();
    p.parse_as_command(&start).map(Some)
}

// py: parsers/athena.py::AthenaTrinoParser._parse_ddl_select
fn parse_ddl_select(p: &mut Parser) -> Res {
    if p.match_(TokenType::USING) {
        return parse_using(p);
    }
    p.parse_ddl_select_base()
}

/// Hands the statement to Hive's parser or Trino's, by the tokenizer's marker.
// py: parsers/athena.py::AthenaParser.parse
// py: parsers/athena.py::AthenaParser.parse_into
pub(crate) fn parse(
    kind: Option<Kind>,
    mut tokens: Vec<Token>,
    sql: &str,
    options: ParserOptions,
) -> Result<(Ast, Vec<Option<NodeId>>), SqlglotError> {
    let hive = tokens
        .first()
        .is_some_and(|first| first.token_type == TokenType::HIVE_TOKEN_STREAM);
    let parser = match hive {
        true => {
            tokens.remove(0);
            Parser::new(Dialect::get_or_raise("hive")?, options)?
        }
        false => {
            let trino = Dialect::get_or_raise("trino")?;
            Parser::with_class(trino, ParserClass::AthenaTrino, options)?
        }
    };
    match kind {
        Some(kind) => parser.parse_into(kind, tokens, sql),
        None => parser.parse(tokens, sql),
    }
}
