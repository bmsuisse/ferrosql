//! Port of `sqlglot/parsers/sqlite.py`.

use super::{FunctionFn, Key, ParseFn, ParserPort, RangeFn, Table};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::expressions::Name;
use crate::parser::port::{PORT as ROOT, json_with_path};
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::{Token, TokenType};

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_batch_end",
        "_parse_ddl_on_conflict",
        "_parse_factor_operand",
        "_parse_generated_as_identity",
        "_parse_hex_string",
        "_parse_if",
        "_parse_is",
        "_parse_is_rhs",
        "_parse_limit",
        "_parse_primary_key_part",
        "_parse_statement",
        "_parse_string_agg",
    ],
    hooks,
    parser,
    function,
    range,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.statement.parse_statement = parse_statement;
    hooks.statement.parse_batch_end = parse_batch_end;
    hooks.ddl.parse_ddl_on_conflict = parse_ddl_on_conflict;
    hooks.expr.parse_is = parse_is;
    hooks.expr.parse_is_rhs = parse_is_rhs;
    hooks.expr.parse_factor_operand = parse_factor_operand;
    hooks.functions.parse_if = parse_if;
    hooks.functions.parse_string_agg = parse_string_agg;
    hooks.query.parse_limit = parse_limit;
    hooks.primary.parse_hex_string = parse_hex_string;
    hooks.ddl.parse_primary_key_part = parse_primary_key_part;
    hooks.ddl.parse_generated_as_identity = parse_generated_as_identity;
}

// py: parsers/sqlite.py::SQLiteParser.UNARY_PARSERS
// py: parsers/sqlite.py::SQLiteParser.FUNCTION_PARSERS
// py: parsers/sqlite.py::SQLiteParser.CONSTRAINT_PARSERS
// py: parsers/sqlite.py::SQLiteParser.PROPERTY_PARSERS
// py: parsers/sqlite.py::SQLiteParser.STATEMENT_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Unary, Key::Token(TokenType::PLUS)) => |p| {
            let this = p.parse_unary()?;
            p.expression(Kind::Pos, [("this", this.into())]).map(Some)
        },
        (Table::FunctionParser, Key::Str("GROUP_CONCAT")) => |p| p.parse_string_agg(),
        (Table::FunctionParser, Key::Str("IF" | "IIF")) => parse_iif,
        (Table::Constraint, Key::Str("NULL")) => |p| {
            let on_conflict = p.parse_ddl_on_conflict()?;
            let args = [
                ("allow_null", true.into()),
                ("on_conflict", on_conflict.into()),
            ];
            p.expression(Kind::NotNullColumnConstraint, args).map(Some)
        },
        (Table::Property, Key::Str("USING")) => parse_module_property,
        (Table::Property, Key::Str("VIRTUAL")) => {
            |p| p.expression(Kind::VirtualProperty, []).map(Some)
        }
        (Table::Property, Key::Str("WITHOUT")) => parse_without_rowid,
        (Table::Statement, Key::Token(TokenType::ATTACH)) => {
            |p| parse_attach_detach(p, Kind::Attach)
        }
        (Table::Statement, Key::Token(TokenType::DETACH)) => {
            |p| parse_attach_detach(p, Kind::Detach)
        }
        (Table::Statement, Key::Token(TokenType::PRAGMA)) => parse_pragma,
        _ => return None,
    })
}

// py: parsers/sqlite.py::SQLiteParser.RANGE_PARSERS
fn range(token: TokenType) -> Option<RangeFn> {
    match token {
        TokenType::MATCH => Some(|p, this| p.binary_range(Kind::Match, false, this)),
        _ => None,
    }
}

fn arg(args: &[NodeId], index: usize) -> Value {
    args.get(index).copied().into()
}

// py: parsers/sqlite.py::SQLITE_NOW
pub(crate) fn sqlite_now(ast: &mut Ast) -> NodeId {
    let now = ast.create(Kind::CurrentTimestamp, []);
    let zone = ast.string("UTC");
    let args = [("this", now.into()), ("zone", zone.into())];
    ast.create(Kind::AtTimeZone, args)
}

