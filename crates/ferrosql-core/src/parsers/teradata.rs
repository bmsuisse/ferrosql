//! Port of `sqlglot/parsers/teradata.py`. `SET QUERY_BAND` needs the base `SET` statement.

use std::cmp::Ordering;

use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::{TokenSet, helpers};
use crate::parser::query::TableArgs;
use crate::parser::statement::SelectArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_atom",
        "_parse_delete",
        "_parse_function",
        "_parse_function_call",
        "_parse_index_params",
        "_parse_insert",
        "_parse_interval",
        "_parse_interval_span",
        "_parse_primary",
        "_parse_projections",
        "_parse_string",
        "_parse_table_part",
        "_parse_table_sample",
        "_parse_type",
        "_parse_update",
        "_parse_window",
    ],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.functions.parse_atom = parse_atom;
    hooks.functions.parse_function = parse_function;
    hooks.functions.parse_function_call = parse_function_call;
    hooks.functions.parse_window = parse_window;
    hooks.primary.parse_string = parse_string;
    hooks.primary.parse_primary = parse_primary;
    hooks.expr.parse_interval_span = |p, this, unit| {
        let unit = unit && !conversion_follows(p)?;
        p.parse_interval_span_base(this, unit)
    };
    hooks.expr.parse_interval = parse_interval;
    hooks.expr.parse_type = parse_type;
    hooks.dml.parse_delete = parse_delete;
    hooks.dml.parse_insert = parse_insert;
    hooks.dml.parse_update = parse_update;
    hooks.query.parse_table_sample = parse_table_sample;
    hooks.query.parse_table_part = parse_table_part;
    hooks.ddl.parse_index_params = parse_index_params;
    hooks.statement.parse_projections = parse_projections;
}

// py: parsers/teradata.py::TeradataParser.CONVERSION_TYPES
const CONVERSION_TYPES: [(&str, usize); 20] = [
    ("BYTEINT", 0),
    ("SMALLINT", 0),
    ("INT", 0),
    ("INTEGER", 0),
    ("BIGINT", 0),
    ("DEC", 2),
    ("DECIMAL", 2),
    ("NUMERIC", 2),
    ("FLOAT", 1),
    ("REAL", 0),
    ("DOUBLE PRECISION", 0),
    ("CHAR", 1),
    ("CHARACTER", 1),
    ("VARCHAR", 1),
    ("CHAR VARYING", 1),
    ("CHARACTER VARYING", 1),
    ("DATE", 0),
    ("TIME", 1),
    ("TIMESTAMP", 1),
    ("INTERVAL", 0),
];

const CONVERSION_ATTRIBUTES: [&str; 3] = ["FORMAT", "TITLE", "NAMED"];

const CHARSET_TRANSLATORS: [&str; 32] = [
    "GRAPHIC_TO_KANJISJIS",
    "GRAPHIC_TO_LATIN",
    "GRAPHIC_TO_UNICODE",
    "GRAPHIC_TO_UNICODE_PadSpace",
    "KANJI1_KanjiEBCDIC_TO_UNICODE",
    "KANJI1_KanjiEUC_TO_UNICODE",
    "KANJI1_KANJISJIS_TO_UNICODE",
    "KANJI1_SBC_TO_UNICODE",
    "KANJISJIS_TO_GRAPHIC",
    "KANJISJIS_TO_LATIN",
    "KANJISJIS_TO_UNICODE",
    "LATIN_TO_GRAPHIC",
    "LATIN_TO_KANJISJIS",
    "LATIN_TO_UNICODE",
    "LOCALE_TO_UNICODE",
    "UNICODE_TO_GRAPHIC",
    "UNICODE_TO_GRAPHIC_PadGraphic",
    "UNICODE_TO_GRAPHIC_VarGraphic",
    "UNICODE_TO_KANJI1_KanjiEBCDIC",
    "UNICODE_TO_KANJI1_KanjiEUC",
    "UNICODE_TO_KANJI1_KANJISJIS",
    "UNICODE_TO_KANJI1_SBC",
    "UNICODE_TO_KANJISJIS",
    "UNICODE_TO_LATIN",
    "UNICODE_TO_LOCALE",
    "UNICODE_TO_UNICODE_FoldSpace",
    "UNICODE_TO_UNICODE_Fullwidth",
    "UNICODE_TO_UNICODE_Halfwidth",
    "UNICODE_TO_UNICODE_NFC",
    "UNICODE_TO_UNICODE_NFD",
    "UNICODE_TO_UNICODE_NFKC",
    "UNICODE_TO_UNICODE_NFKD",
];

