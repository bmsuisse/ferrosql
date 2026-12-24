//! Port of `sqlglot/parsers/dax.py`: the parser. The `_Translator` of `EVALUATE` is in
//! `dax/translator.rs`.

mod translator;

use super::{FunctionFn, Key, ParseFn, ParserPort, Table, TokenFn};
use crate::ast::{Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;
use translator::{Translator, Variable};

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_batch_statements",
        "_parse_column",
        "_parse_in",
        "_parse_lambda",
    ],
    hooks,
    parser,
    token,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.statement.parse_batch_statements = parse_batch_statements;
    hooks.primary.parse_column = parse_column;
    hooks.expr.parse_in = parse_in;
    hooks.expr.parse_operator_entry = parse_concat;
    hooks.functions.parse_lambda = parse_lambda;
}

// py: parsers/dax.py::DAXParser.UNARY_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    match (table, key) {
        (Table::Unary, Key::Token(TokenType::AND)) => Some(|p| parse_connector(p, Kind::And)),
        (Table::Unary, Key::Token(TokenType::OR)) => Some(|p| parse_connector(p, Kind::Or)),
        _ => None,
    }
}

fn parse_connector(p: &mut Parser, kind: Kind) -> Res {
    let operands = p.parse_wrapped_csv(false, Parser::parse_disjunction)?;
    Ok(Some(match kind {
        Kind::And => p.ast.and_(&operands, false, true)?,
        _ => p.ast.or_(&operands, false, true)?,
    }))
}

// py: parsers/dax.py::DAXParser.PRIMARY_PARSERS
fn token(table: Table, token: TokenType) -> Option<TokenFn> {
    match (table, token) {
        (Table::Primary, TokenType::TRUE) => Some(|p, _| parse_truth_value(p, true)),
        (Table::Primary, TokenType::FALSE) => Some(|p, _| parse_truth_value(p, false)),
        _ => None,
    }
}

// py: parsers/dax.py::DAXParser._parse_truth_value
fn parse_truth_value(p: &mut Parser, value: bool) -> Res {
    p.match_pair(TokenType::L_PAREN, TokenType::R_PAREN);
    p.expression(Kind::Boolean, [("this", value.into())])
        .map(Some)
}

// py: parsers/dax.py::DAXParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "BLANK" => |p, _| Ok(p.ast.create(Kind::Null, [])),
        "DATE" => build_date,
        "DISTINCTCOUNT" => |p, args| {
            let pairs = [("expressions", args.into())];
            let distinct = p.ast.create(Kind::Distinct, pairs);
            Ok(p.ast.create(Kind::Count, [("this", distinct.into())]))
        },
        "DIVIDE" => build_divide,
        "ISBLANK" => |p, args| Ok(is_null(p, args.first().copied())),
        "MAX" => |p, args| Ok(build_extreme(p, &args, Kind::Max, Kind::Greatest)),
        "MIN" => |p, args| Ok(build_extreme(p, &args, Kind::Min, Kind::Least)),
        _ => return None,
    })
}

// py: parsers/dax.py::_is_null
fn is_null(p: &mut Parser, expression: Option<NodeId>) -> NodeId {
    is_null_node(&mut p.ast, expression)
}

fn is_null_node(ast: &mut crate::ast::Ast, mut expression: Option<NodeId>) -> NodeId {
    // IS binds tighter than conditions, which are wrapped.
    if let Some(node) = expression
        && [Kind::Predicate, Kind::Connector, Kind::Not]
            .iter()
            .any(|kind| ast.is(node, *kind))
    {
        expression = Some(ast.paren(node, false));
    }
    let null = ast.create(Kind::Null, []);
    let pairs = [("this", expression.into()), ("expression", null.into())];
    ast.create(Kind::Is, pairs)
}

// py: parsers/dax.py::_build_date
fn build_date(p: &mut Parser, mut args: Vec<NodeId>) -> Res<NodeId> {
    // DAX adds 1900 to years before 1900, e.g. DATE(99, 1, 1) is in 1999.
    if let Some(year) = args.first_mut()
        && p.ast.is_int(*year)
        && p.ast.is(*year, Kind::Literal)
        && let Ok(number) = p.ast.text(*year, "this").parse::<u32>()
        && number < 1900
    {
        *year = p.ast.number(&(number + 1900).to_string());
    }
    let arg = |i: usize| Value::from(args.get(i).copied());
    let pairs = [
        ("year", arg(0)),
        ("month", arg(1)),
        ("day", arg(2)),
        ("allow_overflow", true.into()),
    ];
    Ok(p.ast.create(Kind::DateFromParts, pairs))
}

// py: parsers/dax.py::_build_extreme
fn build_extreme(p: &mut Parser, args: &[NodeId], aggregation: Kind, scalar: Kind) -> NodeId {
    // MAX and MIN of a column aggregate it; of several values, they compare them, ignoring BLANK.
    let [first, rest @ ..] = args else {
        return p.ast.create(aggregation, [("this", Value::None)]);
    };
    if rest.is_empty() {
        return p.ast.create(aggregation, [("this", (*first).into())]);
    }
    let pairs = [
        ("this", (*first).into()),
        ("expressions", rest.to_vec().into()),
        ("ignore_nulls", true.into()),
    ];
    p.ast.create(scalar, pairs)
}

// py: parsers/dax.py::_build_divide
fn build_divide(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    // DIVIDE is blank, or its third argument, when the divisor is 0.
    let arg = |i: usize| Value::from(args.get(i).copied());
    let pairs = [("this", arg(0)), ("expression", arg(1))];
    let divide = p.ast.create(Kind::SafeDivide, pairs);
    let Some(&other) = args.get(2) else {
        return Ok(divide);
    };
    let pairs = [
        ("this", divide.into()),
        ("expressions", vec![other].into()),
    ];
    Ok(p.ast.create(Kind::Coalesce, pairs))
}