// py: parsers/sqlite.py::_build_time_value
fn build_time_value(p: &mut Parser, value: Option<NodeId>, as_timestamp: bool) -> NodeId {
    match value {
        Some(value)
            if !(p.ast.is_string(value) && p.ast.name(value).to_lowercase() == "now") =>
        {
            match as_timestamp {
                true => p
                    .ast
                    .create(Kind::TsOrDsToTimestamp, [("this", value.into())]),
                false => value,
            }
        }
        _ => sqlite_now(&mut p.ast),
    }
}

fn build_extremum(p: &mut Parser, args: Vec<NodeId>, many: Kind, one: Kind) -> Res<NodeId> {
    if args.len() > 1 {
        let pairs = [
            ("this", arg(&args, 0)),
            ("expressions", args[1..].to_vec().into()),
            ("ignore_nulls", false.into()),
        ];
        return Ok(p.ast.create(many, pairs));
    }
    let args = args.into_iter().map(Value::Node).collect();
    Ok(p.ast.from_arg_list(one, args))
}

// py: parsers/sqlite.py::SQLiteParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "DATE" => |p, args| {
            if args.len() <= 1 {
                let this = args
                    .first()
                    .map(|&value| build_time_value(p, Some(value), false));
                return Ok(p.ast.create(Kind::Date, [("this", this.into())]));
            }
            Ok(helpers::anonymous(&mut p.ast, "DATE", args.into()))
        },
        "DATETIME" => |p, args| Ok(helpers::anonymous(&mut p.ast, "DATETIME", args.into())),
        "TIME" => |p, args| Ok(helpers::anonymous(&mut p.ast, "TIME", args.into())),
        // py: parsers/sqlite.py::_build_json_extract
        "JSON_EXTRACT" => |p, args| {
            if args.len() == 2 {
                let extract = json_with_path(p, Kind::JSONExtractScalar, args)?;
                p.ast.set(extract, "json_subtype", true);
                return Ok(extract);
            }
            json_with_path(p, Kind::JSONExtract, args)
        },
        "JSON_GROUP_OBJECT" => |p, args| {
            Ok(p.ast
                .create(Kind::JSONObjectAgg, [("expressions", args.into())]))
        },
        "LENGTH" => |p, args| {
            let pairs = [("this", arg(&args, 0)), ("null_terminated", true.into())];
            Ok(p.ast.create(Kind::Length, pairs))
        },
        "MAX" => |p, args| build_extremum(p, args, Kind::Greatest, Kind::Max),
        "MIN" => |p, args| build_extremum(p, args, Kind::Least, Kind::Min),
        "RANDOM" => |p, _| {
            let lower = p.ast.number("-9223372036854775807");
            let upper = p.ast.number("9223372036854775807");
            let pairs = [("lower", lower.into()), ("upper", upper.into())];
            Ok(p.ast.create(Kind::Rand, pairs))
        },
        "ROUND" => |p, args| {
            let pairs = [
                ("this", arg(&args, 0)),
                ("decimals", arg(&args, 1)),
                ("negative_decimals_are_zero", true.into()),
            ];
            Ok(p.ast.create(Kind::Round, pairs))
        },
        // py: parsers/sqlite.py::_build_strftime
        "STRFTIME" => |p, args| {
            if let (1..=2, Some(&format)) = (args.len(), args.first()) {
                let value = build_time_value(p, args.get(1).copied(), true);
                let format = helpers::target_format_time(&mut p.ast, format, &p.dialect);
                let pairs = [("this", value.into()), ("format", format.into())];
                return Ok(p.ast.create(Kind::TimeToStr, pairs));
            }
            Ok(helpers::anonymous(&mut p.ast, "STRFTIME", args.into()))
        },
        "UNICODE" => |p, args| {
            let pairs = [("this", arg(&args, 0)), ("empty_is_null", true.into())];
            Ok(p.ast.create(Kind::Unicode, pairs))
        },
        _ => return None,
    })
}