// py: parsers/teradata.py::NON_FRAMED_WINDOW_FUNCTIONS
// py: parsers/teradata.py::is_window_aggregate
pub(crate) fn is_window_aggregate(ast: &crate::ast::Ast, window: NodeId) -> bool {
    ast.child(window, "this").is_some_and(|this| {
        ast[this].kind.is_subclass(Kind::AggFunc)
            && !ast.is_any(
                this,
                &[
                    Kind::CumeDist,
                    Kind::DenseRank,
                    Kind::FirstValue,
                    Kind::Lag,
                    Kind::LastValue,
                    Kind::Lead,
                    Kind::NthValue,
                    Kind::Ntile,
                    Kind::PercentRank,
                    Kind::Rank,
                ],
            )
    })
}

// py: parsers/teradata.py::TeradataParser.STATEMENT_PARSERS
// py: parsers/teradata.py::TeradataParser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Statement, Key::Token(TokenType::DATABASE)) => |p| {
            let this = p.parse_table(TableArgs::default())?;
            p.expression(Kind::Use, [("this", this.into())]).map(Some)
        },
        (Table::Statement, Key::Token(TokenType::EXECUTE)) => parse_execute,
        (Table::Statement, Key::Token(TokenType::REPLACE)) => |p| p.parse_create(),
        (Table::Statement, Key::Token(TokenType::LOCK)) => parse_locking_statement,
        (Table::FunctionParser, Key::Str("TRYCAST")) => |p| {
            let strict = p.flags.strict_cast;
            p.parse_cast(false, Some(strict))
        },
        (Table::FunctionParser, Key::Str("RANGE_N")) => parse_rangen,
        (Table::FunctionParser, Key::Str("TRANSLATE")) => parse_translate,
        _ => return None,
    })
}

// py: parsers/teradata.py::TeradataParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "RANDOM" => |p, args| {
            let lower = args.first().copied();
            let upper = args.get(1).copied();
            let pairs = [("lower", lower.into()), ("upper", upper.into())];
            Ok(p.ast.create(Kind::Rand, pairs))
        },
        "TRUNC" => |p, args| {
            helpers::build_formatted_trunc(
                &mut p.ast, &args, &p.dialect,
            )
        },
        _ => return None,
    })
}

// py: parsers/teradata.py::TeradataParser._is_hex_character_string
fn is_hex_character_string(p: &Parser) -> bool {
    p.curr_type() == TokenType::STRING
        && p.next_type() == TokenType::VAR
        && matches!(p.next_token().text.to_uppercase().as_str(), "XC" | "XCV")
        && p.curr().end + 1 == p.next_token().start
}

// py: parsers/teradata.py::TeradataParser._parse_atom
fn parse_atom(p: &mut Parser) -> Res {
    match is_hex_character_string(p) {
        true => Ok(None),
        false => p.parse_atom_base(),
    }
}

// py: parsers/teradata.py::TeradataParser._parse_string
fn parse_string(p: &mut Parser) -> Res {
    if is_hex_character_string(p) {
        p.raise_error("Hexadecimal character literals are not supported in this context")?;
        return Ok(None);
    }
    p.parse_string_base()
}