// py: parsers/dax.py::_concat
fn parse_concat(p: &mut Parser, this: Option<NodeId>) -> Res {
    // `&` is the only `BITWISE` entry that is a function.
    let expression = p.parse_term(true)?;
    // & concatenates strings, to which BLANK is empty.
    let mut parts: Vec<NodeId> = match this {
        Some(node) if p.ast.is(node, Kind::Concat) => p
            .ast
            .expressions(node)
            .iter()
            .filter_map(Value::as_node)
            .collect(),
        _ => this.into_iter().collect(),
    };
    parts.extend(expression);
    let pairs = [
        ("expressions", parts.into()),
        ("safe", true.into()),
        ("coalesce", true.into()),
    ];
    p.expression(Kind::Concat, pairs).map(Some)
}

// py: parsers/dax.py::DAXParser._parse_batch_statements
fn parse_batch_statements(
    p: &mut Parser,
    parse_method: ParseFn,
    sep_first_statement: bool,
) -> Res<Vec<Option<NodeId>>> {
    // A query's EVALUATEs aren't separated by semicolons: each is a statement, and they share its
    // DEFINE. Anything else, e.g. a column for exp.to_column, is parsed as usual.
    let first = p.chunks.first().and_then(|chunk| chunk.first());
    if !first.is_some_and(|t| ["DEFINE", "EVALUATE"].contains(&t.text.to_uppercase().as_str())) {
        return p.parse_batch_statements_base(parse_method, sep_first_statement);
    }

    let mut statements = Vec::new();
    while p.chunk_index < p.chunks.len() {
        p.advance_chunk();
        if !p.has_curr() {
            statements.push(None);
            continue;
        }
        let variables = parse_define(p)?;
        statements.push(parse_evaluate(p, &variables)?);
        while p.peek_text_seq(&["EVALUATE"]) {
            statements.push(parse_evaluate(p, &variables)?);
        }
        if p.index < p.tokens.len() as isize {
            p.raise_error("Invalid expression / Unexpected token")?;
        }
        p.check_errors()?;
    }
    Ok(statements)
}

// py: parsers/dax.py::DAXParser._parse_define
fn parse_define(p: &mut Parser) -> Res<Vec<Variable>> {
    // The query's variables by upper-cased name, as DAX names are case-insensitive
    let mut variables: Vec<Variable> = Vec::new();
    if p.match_text_seq(&["DEFINE"]) {
        while p.match_text_seq(&["VAR"]) {
            let name = p.parse_id_var(false, None)?;
            let value = match name.is_some() && p.match_(TokenType::EQ) {
                true => p.parse_disjunction()?,
                false => None,
            };
            let (Some(name), Some(value)) = (name, value) else {
                p.raise_error("Expecting VAR name = expression")?;
                break;
            };
            let key = p.ast.name(name).to_uppercase();
            let variable = Variable { key, name, value };
            match variables.iter_mut().find(|v| v.key == variable.key) {
                Some(existing) => *existing = variable,
                None => variables.push(variable),
            }
        }
    }
    Ok(variables)
}

// py: parsers/dax.py::DAXParser._parse_evaluate
fn parse_evaluate(p: &mut Parser, variables: &[Variable]) -> Res {
    if !p.match_text_seq(&["EVALUATE"]) {
        p.raise_error("Expecting EVALUATE")?;
        return Ok(None);
    }

    let token = p.prev().clone();
    let query = p.parse_disjunction()?;
    let order = match p.match_(TokenType::ORDER_BY) {
        true => p.parse_csv(Parser::parse_ordered)?,
        false => Vec::new(),
    };
    let Some(query) = query else {
        p.raise_error("Expecting a table expression")?;
        return Ok(None);
    };

    match Translator::new(&mut p.ast, variables, p.schema.clone()).evaluate(query, &order) {
        Ok(select) => Ok(Some(select)),
        Err(SqlglotError::Parse(error)) => {
            p.raise_at(&error.to_string(), Some(&token))?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

// py: parsers/dax.py::DAXParser._parse_lambda
fn parse_lambda(p: &mut Parser, alias: bool) -> Res {
    // DAX has no DISTINCT or ALL argument modifiers: DISTINCT(...) and ALL(...) are calls.
    if p.peek(TokenType::DISTINCT) || p.peek(TokenType::ALL) {
        return p.parse_disjunction();
    }
    p.parse_lambda_base(alias)
}

// py: parsers/dax.py::DAXParser._parse_in
fn parse_in(p: &mut Parser, this: Option<NodeId>, alias: bool) -> Res {
    if p.match_(TokenType::L_BRACE) {
        let values = p.parse_csv(Parser::parse_bitwise)?;
        if !p.match_(TokenType::R_BRACE) {
            p.raise_error("Expecting }")?;
        }
        let pairs = [("this", this.into()), ("expressions", values.into())];
        return p.expression(Kind::In, pairs).map(Some);
    }
    p.parse_in_base(this, alias)
}

// py: parsers/dax.py::DAXParser._parse_column
fn parse_column(p: &mut Parser) -> Res {
    let this = p.parse_column_base()?;

    // Combine adjacent identifiers into a column reference: Table[Column]
    if let Some(table) = this
        && p.ast.is(table, Kind::Column)
        && let Some(column) = p.parse_identifier()?
    {
        let table = p.ast.this(table).clone();
        let pairs = [("this", column.into()), ("table", table)];
        return p.expression(Kind::Column, pairs).map(Some);
    }

    Ok(this)
}