// py: parsers/sqlite.py::SQLiteParser._parse_statement
fn parse_statement(p: &mut Parser) -> Res {
    if (!p.has_next() && p.match_(TokenType::END))
        || (p.tokens.len() as isize - p.index == 2 && p.match_text_seq(&["END", "TRANSACTION"]))
    {
        return p.expression(Kind::Commit, []).map(Some);
    }
    p.parse_statement_base()
}

// py: parsers/sqlite.py::SQLiteParser._parse_is
fn parse_is(p: &mut Parser, this: Option<NodeId>) -> Res {
    let this = p.parse_is_base(this)?;
    let Some(node) = this else {
        return Ok(None);
    };
    let inner = p
        .ast
        .child(node, "this")
        .filter(|&inner| p.ast.is(node, Kind::Not) && p.ast.is(inner, Kind::Is));
    let wrapped_in_not = inner.is_some();
    let is_node = inner.unwrap_or(node);
    if !p.ast.is(is_node, Kind::Is) {
        return Ok(this);
    }
    let Some(expression) = p.ast.child(is_node, "expression") else {
        return Ok(this);
    };
    let rhs = p.ast.unnest(expression);
    if p.ast.is(rhs, Kind::Null) || p.ast.is(rhs, Kind::Boolean) {
        p.ast.set(is_node, "expression", rhs);
        return Ok(this);
    }
    let kind = match wrapped_in_not {
        true => Kind::NullSafeNEQ,
        false => Kind::NullSafeEQ,
    };
    let left = p.ast.child(is_node, "this");
    let pairs = [("this", left.into()), ("expression", expression.into())];
    Ok(Some(p.ast.create(kind, pairs)))
}

// py: parsers/sqlite.py::SQLiteParser._parse_is_rhs
fn parse_is_rhs(p: &mut Parser, _distinct: bool) -> Res {
    let mut this = p.parse_bitwise()?;
    loop {
        let token_type = p.curr_type();
        let flags = p.flags;
        let Some(&(_, kind)) = flags.comparison.iter().find(|(t, _)| *t == token_type) else {
            return Ok(this);
        };
        p.advance();
        let comments = p.prev_comments.clone();
        let rhs = p.parse_bitwise()?;
        let pairs = [("this", this.into()), ("expression", rhs.into())];
        let node = p.ast.create(kind, pairs);
        this = Some(p.finish(node, comments)?);
    }
}

fn is_arithmetic(p: &Parser, token_type: TokenType) -> bool {
    token_type != TokenType::COLLATE
        && (p.flags.bitwise.iter().any(|(t, _)| *t == token_type)
            || p.flags.term.iter().any(|(t, _)| *t == token_type)
            || p.flags.factor.iter().any(|(t, _)| *t == token_type))
}

// py: parsers/sqlite.py::SQLiteParser._parse_factor_operand
fn parse_factor_operand(p: &mut Parser) -> Res {
    let in_arithmetic_operand = is_arithmetic(p, p.prev_type());
    let mut this = parse_concat_operand(p)?;
    let mut parsed_op = false;

    while p.has_curr() {
        let token_type = p.curr_type();
        if !matches!(
            token_type,
            TokenType::DPIPE | TokenType::ARROW | TokenType::DARROW
        ) {
            break;
        }
        if token_type != TokenType::DPIPE && this.is_some_and(|n| p.ast.is(n, Kind::DPipe)) {
            // Parenthesize so that dialects where the arrows bind tighter than || still
            // produce the same, left-associative grouping
            this = Some(p.expression(Kind::Paren, [("this", this.into())])?);
        }
        p.advance();
        let rhs = parse_concat_operand(p)?;
        this = match (ROOT.column_operator)(token_type) {
            Some(build) if token_type != TokenType::DPIPE => build(p, this, rhs)?,
            // py: parsers/sqlite.py::_build_dpipe
            _ => {
                let safe = !p.dialect.strict_string_concat;
                let pairs = [
                    ("this", this.into()),
                    ("expression", rhs.into()),
                    ("safe", safe.into()),
                ];
                Some(p.expression(Kind::DPipe, pairs)?)
            }
        };
        parsed_op = true;
    }

    if parsed_op && (in_arithmetic_operand || (p.has_curr() && is_arithmetic(p, p.curr_type()))) {
        // This tier binds tighter than arithmetic in SQLite but looser elsewhere,
        // so parenthesize it to preserve the grouping in other dialects
        this = Some(p.expression(Kind::Paren, [("this", this.into())])?);
    }
    Ok(this)
}