// py: parsers/teradata.py::TeradataParser._parse_primary
fn parse_primary(p: &mut Parser) -> Res {
    if is_hex_character_string(p) {
        let token = p.curr().clone();
        if token.text.chars().any(|c| !c.is_ascii_hexdigit()) {
            p.raise_at("Invalid hexadecimal character literal", Some(&token))?;
        }
        p.advance();
        let pairs = [
            ("this", token.text.clone().into()),
            ("is_character", true.into()),
        ];
        let node = p.ast.create(Kind::HexString, pairs);
        let expression = p.finish_at(node, &token, Vec::new())?;
        // The literal ends at its suffix
        let (end, col) = (p.curr().end, p.curr().col);
        let meta = &mut p.ast[expression].meta;
        meta.insert("end".into(), Value::from(end as i64));
        meta.insert("col".into(), Value::from(col as i64));
        p.advance();
        p.add_comments(Some(expression));
        return Ok(Some(expression));
    }
    let primary = p.parse_primary_base()?;
    if p.prev_type() == TokenType::STRING
        && p.curr_type() == TokenType::VAR
        && matches!(p.curr_upper().as_str(), "XC" | "XCV")
        && p.is_connected()
    {
        p.raise_error("Adjacent hexadecimal character literals are not supported")?;
    }
    Ok(primary)
}

fn has_character_hex(p: &Parser, node: NodeId) -> bool {
    p.ast
        .find_all(node, &[Kind::HexString], true)
        .any(|e| p.ast.get(e, "is_character").truthy())
}

// py: parsers/teradata.py::TeradataParser._parse_function_call
fn parse_function_call(p: &mut Parser, anonymous: bool, optional: bool, any_token: bool) -> Res {
    let expression = p.parse_function_call_base(anonymous, optional, any_token)?;
    let Some(node) = expression else {
        return Ok(None);
    };
    let conversion = match p.ast.is(node, Kind::Window) {
        true => p.ast.child(node, "this"),
        false => Some(node),
    };
    if let Some(conversion) = conversion
        && p.ast.is_any(
            conversion,
            &[Kind::StrToDate, Kind::StrToTime, Kind::TsOrDsToDate],
        )
        && let Some(format) = p.ast.child(conversion, "format")
        && has_character_hex(p, format)
    {
        p.raise_error("Hexadecimal character literals are not supported in conversion formats")?;
    }
    Ok(expression)
}

// py: parsers/teradata.py::TeradataParser._parse_interval
fn parse_interval(p: &mut Parser, require_interval: bool, parse_function_unit: bool) -> Res {
    let interval = p.parse_interval_base(require_interval, parse_function_unit)?;
    if let Some(node) = interval
        && has_character_hex(p, node)
    {
        p.raise_error("Hexadecimal character literals are not supported in intervals")?;
    }
    Ok(interval)
}

// py: parsers/teradata.py::TeradataParser._parse_execute
fn parse_execute(p: &mut Parser) -> Res {
    let start = p.prev().clone();
    let this = p.parse_table_parts(true, false, false)?;
    let mut expressions = Vec::new();

    if p.match_(TokenType::L_PAREN) && !p.match_(TokenType::R_PAREN) {
        loop {
            // Do not discard omitted arguments or replace them with NULL.
            let Some(argument) = p.parse_assignment()? else {
                return p.parse_as_command(&start).map(Some);
            };
            expressions.push(argument);
            if !p.match_(TokenType::COMMA) {
                break;
            }
        }
        p.match_r_paren(None)?;
    }

    if p.has_curr() {
        // Preserve other EXECUTE forms, such as EXECUTE IMMEDIATE.
        return p.parse_as_command(&start).map(Some);
    }
    let pairs = [("this", this.into()), ("expressions", expressions.into())];
    p.expression(Kind::Execute, pairs).map(Some)
}

