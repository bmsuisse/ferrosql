//! Port of `sqlglot/parsers/trino.py`. `SET` and `DECLARE` routine statements need base methods
//! that are not ported.

use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{Kind, NodeId, Value};
use crate::not_ported;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_cte"],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.statement.parse_cte = parse_cte;
}

// py: parsers/trino.py::TrinoParser.STATEMENT_PARSERS
// py: parsers/trino.py::TrinoParser.NO_PAREN_FUNCTION_PARSERS
// py: parsers/trino.py::TrinoParser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Statement, Key::Token(TokenType::EXECUTE)) => parse_execute,
        (Table::NoParenFunction, Key::Str("CURRENT_PATH")) => {
            |p| p.expression(Kind::CurrentPath, []).map(Some)
        }
        (Table::FunctionParser, Key::Str("TRIM")) => {
            return (crate::parser::port::PORT.parser)(table, key);
        }
        (Table::FunctionParser, Key::Str("JSON_QUERY")) => parse_json_query,
        (Table::FunctionParser, Key::Str("JSON_VALUE")) => |p| p.parse_json_value(true),
        (Table::FunctionParser, Key::Str("LISTAGG")) => |p| p.parse_string_agg(),
        _ => return None,
    })
}

// py: parsers/trino.py::TrinoParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    match name {
        "APPROX_PERCENTILE" => Some(|p, args| {
            if let [this, weight, quantile] = args[..] {
                let parts = [
                    ("this", this.into()),
                    ("weight", weight.into()),
                    ("quantile", quantile.into()),
                ];
                return Ok(p.ast.create(Kind::ApproxQuantile, parts));
            }
            Ok(super::presto::build_approx_percentile(p, args))
        }),
        _ => None,
    }
}

// py: parsers/trino.py::TrinoParser.TYPE_LITERAL_PARSERS
// py: parsers/trino.py::TrinoParser._parse_temporal_literal
pub(crate) fn parse_temporal_literal(p: &mut Parser, this: NodeId, data_type: NodeId) -> Res {
    if p.ast.expressions(data_type).is_empty() {
        // `FRACTIONAL_SECONDS_RE`: `:\d+\.(\d+)`
        let digits = |text: &str| text.chars().take_while(|c| c.is_numeric()).count();
        let name = p.ast.name(this);
        let precision = name.match_indices(':').find_map(|(at, _)| {
            let rest = &name[at + 1..];
            let seconds = digits(rest);
            let fraction = rest
                .chars()
                .skip(seconds)
                .collect::<String>()
                .strip_prefix('.')
                .map(digits)?;
            (seconds > 0 && fraction > 0).then_some(fraction)
        });
        let number = p.ast.number(&precision.unwrap_or(0).to_string());
        let param = p.ast.create(Kind::DataTypeParam, [("this", number.into())]);
        p.ast.set(data_type, "expressions", vec![param]);
    }
    let parts = [("this", this.into()), ("to", data_type.into())];
    p.expression(Kind::Cast, parts).map(Some)
}

// py: parsers/trino.py::TrinoParser._parse_execute
fn parse_execute(p: &mut Parser) -> Res {
    let immediate = p.peek_text_seq(&["IMMEDIATE"])
        && [TokenType::STRING, TokenType::UNICODE_STRING].contains(&p.next_type());
    if immediate {
        p.advance();
    }
    let execute = match immediate {
        true => {
            let this = p.parse_string()?;
            p.ast
                .create(Kind::ExecuteImmediate, [("this", this.into())])
        }
        false => {
            let this = p.parse_id_var(false, None)?;
            p.ast.create(Kind::Execute, [("this", this.into())])
        }
    };
    if p.match_(TokenType::USING) {
        let arguments = p.parse_csv(|p| {
            let argument = p.parse_disjunction()?;
            if argument.is_none() {
                p.raise_error("Expected an expression in EXECUTE USING")?;
            }
            Ok(argument)
        })?;
        p.ast.set(execute, "expressions", arguments);
    }
    p.finish(execute, Vec::new()).map(Some)
}

// py: parsers/trino.py::TrinoParser.JSON_QUERY_OPTIONS
const WRAPPER_OPTIONS: &[&[&str]] = &[
    &["WRAPPER"],
    &["ARRAY", "WRAPPER"],
    &["CONDITIONAL", "WRAPPER"],
    &["CONDITIONAL", "ARRAY", "WRAPPED"],
    &["UNCONDITIONAL", "WRAPPER"],
    &["UNCONDITIONAL", "ARRAY", "WRAPPER"],
];

// py: parsers/trino.py::TrinoParser._parse_json_query_quote
fn parse_json_query_quote(p: &mut Parser) -> Res {
    if !(p.match_text_seq(&["KEEP", "QUOTES"]) || p.match_text_seq(&["OMIT", "QUOTES"])) {
        return Ok(None);
    }
    let option = p.token(p.index - 2).text.to_uppercase();
    let scalar = p.match_text_seq(&["ON", "SCALAR", "STRING"]);
    let parts = [("option", option.into()), ("scalar", scalar.into())];
    p.expression(Kind::JSONExtractQuote, parts).map(Some)
}