// py: parsers/sqlite.py::SQLiteParser._parse_concat_operand
fn parse_concat_operand(p: &mut Parser) -> Res {
    let mut this = p.parse_unary()?;
    // COLLATE binds tighter than any binary operator, including this tier
    while p.match_(TokenType::COLLATE) {
        let rhs = p.parse_unary()?;
        let pairs = [("this", this.into()), ("expression", rhs.into())];
        let collate = p.expression(Kind::Collate, pairs)?;
        p.normalize_collate(collate)?;
        this = Some(collate);
    }
    Ok(this)
}

// py: parsers/sqlite.py::SQLiteParser._parse_primary_key_part
fn parse_primary_key_part(p: &mut Parser) -> Res {
    let mut this = p.parse_field(false, None, false)?;
    if p.match_(TokenType::COLLATE) {
        let collation = match p.parse_id_var(false, None)? {
            Some(id) => Some(id),
            None => p.parse_string()?,
        };
        let pairs = [("this", this.into()), ("expression", collation.into())];
        this = Some(p.expression(Kind::Collate, pairs)?);
    }
    if let Some(node) = this
        && matches!(p.curr_type(), TokenType::ASC | TokenType::DESC)
    {
        return p.parse_ordered_of(node, p.index);
    }
    Ok(this)
}

// py: parsers/sqlite.py::SQLiteParser._parse_if
fn parse_if(p: &mut Parser) -> Res {
    if !p.match_(TokenType::L_PAREN) {
        return p.parse_if_base();
    }
    let expression = parse_iif(p)?;
    // Keep the marker on anonymous calls without moving comments on keyword IF.
    let anonymous = expression.filter(|&node| p.ast.is(node, Kind::Anonymous));
    p.match_expr(TokenType::R_PAREN, anonymous);
    Ok(expression)
}

// py: parsers/sqlite.py::SQLiteParser._parse_iif
fn parse_iif(p: &mut Parser) -> Res {
    let token: Token = p.token(p.index - 2).clone();
    let args = p.parse_function_args(false)?;

    if p.curr_type() != TokenType::R_PAREN {
        p.raise_error("Expecting )")?;
    }

    let marked = p
        .curr()
        .comments
        .iter()
        .any(|comment| comment.trim_start().starts_with("sqlglot.anonymous"));
    if marked {
        let name = match token.token_type == TokenType::IDENTIFIER {
            true => {
                let pairs = [("this", token.text.clone().into()), ("quoted", true.into())];
                let identifier = p.ast.create(Kind::Identifier, pairs);
                p.update_positions(identifier, &token);
                Value::Node(identifier)
            }
            false => token.text.clone().into(),
        };
        let pairs = [("this", name), ("expressions", args.into())];
        let node = p.ast.create(Kind::Anonymous, pairs);
        return p.finish_at(node, &token, Vec::new()).map(Some);
    }

    if args.len() <= 3 {
        let count = args.len();
        let values = args.into_iter().map(Value::Node).collect();
        let node = p.ast.from_arg_list(Kind::If, values);
        let node = p.validate_expression(node, Some(count))?;
        p.update_positions(node, &token);
        return Ok(Some(node));
    }

    let ifs: Vec<NodeId> = args
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let pairs = [("this", pair[0].into()), ("true", pair[1].into())];
            p.ast.create(Kind::If, pairs)
        })
        .collect();
    let default = args.last().copied().filter(|_| args.len() % 2 == 1);
    let pairs = [("ifs", ifs.into()), ("default", default.into())];
    let node = p.ast.create(Kind::Case, pairs);
    p.finish_at(node, &token, Vec::new()).map(Some)
}