// py: parsers/teradata.py::TeradataParser._parse_locking_statement
fn parse_locking_statement(p: &mut Parser) -> Res {
    // Reuse exp.LockingProperty parsing for the lock kind, type etc
    let locking = p.parse_locking()?;
    let query = p.parse_select(SelectArgs::default())?;
    if query.is_none() {
        p.raise_error("Expected SELECT statement after LOCKING clause")?;
    }
    let pairs = [("this", locking.into()), ("expression", query.into())];
    p.expression(Kind::LockingStatement, pairs).map(Some)
}

// py: parsers/teradata.py::TeradataParser._parse_translate
fn parse_translate(p: &mut Parser) -> Res {
    let this = p.parse_assignment()?;
    p.match_(TokenType::USING);
    p.match_texts(&CHARSET_TRANSLATORS);
    let charset = p.prev_upper();
    let with_error = p.match_text_seq(&["WITH", "ERROR"]);
    let pairs = [
        ("this", this.into()),
        ("expression", charset.into()),
        ("with_error", with_error.into()),
    ];
    p.expression(Kind::TranslateCharacters, pairs).map(Some)
}

// py: parsers/teradata.py::TeradataParser._parse_delete
fn parse_delete(p: &mut Parser, alias_tokens: Option<TokenSet>) -> Res {
    let tokens = alias_tokens
        .unwrap_or_else(|| p.flags.table_alias_tokens.without(TokenType::ALL));
    let expression = p.parse_delete_base(Some(tokens))?;
    if let Some(node) = expression
        && !p.ast.get(node, "where").truthy()
    {
        p.match_(TokenType::ALL);
    }
    Ok(expression)
}

// py: parsers/teradata.py::TeradataParser._parse_insert
fn parse_insert(p: &mut Parser) -> Res {
    let expression = p.parse_insert_base()?;
    let Some(node) = expression.filter(|&n| {
        p.ast.is(n, Kind::Insert)
            && !["expression", "default", "source"]
                .iter()
                .any(|key| p.ast.get(n, key).truthy())
    }) else {
        return Ok(expression);
    };
    let Some(target) = p
        .ast
        .child(node, "this")
        .filter(|&t| p.ast.is(t, Kind::Schema))
    else {
        return Ok(expression);
    };
    let values = helpers::nodes(&p.ast, target, "expressions");
    let constant = |&v: &NodeId| {
        p.ast.is_any(v, &[Kind::Literal, Kind::Null]) || p.ast[v].kind.is_subclass(Kind::Func)
    };
    if values.is_empty() || !values.iter().all(constant) {
        return Ok(expression);
    }
    let this = p.ast.get(target, "this").clone();
    p.ast.set(node, "this", this);
    let tuple = p
        .ast
        .create(Kind::Tuple, [("expressions", values.into())]);
    let list = p
        .ast
        .create(Kind::Values, [("expressions", vec![tuple].into())]);
    let comments = p.ast.pop_comments(target);
    let list = p.finish(list, comments)?;
    p.ast.set(node, "expression", list);
    Ok(expression)
}

// py: parsers/teradata.py::TeradataParser._parse_update
fn parse_update(p: &mut Parser) -> Res {
    // FROM before SET in Teradata UPDATE syntax
    let alias_tokens = Some(p.flags.update_alias_tokens);
    let this = p.parse_table(TableArgs {
        alias_tokens,
        ..Default::default()
    })?;
    let from = p.parse_from(true, false, false)?;
    let expressions = match p.match_(TokenType::SET) {
        true => Value::from(p.parse_csv(Parser::parse_update_assignment)?),
        false => false.into(),
    };
    let where_ = p.parse_where(false)?;
    let pairs = [
        ("this", this.into()),
        ("from_", from.into()),
        ("expressions", expressions),
        ("where", where_.into()),
    ];
    p.expression(Kind::Update, pairs).map(Some)
}

