//! Port of `sqlglot/parsers/druid.py`.

use super::{Key, ParseFn, ParserPort, Table};

pub const PORT: ParserPort = ParserPort {
    parser,
    ..ParserPort::NONE
};

// py: parsers/druid.py::DruidParser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    match (table, key) {
        (Table::FunctionParser, Key::Str("JSON_VALUE")) => Some(|p| p.parse_json_value(true)),
        _ => None,
    }
}