// py: parsers/sqlite.py::SQLiteParser._parse_string_agg
fn parse_string_agg(p: &mut Parser) -> Res {
    let expression = p.parse_string_agg_base()?;
    if let Some(node) = expression {
        p.ast.set(node, "null_separator_is_empty", true);
    }
    Ok(expression)
}

// py: parsers/sqlite.py::SQLiteParser._parse_batch_end
/// A trigger body can span several semicolon-delimited statements before its `END`.
fn parse_batch_end(p: &mut Parser) -> Res<NodeId> {
    for i in (0..p.chunk_index.saturating_sub(1)).rev() {
        let mut chunk = p.chunks[i].clone();
        let Some(first) = chunk.first() else {
            continue;
        };
        if first.token_type == TokenType::END {
            break;
        }
        if chunk.len() > 1
            && first.token_type == TokenType::COMMAND
            && first.text.to_uppercase() == "EXPLAIN"
        {
            // The tokenizer keeps the rest of an EXPLAIN command in a single string.
            chunk = p.dialect.tokenize(&chunk[1].text)?;
            if chunk.first().is_some_and(|t| t.text.to_uppercase() == "QUERY") {
                chunk.drain(..2.min(chunk.len())); // QUERY PLAN
            }
        }
        if chunk.len() >= 2 && chunk[0].token_type == TokenType::CREATE {
            let kind = match chunk[1].token_type == TokenType::TEMPORARY {
                true => chunk.get(2),
                false => chunk.get(1),
            };
            if kind.is_some_and(|kind| kind.token_type == TokenType::TRIGGER) {
                return p.parse_batch_end_base();
            }
        }
    }
    p.expression(Kind::Commit, [])
}

/// `str(int(digits, 16) - (1 << 64))` for more than 128 bits, borrowing above the low 64.
fn less_two_to_64(digits: &str) -> Option<String> {
    let (high, low) = digits.split_at_checked(digits.len().checked_sub(16)?)?;
    let mut high: Vec<char> = high.chars().collect();
    for c in high.iter_mut().rev() {
        let digit = c.to_digit(16)?;
        *c = char::from_digit(digit.checked_sub(1).unwrap_or(15), 16)?;
        if digit > 0 {
            break;
        }
    }
    super::hex_to_decimal(&(high.into_iter().collect::<String>() + low))
}

/// `int()`'s error for text that is no hex number.
fn invalid_int() -> crate::errors::SqlglotError {
    crate::errors::SqlglotError::Value("invalid literal for int() with base 16".to_owned())
}

// py: parsers/sqlite.py::SQLiteParser._parse_hex_string
fn parse_hex_string(p: &mut Parser, token: &Token) -> Res<NodeId> {
    let raw: String = p.sql.chars().skip(token.start).take(2).collect();
    if raw.eq_ignore_ascii_case("0x") {
        let digits = token.text.replace('_', "");
        // SQLite interprets hex integers as signed 64-bit two's-complement values.
        let text = match u128::from_str_radix(&digits, 16) {
            Ok(value) if value < 1 << 63 => value.to_string(),
            Ok(value) if value < 1 << 64 => format!("-{}", (1_u128 << 64) - value),
            Ok(value) => (value - (1 << 64)).to_string(),
            Err(_) => less_two_to_64(&digits).ok_or_else(invalid_int)?,
        };
        let number = p.ast.number(&text);
        return p.finish_at(number, token, Vec::new());
    }
    let node = p
        .ast
        .create(Kind::HexString, [("this", token.text.clone().into())]);
    p.finish_at(node, token, Vec::new())
}

