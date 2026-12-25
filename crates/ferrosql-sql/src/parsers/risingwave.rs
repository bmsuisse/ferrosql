//! Port of `sqlglot/parsers/risingwave.py`.

use super::{Key, ParseFn, ParserPort, Table};
use crate::ast::{Kind, NodeId, Value};
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_table_hints"],
    hooks,
    parser,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.query.parse_table_hints = parse_table_hints;
}

// py: parsers/risingwave.py::RisingWaveParser.UNARY_PARSERS
// py: parsers/risingwave.py::RisingWaveParser.PROPERTY_PARSERS
// py: parsers/risingwave.py::RisingWaveParser.CONSTRAINT_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Unary, Key::Token(TokenType::PLUS)) => |p| p.parse_unary(),
        (Table::Property, Key::Str("ENCODE")) => |p| parse_encode_property(p, Value::None),
        (Table::Property, Key::Str("INCLUDE")) => parse_include_property,
        (Table::Property, Key::Str("KEY")) => |p| parse_encode_property(p, true.into()),
        (Table::Constraint, Key::Str("WATERMARK")) => |p| {
            let this = match p.match_(TokenType::FOR) {
                true => Value::from(p.parse_column()?),
                false => Value::Bool(false),
            };
            let expression = match p.match_(TokenType::ALIAS) {
                true => Value::from(p.parse_disjunction()?),
                false => Value::Bool(false),
            };
            let pairs = [("this", this), ("expression", expression)];
            p.expression(Kind::WatermarkColumnConstraint, pairs)
                .map(Some)
        },
        _ => return None,
    })
}

// py: parsers/risingwave.py::RisingWaveParser._parse_table_hints
fn parse_table_hints(_: &mut Parser) -> Res<Option<Vec<NodeId>>> {
    // There is no hint in RisingWave, and `WITH` must not be taken in CREATE SINK
    Ok(None)
}

// py: parsers/risingwave.py::RisingWaveParser._parse_include_property
fn parse_include_property(p: &mut Parser) -> Res {
    let this = p.parse_var_or_string(false)?;
    let mut column_def = None;
    if !p.match_(TokenType::ALIAS) {
        let header = p.parse_field(false, None, false)?;
        if let Some(header) = header {
            let kind = p.parse_types(false, false, true, false)?;
            let pairs = [("this", header.into()), ("kind", kind.into())];
            column_def = Some(p.expression(Kind::ColumnDef, pairs)?);
        }
    }
    p.match_(TokenType::ALIAS);
    let alias_tokens = p.flags.alias_tokens;
    let alias = p.parse_id_var(true, Some(alias_tokens))?;
    let pairs = [
        ("this", this.into()),
        ("alias", alias.into()),
        ("column_def", column_def.into()),
    ];
    p.expression(Kind::IncludeProperty, pairs).map(Some)
}

// py: parsers/risingwave.py::RisingWaveParser._parse_encode_property
fn parse_encode_property(p: &mut Parser, key: Value) -> Res {
    p.match_text_seq(&["ENCODE"]);
    let this = p.parse_var_or_string(false)?;
    let properties = match p.peek(TokenType::L_PAREN) {
        true => {
            let expressions = p.parse_wrapped_properties()?;
            Some(p.expression(Kind::Properties, [("expressions", expressions.into())])?)
        }
        false => None,
    };
    let pairs = [
        ("this", this.into()),
        ("properties", properties.into()),
        ("key", key),
    ];
    p.expression(Kind::EncodeProperty, pairs).map(Some)
}