// py: parsers/trino.py::TrinoParser._parse_json_query
fn parse_json_query(p: &mut Parser) -> Res {
    let this = p.parse_bitwise()?;
    let expression = match p.match_(TokenType::COMMA) {
        true => p.parse_bitwise()?.into(),
        false => Value::Bool(false),
    };
    let options = [("WITH", WRAPPER_OPTIONS), ("WITHOUT", WRAPPER_OPTIONS)];
    let option = p.parse_var_from_options(&options, false)?;
    let quote = parse_json_query_quote(p)?;
    let on_condition = p.parse_on_condition()?;
    let parts = [
        ("this", this.into()),
        ("expression", expression),
        ("option", option.into()),
        ("json_query", true.into()),
        ("quote", quote.into()),
        ("on_condition", on_condition.into()),
    ];
    p.expression(Kind::JSONExtract, parts).map(Some)
}

// py: parsers/trino.py::TrinoParser._parse_cte
fn parse_cte(p: &mut Parser) -> Res {
    // `FUNCTION <name>` in a `WITH` clause is an inline SQL UDF, not a CTE named "function"
    if p.peek(TokenType::FUNCTION)
        && p.has_next()
        && p.flags.id_var_tokens.contains(p.next_type())
    {
        p.advance();
        return parse_function_specification(p).map(Some);
    }
    p.parse_cte_base()
}

// py: parsers/trino.py::TrinoParser._parse_function_specification
fn parse_function_specification(p: &mut Parser) -> Res<NodeId> {
    let this = p.parse_user_defined_function(Some(TokenType::FUNCTION))?;
    // `WITH (...)` is collected apart, so the generator can put it in its own clause
    let (mut characteristics, mut properties) = (Vec::new(), Vec::new());
    loop {
        if p.match_(TokenType::WITH) {
            properties.extend(p.parse_wrapped_csv(false, |p| p.parse_key_value_property())?);
            continue;
        }
        let characteristic = p.parse_property()?;
        if characteristic.is_empty() {
            break;
        }
        characteristics.extend(characteristic);
    }
    let mut wrap = |items: Vec<NodeId>| -> Res<Option<NodeId>> {
        if items.is_empty() {
            return Ok(None);
        }
        p.expression(Kind::Properties, [("expressions", items.into())])
            .map(Some)
    };
    let (characteristics, properties) = (wrap(characteristics)?, wrap(properties)?);
    let body = parse_routine_statement(p)?;
    let parts = [
        ("this", this.into()),
        ("characteristics", characteristics.into()),
        ("properties", properties.into()),
        ("expression", body.into()),
    ];
    p.expression(Kind::FunctionSpecification, parts)
}

// py: parsers/trino.py::TrinoParser._parse_routine_statements
fn parse_routine_statements(p: &mut Parser, terminators: &[&str]) -> Res<Vec<NodeId>> {
    // Unlike `_parse_block`, stops on a terminator even when tokens follow
    let mut statements = Vec::new();
    while !p.match_texts(terminators) {
        if !p.has_curr() {
            if !p.has_next_chunk() {
                p.raise_error("Unexpected end of routine body")?;
                break;
            }
            p.advance_chunk();
        } else if !p.match_(TokenType::SEMICOLON) {
            let Some(statement) = parse_routine_statement(p)? else {
                break;
            };
            statements.push(statement);
        }
    }
    Ok(statements)
}

fn block(p: &mut Parser, statements: Vec<NodeId>) -> Res<NodeId> {
    p.expression(Kind::Block, [("expressions", statements.into())])
}

fn body(p: &mut Parser, terminators: &[&str]) -> Res<NodeId> {
    let statements = parse_routine_statements(p, terminators)?;
    block(p, statements)
}

// py: parsers/trino.py::TrinoParser._parse_routine_block
fn parse_routine_block(p: &mut Parser) -> Res<NodeId> {
    p.match_(TokenType::BEGIN);
    let mut statements = parse_routine_statements(p, &["END"])?;
    statements.push(p.ast.create(Kind::EndStatement, []));
    let parts = [("expressions", statements.into()), ("begin", true.into())];
    p.expression(Kind::Block, parts)
}