/// `format(value.scaleb(2).normalize(), "f")` of a decimal literal.
fn times_hundred(text: &str) -> Option<String> {
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if !whole.chars().chain(fraction.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    // ponytail: exponents beyond 1000 are rejected rather than written out in full
    let exponent: i64 = exponent.parse().ok().filter(|e: &i64| e.unsigned_abs() <= 1000)?;
    // `normalize` rounds half to even at the context's 28 digits
    let mut digits = format!("{whole}{fraction}")
        .trim_start_matches('0')
        .to_owned();
    if digits.len() > 28 {
        let (kept, rest) = digits.split_at(28);
        let up = match rest.trim_end_matches('0').cmp("5") {
            Ordering::Greater => 1,
            Ordering::Equal => kept.parse::<u128>().ok()? % 2,
            Ordering::Less => 0,
        };
        digits = format!("{}{}", kept.parse::<u128>().ok()? + up, "0".repeat(rest.len()));
    }
    // where the point goes after the shift, padded with zeros on either side
    let point = i64::try_from(digits.len()).ok()? - i64::try_from(fraction.len()).ok()?;
    let point = point + exponent + 2;
    let leading = usize::try_from(-point).unwrap_or(0);
    let point = usize::try_from(point).unwrap_or(0);
    digits.insert_str(0, &"0".repeat(leading));
    digits.push_str(&"0".repeat(point.saturating_sub(digits.len())));
    let (whole, rest) = digits.split_at(point);
    let whole = match whole.trim_start_matches('0') {
        "" => "0",
        whole => whole,
    };
    Some(match rest.trim_end_matches('0') {
        "" => whole.to_owned(),
        rest => format!("{whole}.{rest}"),
    })
}

// py: parsers/teradata.py::TeradataParser._parse_table_sample
fn parse_table_sample(p: &mut Parser, as_modifier: bool) -> Res {
    let sample = p.parse_table_sample_base(as_modifier)?;
    // A single integer sample is a row count, while a fraction is a proportion of rows
    if let Some(node) = sample
        && let [Value::Node(number)] = *p.ast.expressions(node)
        && p.ast.is_number(number)
    {
        p.ast.pop(number);
        if p.ast.is_int(number) {
            p.ast.set(node, "size", number);
        } else {
            let Some(text) = times_hundred(p.ast.name(number)) else {
                return Err(crate::not_ported(
                    "parsers/teradata.py::TeradataParser._parse_table_sample (to_py)",
                ));
            };
            let percent = p.ast.number(&text);
            p.ast.set(node, "percent", percent);
        }
    }
    Ok(sample)
}

// py: parsers/teradata.py::TeradataParser._parse_rangen
fn parse_rangen(p: &mut Parser) -> Res {
    let this = p.parse_id_var_default()?;
    p.match_(TokenType::BETWEEN);
    let expressions = p.parse_csv(Parser::parse_assignment)?;
    let each = match p.match_text_seq(&["EACH"]) {
        true => Value::from(p.parse_assignment()?),
        false => false.into(),
    };
    let pairs = [
        ("this", this.into()),
        ("expressions", expressions.into()),
        ("each", each),
    ];
    p.expression(Kind::RangeN, pairs).map(Some)
}

// py: parsers/teradata.py::TeradataParser._parse_index_params
fn parse_index_params(p: &mut Parser) -> Res<NodeId> {
    let this = p.parse_index_params_base()?;
    if p.ast.get(this, "on").truthy() {
        p.ast.set(this, "on", Value::None);
        p.retreat(p.index - 2);
    }
    Ok(this)
}

// py: parsers/teradata.py::TeradataParser._parse_table_part
fn parse_table_part(p: &mut Parser, schema: bool) -> Res {
    if !schema && p.peek_pair(TokenType::TABLE, TokenType::L_PAREN) {
        let function = p.try_parse(false, Option::is_some, parse_table_function)?;
        if function.is_some() {
            return Ok(function);
        }
    }
    p.parse_table_part_base(schema)
}

// py: parsers/teradata.py::TeradataParser._parse_table_function
fn parse_table_function(p: &mut Parser) -> Res {
    // TABLE(db.f(DATE)) requires a function call even when DATE could be a target type.
    p.advance_by(2);
    let mut parts: Vec<NodeId> = Vec::new();
    while p.next_type() == TokenType::DOT {
        let qualifier = p.parse_id_var_default()?;
        let Some(qualifier) = qualifier.filter(|_| p.match_(TokenType::DOT)) else {
            return Ok(None);
        };
        parts.push(qualifier);
    }

    let anonymous = !parts.is_empty() || p.curr_type() == TokenType::IDENTIFIER;
    let call = p.parse_function(anonymous, false, !parts.is_empty())?;
    let Some(mut call) = call.filter(|_| p.match_(TokenType::R_PAREN)) else {
        return Ok(None);
    };
    if !parts.is_empty() {
        parts.push(call);
        let mut parts = parts.into_iter();
        if let Some(first) = parts.next() {
            call = parts.fold(first, |this, expression| {
                let pairs = [("this", this.into()), ("expression", expression.into())];
                p.ast.create(Kind::Dot, pairs)
            });
        }
    }
    p.expression(Kind::TableFromRows, [("this", call.into())])
        .map(Some)
}

// py: parsers/teradata.py::TeradataParser._parse_function
fn parse_function(p: &mut Parser, anonymous: bool, optional: bool, any_token: bool) -> Res {
    if optional && conversion_follows(p)? {
        let name = p.curr_upper();
        if p.curr_type() == TokenType::IDENTIFIER {
            return Ok(None);
        }
        if p.prev_type() != TokenType::DOT {
            let token_type = p.curr_type();
            let kind = match name.as_str() {
                "CURDATE" => Some(Kind::CurrentDate),
                "CURTIME" => Some(Kind::CurrentTime),
                _ => p
                    .flags
                    .no_paren_functions
                    .iter()
                    .find(|(token, _)| *token == token_type)
                    .map(|&(_, kind)| kind),
            };
            if let Some(kind) = kind {
                p.advance();
                return p.expression(kind, []).map(Some);
            }
            if name == "DATE" {
                return Ok(None);
            }
        }

        let attribute = p.token(p.index + 2).text.to_uppercase();
        if CONVERSION_ATTRIBUTES.contains(&attribute.as_str())
            || (p
                .class
                .entry(|flags| flags.functions, name.as_str())
                .is_none()
                && p.class
                    .entry(|flags| flags.function_parsers, name.as_str())
                    .is_none())
        {
            return Ok(None);
        }
    }
    p.parse_function_base(anonymous, optional, any_token)
}

// py: parsers/teradata.py::TeradataParser._conversion_follows
fn conversion_follows(p: &mut Parser) -> Res<bool> {
    if p.next_type() != TokenType::L_PAREN {
        return Ok(false);
    }
    let index = p.index;
    p.advance_by(2);
    let follows = if p.peek_texts(&CONVERSION_ATTRIBUTES) {
        // Attribute keywords can also be function names, e.g. f(TITLE(x)).
        p.next_type() != TokenType::L_PAREN
    } else {
        peek_conversion_type(p)
            && p.try_parse(false, Option::is_some, parse_conversion_items)?
                .is_some()
    };
    p.retreat(index);
    Ok(follows)
}

fn conversion_params(name: &str) -> Option<usize> {
    CONVERSION_TYPES
        .iter()
        .find(|(key, _)| *key == name)
        .map(|&(_, params)| params)
}

fn peek_conversion_type(p: &Parser) -> bool {
    p.has_curr()
        && p.curr_type() != TokenType::STRING
        && conversion_params(&p.curr_upper()).is_some()
}

// py: parsers/teradata.py::TeradataParser._parse_conversion_type
fn parse_conversion_type(p: &mut Parser) -> Res {
    let index = p.index;
    if p.next_type() == TokenType::L_PAREN {
        // Only a literal precision, scale or length counts here.
        let max_params = conversion_params(&p.curr_upper()).unwrap_or(0);
        p.advance_by(2);
        let mut closed = false;
        for _ in 0..max_params {
            if !p.match_(TokenType::NUMBER)
                || !p.prev_text().chars().all(|c| c.is_ascii_digit())
            {
                return Ok(None);
            }
            if p.match_(TokenType::R_PAREN) {
                closed = true;
                break;
            }
            if !p.match_(TokenType::COMMA) {
                return Ok(None);
            }
        }
        if !closed {
            return Ok(None);
        }
        p.retreat(index);
    }
    p.parse_types(false, false, false, false)
}

type Items = Vec<(String, NodeId)>;

// py: parsers/teradata.py::TeradataParser._parse_conversion_items
fn parse_conversion_items(p: &mut Parser) -> Res<Option<Items>> {
    let mut items: Items = Vec::new();
    loop {
        let (key, value) = if p.match_texts(&CONVERSION_ATTRIBUTES) {
            let key = p.prev_upper();
            let value = if key == "NAMED" {
                let tokens = TokenSet::new(&[TokenType::VAR, TokenType::STRING]);
                p.parse_id_var(false, Some(tokens))?
                    .filter(|&v| p.ast.is(v, Kind::Identifier))
            } else {
                p.parse_string()?
                    .filter(|&v| key != "TITLE" || p.ast.is_string(v))
            };
            (key, value)
        } else if peek_conversion_type(p) {
            let value = parse_conversion_type(p)?.filter(|&v| p.ast.is(v, Kind::DataType));
            ("TYPE".to_owned(), value)
        } else {
            return Ok(None);
        };
        let Some(value) = value else {
            return Ok(None);
        };
        if items.iter().any(|(existing, _)| *existing == key) {
            return Ok(None);
        }
        items.push((key, value));
        if !p.match_(TokenType::COMMA) {
            break;
        }
    }
    Ok(p.match_(TokenType::R_PAREN).then_some(items))
}

// py: parsers/teradata.py::TeradataParser._parse_type
fn parse_type(p: &mut Parser, parse_interval: bool, fallback_to_identifier: bool) -> Res {
    let mut this = p.parse_type_base(parse_interval, fallback_to_identifier)?;
    while this.is_some() && p.match_(TokenType::L_PAREN) {
        let index = p.index - 1;
        let Some(items) = p.try_parse(false, Option::is_some, parse_conversion_items)? else {
            if p.peek_texts(&CONVERSION_ATTRIBUTES) {
                p.raise_error("Invalid Teradata conversion attribute")?;
            }
            p.retreat(index);
            break;
        };
        let get = |key: &str| items.iter().find(|(k, _)| k == key).map(|&(_, v)| v);
        let (to, format) = (get("TYPE"), get("FORMAT"));
        if let Some(to) = to {
            let numeric = p.ast.is_type(to, helpers::NUMERIC_TYPES);
            let node = if format.is_some() || !numeric {
                let pairs = [
                    ("this", this.into()),
                    ("to", to.into()),
                    ("format", format.into()),
                ];
                p.expression(Kind::TeradataConversion, pairs)?
            } else {
                p.expression(Kind::Cast, [("this", this.into()), ("to", to.into())])?
            };
            this = Some(node);
        } else if let Some(format) = format {
            let pairs = [("this", this.into()), ("format", format.into())];
            this = Some(p.expression(Kind::FormatPhrase, pairs)?);
        }
        if let Some(title) = get("TITLE") {
            let pairs = [("this", this.into()), ("title", title.into())];
            this = Some(p.expression(Kind::TeradataTitle, pairs)?);
        }
        if let Some(alias) = get("NAMED") {
            let pairs = [("this", this.into()), ("alias", alias.into())];
            this = Some(p.expression(Kind::TeradataNamed, pairs)?);
        }
        this = p.parse_column_ops(this)?;
    }
    Ok(this)
}

// py: parsers/teradata.py::TeradataParser._parse_projections
fn parse_projections(p: &mut Parser) -> Res<(Vec<NodeId>, Option<Vec<NodeId>>)> {
    let (mut projections, exclude) = p.parse_projections_base()?;
    for projection in &mut projections {
        let alias = Some(*projection).filter(|&n| {
            p.ast.is(n, Kind::Alias) && !p.ast.is(n, Kind::TeradataNamed)
        });
        let Some(mut this) = (match alias {
            Some(alias) => p.ast.child(alias, "this"),
            None => Some(*projection),
        }) else {
            continue;
        };
        let mut node = this;
        let mut named_alias = None;
        while p.ast.is_any(
            node,
            &[
                Kind::FormatPhrase,
                Kind::TeradataTitle,
                Kind::TeradataNamed,
            ],
        ) {
            let Some(child) = p.ast.child(node, "this") else {
                break;
            };
            if p.ast.is(node, Kind::TeradataNamed)
                && let Some(name) = p.ast.child(node, "alias")
            {
                if alias.is_some() || named_alias.is_some() {
                    let comments = p.ast.pop_comments(name);
                    p.ast.add_comments(child, &comments, false);
                }
                named_alias = named_alias.or(Some(name));
                let comments = p.ast.pop_comments(node);
                p.ast.add_comments(child, &comments, false);
                if node == this {
                    this = child;
                }
                p.ast.replace(node, child);
            }
            node = child;
        }
        if let Some(name) = named_alias {
            match alias {
                Some(alias) => p.ast.set(alias, "this", this),
                None => {
                    let pairs = [("this", this.into()), ("alias", name.into())];
                    *projection = p.expression(Kind::Alias, pairs)?;
                }
            }
        }
    }
    Ok((projections, exclude))
}

// py: parsers/teradata.py::TeradataParser._parse_window
fn parse_window(p: &mut Parser, this: Option<NodeId>, alias: bool) -> Res {
    let window = p.parse_window_base(this, alias)?;
    // Unlike ANSI, Teradata window aggregates with ORDER BY and no ROWS clause span the
    // whole partition
    if let Some(node) = window
        && p.ast.is(node, Kind::Window)
        && p.ast.get(node, "order").truthy()
        && !p.ast.get(node, "spec").truthy()
        && is_window_aggregate(&p.ast, node)
    {
        let pairs = [
            ("kind", "ROWS".into()),
            ("start", "UNBOUNDED".into()),
            ("start_side", "PRECEDING".into()),
            ("end", "UNBOUNDED".into()),
            ("end_side", "FOLLOWING".into()),
        ];
        let spec = p.ast.create(Kind::WindowSpec, pairs);
        p.ast.set(node, "spec", spec);
    }
    Ok(window)
}

// py: parsers/teradata.py::TeradataParser.SET_PARSERS
// py: parsers/teradata.py::TeradataParser._parse_query_band
pub(crate) fn parse_query_band(p: &mut Parser) -> Res {
    p.match_(TokenType::EQ);
    let band = match p.match_text_seq(&["NONE"]) {
        true => Some(p.ast.create(Kind::Var, [("this", "NONE".into())])),
        false => p.parse_string()?,
    };
    let update = p.match_text_seq(&["UPDATE"]);
    p.match_text_seq(&["FOR"]);
    let scope = if p.match_text_seq(&["SESSION", "VOLATILE"]) {
        Value::from("SESSION VOLATILE")
    } else if p.match_texts(&["SESSION", "TRANSACTION"]) {
        Value::from(p.prev_upper())
    } else {
        Value::None
    };
    let pairs = [
        ("this", band.into()),
        ("scope", scope),
        ("update", update.into()),
    ];
    p.expression(Kind::QueryBand, pairs).map(Some)
}