// py: parsers/sqlite.py::SQLiteParser._parse_ddl_on_conflict
fn parse_ddl_on_conflict(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["ON", "CONFLICT"]) {
        return Ok(None);
    }
    if !p.match_texts(p.flags.conflict_algorithms) {
        p.raise_error("Expected a conflict resolution action")?;
        return Ok(None);
    }
    let name = p.prev_upper();
    let action = p.ast.var(Name::Str(&name))?;
    p.expression(Kind::OnConflict, [("action", action.into())])
        .map(Some)
}

// py: parsers/sqlite.py::SQLiteParser._parse_limit
fn parse_limit(p: &mut Parser, this: Option<NodeId>, top: bool, skip_limit_token: bool) -> Res {
    let limit = p.parse_limit_base(this, top, skip_limit_token)?;
    // A negative LIMIT means there is no upper bound on the number of rows returned
    if let Some(node) = limit
        && p.ast.is(node, Kind::Limit)
        && let Some(expression) = p.ast.child(node, "expression")
        && p.ast.is_int(expression)
        && p.ast.is(expression, Kind::Neg)
    {
        let all = p.ast.var(Name::Str("ALL"))?;
        p.ast.set(node, "expression", all);
    }
    Ok(limit)
}

// py: parsers/sqlite.py::SQLiteParser._parse_without_rowid
fn parse_without_rowid(p: &mut Parser) -> Res {
    let index = p.index;
    if p.match_text_seq(&["ROWID"]) {
        return p.expression(Kind::WithoutRowidProperty, []).map(Some);
    }
    p.retreat(index);
    Ok(None)
}

// py: parsers/sqlite.py::SQLiteParser._parse_module_property
fn parse_module_property(p: &mut Parser) -> Res {
    let name = p.parse_id_var_default()?;
    let expressions = match p.peek(TokenType::L_PAREN) {
        true => Value::from(p.parse_wrapped_csv(false, Parser::parse_id_var_default)?),
        false => Value::None,
    };
    let pairs = [("this", name.into()), ("expressions", expressions)];
    p.expression(Kind::ModuleProperty, pairs).map(Some)
}

// py: parsers/sqlite.py::SQLiteParser._parse_pragma
fn parse_pragma(p: &mut Parser) -> Res {
    let mut name = p.parse_id_var_default()?;
    if p.match_(TokenType::DOT) {
        let field = p.parse_id_var_default()?;
        let pairs = [("this", name.into()), ("expression", field.into())];
        name = Some(p.ast.create(Kind::Dot, pairs));
    }
    p.match_(TokenType::EQ);
    let value = p.parse_wrapped(true, |p| match p.parse_unary()? {
        Some(value) => Ok(Some(value)),
        None => p.parse_var(true, None, false),
    })?;
    let this = match value {
        Some(value) => {
            let pairs = [("this", name.into()), ("expression", value.into())];
            Some(p.ast.create(Kind::EQ, pairs))
        }
        None => name,
    };
    p.expression(Kind::Pragma, [("this", this.into())])
        .map(Some)
}

// py: parsers/sqlite.py::SQLiteParser._parse_attach_detach
fn parse_attach_detach(p: &mut Parser, kind: Kind) -> Res {
    p.match_(TokenType::DATABASE);
    let this = p.parse_expression()?;
    p.expression(kind, [("this", this.into())]).map(Some)
}

// py: parsers/sqlite.py::SQLiteParser._parse_generated_as_identity
fn parse_generated_as_identity(p: &mut Parser) -> Res<NodeId> {
    let this = p.parse_generated_as_identity_base()?;
    // Only expression-bearing GENERATED ALWAYS AS (expr) forms are computed columns.
    if p.ast.is(this, Kind::GeneratedAsIdentityColumnConstraint)
        && let Some(expression) = p.ast.child(this, "expression")
    {
        let persisted = p.match_texts(&["STORED", "VIRTUAL"]) && p.prev_upper() == "STORED";
        let pairs = [
            ("this", expression.into()),
            ("persisted", persisted.into()),
        ];
        return p.expression(Kind::ComputedColumnConstraint, pairs);
    }
    Ok(this)
}