// py: parsers/trino.py::TrinoParser._parse_routine_if
fn parse_routine_if(p: &mut Parser) -> Res<NodeId> {
    // ELSEIF chains nest into `false`
    let branch = |p: &mut Parser| -> Res<NodeId> {
        let condition = p.parse_disjunction()?;
        p.match_text_seq(&["THEN"]);
        let then = body(p, &["ELSEIF", "ELSE", "END"])?;
        let parts = [("this", condition.into()), ("true", then.into())];
        p.expression(Kind::IfBlock, parts)
    };
    let this = branch(p)?;
    let mut tail = this;
    while p.prev_upper() == "ELSEIF" {
        let node = branch(p)?;
        p.ast.set(tail, "false", node);
        tail = node;
    }
    if p.prev_upper() == "ELSE" {
        let otherwise = body(p, &["END"])?;
        p.ast.set(tail, "false", otherwise);
    }
    p.match_text_seq(&["IF"]);
    Ok(this)
}

// py: parsers/trino.py::TrinoParser._parse_routine_case
fn parse_routine_case(p: &mut Parser) -> Res<NodeId> {
    let this = p.parse_disjunction()?;
    let mut ifs = Vec::new();
    p.match_text_seq(&["WHEN"]);
    while p.prev_upper() == "WHEN" {
        let condition = p.parse_disjunction()?;
        p.match_text_seq(&["THEN"]);
        let then = body(p, &["WHEN", "ELSE", "END"])?;
        let parts = [("this", condition.into()), ("true", then.into())];
        ifs.push(p.expression(Kind::If, parts)?);
    }
    let default = match p.prev_upper() == "ELSE" {
        true => Some(body(p, &["END"])?),
        false => None,
    };
    p.match_text_seq(&["CASE"]);
    let parts = [
        ("this", this.into()),
        ("ifs", ifs.into()),
        ("default", default.into()),
    ];
    p.expression(Kind::CaseStatement, parts)
}

// py: parsers/trino.py::TrinoParser._parse_routine_while
fn parse_routine_while(p: &mut Parser, label: Option<NodeId>) -> Res<NodeId> {
    let condition = p.parse_disjunction()?;
    p.match_text_seq(&["DO"]);
    let statements = body(p, &["END"])?;
    p.match_text_seq(&["WHILE"]);
    let parts = [
        ("this", condition.into()),
        ("body", statements.into()),
        ("label", label.into()),
    ];
    p.expression(Kind::WhileBlock, parts)
}

// py: parsers/trino.py::TrinoParser._parse_routine_loop
fn parse_routine_loop(p: &mut Parser, label: Option<NodeId>) -> Res<NodeId> {
    let statements = body(p, &["END"])?;
    p.match_text_seq(&["LOOP"]);
    let parts = [("body", statements.into()), ("label", label.into())];
    p.expression(Kind::LoopBlock, parts)
}

// py: parsers/trino.py::TrinoParser._parse_routine_repeat
fn parse_routine_repeat(p: &mut Parser, label: Option<NodeId>) -> Res<NodeId> {
    // Unlike WHILE and LOOP, the body runs at least once
    let statements = body(p, &["UNTIL"])?;
    let until = p.parse_disjunction()?;
    p.match_text_seq(&["END", "REPEAT"]);
    let parts = [
        ("body", statements.into()),
        ("until", until.into()),
        ("label", label.into()),
    ];
    p.expression(Kind::RepeatBlock, parts)
}

// py: parsers/trino.py::TrinoParser._parse_routine_statement
fn parse_routine_statement(p: &mut Parser) -> Res {
    // `label :` may precede WHILE, LOOP and REPEAT; any non reserved keyword is a valid label
    let mut label = None;
    if p.has_next() && p.next_type() == TokenType::COLON {
        label = p.parse_id_var(true, None)?;
        p.match_(TokenType::COLON);
    }
    if p.peek(TokenType::BEGIN) {
        return parse_routine_block(p).map(Some);
    }
    if p.match_text_seq(&["RETURN"]) {
        let this = p.parse_disjunction()?;
        return p
            .expression(Kind::Return, [("this", this.into())])
            .map(Some);
    }
    if p.match_text_seq(&["IF"]) {
        return parse_routine_if(p).map(Some);
    }
    if p.match_text_seq(&["CASE"]) {
        return parse_routine_case(p).map(Some);
    }
    if p.match_(TokenType::DECLARE) {
        return Err(not_ported("parser.py::Parser._parse_declare"));
    }
    if p.match_(TokenType::SET) {
        return Err(not_ported("parser.py::Parser._parse_set"));
    }
    for (keyword, kind) in [("ITERATE", Kind::Iterate), ("LEAVE", Kind::Leave)] {
        if p.match_text_seq(&[keyword]) {
            let this = p.parse_id_var(true, None)?;
            return p.expression(kind, [("this", this.into())]).map(Some);
        }
    }
    if p.match_text_seq(&["WHILE"]) {
        return parse_routine_while(p, label).map(Some);
    }
    if p.match_text_seq(&["LOOP"]) {
        return parse_routine_loop(p, label).map(Some);
    }
    if p.match_text_seq(&["REPEAT"]) {
        return parse_routine_repeat(p, label).map(Some);
    }
    p.raise_error("Expected routine statement")?;
    Ok(None)
}
