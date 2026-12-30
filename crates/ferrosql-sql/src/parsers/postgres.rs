use super::arg;
use super::{
    FunctionFn, Key, ParseFn, ParserPort, RangeFn, Table, column_unit_trunc, formatted_time,
    from_args,
};
use crate::ast::nodes;
use crate::ast::{DType, FROM_POSTGRES, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::errors::SqlglotError;
use crate::expressions::Name;
use crate::helper::is_int;
use crate::not_ported;
use crate::optimizer::annotate_types::inferred_type;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::{Token, TokenType};

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_build_extract",
        "_parse_convert",
        "_parse_function_parameter",
        "_parse_generated_as_identity",
        "_parse_hex_string",
        "_parse_interval_span",
        "_parse_primary_key",
        "_parse_unique",
        "_parse_user_defined_type",
    ],
    hooks,
    parser,
    function,
    range,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.functions.build_extract = build_extract;
    hooks.functions.parse_convert = parse_convert;
    hooks.functions.parse_function_call = parse_function_call;
    hooks.expr.parse_interval_span = parse_interval_span;
    hooks.expr.parse_operator_entry = parse_operator_entry;
    hooks.primary.parse_function_parameter = parse_function_parameter;
    hooks.primary.parse_hex_string = parse_hex_string;
    hooks.ddl.parse_generated_as_identity = parse_generated_as_identity;
    hooks.ddl.parse_primary_key = parse_primary_key;
    hooks.ddl.parse_unique = parse_unique;
    hooks.types.parse_user_defined_type = parse_user_defined_type;
}

// py: parsers/postgres.py::PostgresParser.PROPERTY_PARSERS
// py: parsers/postgres.py::PostgresParser.PLACEHOLDER_PARSERS
// py: parsers/postgres.py::PostgresParser.NO_PAREN_FUNCTION_PARSERS
// py: parsers/postgres.py::PostgresParser.FUNCTION_PARSERS
// py: parsers/postgres.py::PostgresParser.UNARY_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Property, Key::Str("TABLESPACE")) => |p| {
            let this = p.parse_id_var_default()?;
            node!(p, Kind::TableSpaceProperty, this).map(Some)
        },
        (Table::Property, Key::Str("SET")) => |p| {
            let this = p.parse_set(false, false)?;
            node!(p, Kind::SetConfigProperty, this).map(Some)
        },
        (Table::Statement, Key::Token(TokenType::END)) => |p| p.parse_commit_or_rollback(),
        (Table::Placeholder, Key::Token(TokenType::PLACEHOLDER)) => {
            |p| node!(p, Kind::Placeholder, jdbc = true).map(Some)
        }
        (Table::Placeholder, Key::Token(TokenType::MOD)) => parse_query_parameter,
        (Table::NoParenFunction, Key::Str("VARIADIC")) => |p| {
            let this = p.parse_bitwise()?;
            node!(p, Kind::Variadic, this).map(Some)
        },
        (Table::FunctionParser, Key::Str("DATE_PART")) => |p| {
            let part = p.parse_assignment()?;
            parse_date_part(p, part)
        },
        (Table::FunctionParser, Key::Str("JSON_AGG")) => |p| {
            let this = p.parse_lambda(false)?;
            let order = p.parse_order(None, false, true)?;
            node!(p, Kind::JSONArrayAgg, this, order).map(Some)
        },
        (Table::FunctionParser, Key::Str("JSONB_EXISTS")) => parse_jsonb_exists,
        (Table::FunctionParser, Key::Str("JSON_VALUE")) => |p| p.parse_json_value(false),
        (Table::FunctionParser, Key::Str("STRING_AGG")) => |p| {
            let this = p.parse_string_agg()?;
            if let Some(node) = this {
                p.ast.set(node, "null_separator_is_empty", true);
            }
            Ok(this)
        },
        (Table::Unary, Key::Token(TokenType::PLUS)) => |p| {
            let this = p.parse_unary()?;
            node!(p, Kind::Pos, this).map(Some)
        },
        (Table::Unary, Key::Token(TokenType::AT_SIGN)) => |p| {
            let this = p.parse_term(true)?;
            node!(p, Kind::Abs, this).map(Some)
        },
        // `~` is remapped to RLIKE, which is also the binary REGEXP LIKE operator.
        (Table::Unary, Key::Token(TokenType::RLIKE)) => |p| {
            let this = p.parse_unary()?;
            node!(p, Kind::BitwiseNot, this).map(Some)
        },
        _ => return None,
    })
}

// py: parsers/postgres.py::PostgresParser.RANGE_PARSERS
fn range(token: TokenType) -> Option<RangeFn> {
    match token {
        TokenType::DAT => Some(|p, this| {
            let target = p.parse_bitwise()?;
            // `[this]` even without a left operand: the list `[None]` passes validation
            let expressions = Value::List(vec![this.into()]);
            node!(p, Kind::MatchAgainst, this = target, expressions).map(Some)
        }),
        _ => None,
    }
}

// py: parsers/postgres.py::PostgresParser.BITWISE
// py: parsers/postgres.py::PostgresParser.JSON_OPERATORS
/// Bitwise and JSON operators; the operator is the previous token.
fn parse_operator_entry(p: &mut Parser, this: Option<NodeId>) -> Res {
    let operator = p.prev_type();
    let rhs = p.parse_term(true)?;
    let pair = [("this", this.into()), ("expression", rhs.into())];
    let kind = match operator {
        TokenType::LT_EQ_GT => {
            return node!(p, Kind::Operator, operator = "<=>", this, expression = rhs).map(Some);
        }
        TokenType::ARROW => return json_arrow(p, Kind::JSONExtract, this, rhs),
        TokenType::DARROW => return json_arrow(p, Kind::JSONExtractScalar, this, rhs),
        TokenType::HASH_ARROW => Kind::JSONBExtract,
        TokenType::DHASH_ARROW => Kind::JSONBExtractScalar,
        TokenType::PLACEHOLDER => Kind::JSONBContainsTopKey,
        _ => return Err(not_ported("parser.py::Parser.JSON_OPERATORS")),
    };
    p.expression(kind, pair).map(Some)
}

fn json_arrow(p: &mut Parser, kind: Kind, this: Option<NodeId>, path: Option<NodeId>) -> Res {
    let strict = p.flags.json_arrows_require_json_type;
    let node = match (this, path) {
        (Some(this), Some(path)) => {
            helpers::build_json_extract_path(&mut p.ast, &[this, path], kind, true, strict, None)?
        }
        _ => make!(p.ast, kind, this),
    };
    p.validate_expression(node, None).map(Some)
}

fn sha_digest(p: &mut Parser, args: Vec<NodeId>, length: &str) -> Res<NodeId> {
    let length = p.ast.number(length);
    Ok(make!(p.ast, Kind::SHA2Digest, this = arg(&args, 0), length))
}

fn json_extract_path(p: &mut Parser, kind: Kind, args: &[NodeId]) -> Res<NodeId> {
    helpers::build_json_extract_path(&mut p.ast, args, kind, true, false, None)
}

// PostgreSQL 17 `random(min, max)` is a range, which sqlglot reads as a seed.
fn parse_function_call(
    p: &mut Parser,
    anonymous: bool,
    optional_parens: bool,
    any_token: bool,
) -> Res {
    let node = p.parse_function_call_base(anonymous, optional_parens, any_token)?;
    let Some(id) = node.filter(|&id| p.ast.is(id, Kind::Rand)) else {
        return Ok(node);
    };
    let (Some(min), Some(max)) = (p.ast.child(id, "this"), p.ast.child(id, "lower")) else {
        return Ok(node);
    };
    // Keeps both bounds; an engine without the range form rejects it.
    let comments = p.ast.pop_comments(id);
    let call = helpers::anonymous(&mut p.ast, "RANDOM", vec![min, max].into());
    p.ast.add_comments(call, &comments, false);
    Ok(Some(call))
}

// py: parsers/postgres.py::PostgresParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ARRAY_AGG" => positional!(ArrayAgg, ["this": 0], ["null_on_empty"]),
        "ARRAY_PREPEND" => positional!(ArrayPrepend, ["this": 1, "expression": 0], []),
        "DATE_TRUNC" => |p, args| {
            Ok(column_unit_trunc(p, &args)
                .unwrap_or_else(|| helpers::build_timestamp_trunc(&mut p.ast, &args)))
        },
        "DIV" => |p, args| {
            let div = make!(
                p.ast,
                Kind::IntDiv,
                this = arg(&args, 0),
                expression = arg(&args, 1)
            );
            Ok(p.ast.cast(div, &Value::DType(DType::DECIMAL), &[], false)?)
        },
        "GENERATE_SERIES" => build_generate_series,
        "GET_BIT" => positional!(Getbit, ["this": 0, "expression": 1], ["zero_is_msb"]),
        "JSON_EXTRACT_PATH" => |p, args| json_extract_path(p, Kind::JSONExtract, &args),
        "JSON_EXTRACT_PATH_TEXT" => |p, args| json_extract_path(p, Kind::JSONExtractScalar, &args),
        "LENGTH" => positional!(Length, ["this": 0, "encoding": 1], []),
        "LIKE" => |p, args| Ok(helpers::build_like(&mut p.ast, &args, Kind::Like, false)),
        "MAKE_INTERVAL" => build_make_interval,
        "REGEXP_REPLACE" => build_regexp_replace,
        "TO_CHAR" => |p, args| {
            let formatted = formatted_time(p, &args, Kind::TimeToStr);
            p.ast[formatted].meta.insert(FROM_POSTGRES.into(), true);
            Ok(formatted)
        },
        "TO_DATE" => |p, args| Ok(formatted_time(p, &args, Kind::StrToDate)),
        "TO_TIMESTAMP" => |p, args| {
            // TO_TIMESTAMP accepts either a single double argument or (text, text)
            Ok(match args.len() {
                1 => from_args(p, Kind::UnixToTime, args),
                _ => formatted_time(p, &args, Kind::StrToTime),
            })
        },
        "SHA256" => |p, args| sha_digest(p, args, "256"),
        "SHA384" => |p, args| sha_digest(p, args, "384"),
        "SHA512" => |p, args| sha_digest(p, args, "512"),
        "LEVENSHTEIN_LESS_EQUAL" => build_levenshtein_less_equal,
        "JSON_OBJECT_AGG" => |p, args| Ok(make!(p.ast, Kind::JSONObjectAgg, expressions = args)),
        "WIDTH_BUCKET" => |p, args| {
            Ok(match args.len() {
                2 => {
                    make!(
                        p.ast,
                        Kind::WidthBucket,
                        this = arg(&args, 0),
                        threshold = arg(&args, 1)
                    )
                }
                _ => from_args(p, Kind::WidthBucket, args),
            })
        },
        "UUID" => |p, args| match args.first() {
            Some(&this) => Ok(p.ast.cast(this, &Value::DType(DType::UUID), &[], true)?),
            None => Ok(make!(p.ast, Kind::Uuid)),
        },
        _ => return None,
    })
}

const MAKE_INTERVAL_KWARGS: [(&str, &str); 7] = [
    ("years", "year"),
    ("months", "month"),
    ("weeks", "week"),
    ("days", "day"),
    ("hours", "hour"),
    ("mins", "minute"),
    ("secs", "second"),
];

// py: parsers/postgres.py::_build_make_interval
fn build_make_interval(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let node = make!(p.ast, Kind::MakeInterval);
    for (&(key, _), &value) in Kind::MakeInterval.info().arg_types.iter().zip(&args) {
        let mut name = key;
        if p.ast.is(value, Kind::Kwarg)
            && let Some(this) = p.ast.child(value, "this")
        {
            let given = p.ast.name(this).to_lowercase();
            if let Some((_, mapped)) = MAKE_INTERVAL_KWARGS.iter().find(|e| e.0 == given) {
                name = mapped;
            }
        }
        p.ast.set(node, name, value);
    }
    Ok(node)
}

// py: parsers/postgres.py::SIMPLE_INTERVAL_RE
/// Whether `text` is a number followed by a unit word.
fn is_simple_interval(text: &str) -> bool {
    let digits = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let rest = text.trim_start();
    let rest = if let Some(fraction) = rest.strip_prefix('.') {
        let length = digits(fraction);
        if length == 0 {
            return false;
        }
        &fraction[length..]
    } else {
        let rest = rest.strip_prefix(['+', '-']).unwrap_or(rest).trim_start();
        let length = digits(rest);
        if length == 0 {
            return false;
        }
        let rest = &rest[length..];
        match rest.strip_prefix('.') {
            Some(fraction) => &fraction[digits(fraction)..],
            None => rest,
        }
    };
    let unit = rest.trim();
    !unit.is_empty() && unit.chars().all(|c| c.is_ascii_alphabetic())
}

// py: parsers/postgres.py::_build_generate_series
fn build_generate_series(p: &mut Parser, mut args: Vec<NodeId>) -> Res<NodeId> {
    // Normalize simple interval strings for transpilation, preserving other step expressions.
    if let Some(step) = args.get_mut(2)
        && p.ast.is_string(*step)
        && is_simple_interval(p.ast.name(*step))
    {
        let text = format!("INTERVAL {}", p.ast.name(*step));
        let interval = helpers::maybe_parse(&mut p.ast, &text)?;
        let fraction = p
            .ast
            .child(interval, "this")
            .is_some_and(|this| p.ast.name(this).contains('.'));
        p.ast
            .set(interval, "fraction_in_string", fraction.then_some(true));
        *step = interval;
    }
    Ok(from_args(p, Kind::ExplodingGenerateSeries, args))
}

// py: parsers/postgres.py::_build_regexp_replace
fn build_regexp_replace(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    // Only a statically non-integer last argument can be the flags; the others may be columns.
    let mut replace = None;
    if args.len() > 3
        && let Some((&last, rest)) = args.split_last()
        && !is_int(p.ast.name(last))
        && helpers::TEXT_TYPES.contains(&inferred_type(&mut p.ast, last, &p.dialect)?)
    {
        let node = from_args(p, Kind::RegexpReplace, rest.to_vec());
        p.ast.set(node, "modifiers", last);
        replace = Some(node);
    }
    let replace = match replace {
        Some(node) => node,
        None => from_args(p, Kind::RegexpReplace, args),
    };
    p.ast.set(replace, "single_replace", true);
    Ok(replace)
}

// py: parsers/postgres.py::_build_levenshtein_less_equal
fn build_levenshtein_less_equal(p: &mut Parser, mut args: Vec<NodeId>) -> Res<NodeId> {
    // max_dist is the last argument of both signatures
    let Some(max_dist) = args.pop() else {
        return Err(SqlglotError::Value("pop from empty list".to_owned()));
    };
    Ok(make!(
        p.ast,
        Kind::Levenshtein,
        this = arg(&args, 0),
        expression = arg(&args, 1),
        ins_cost = arg(&args, 2),
        del_cost = arg(&args, 3),
        sub_cost = arg(&args, 4),
        max_dist
    ))
}

// py: parsers/postgres.py::PostgresParser._parse_hex_string
fn parse_hex_string(p: &mut Parser, token: &Token) -> Res<NodeId> {
    let text = p.find_sql(token, token);
    let node = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        // Underscores are allowed between digits and after the prefix.
        Some(digits) => match super::hex_to_decimal(&ungrouped(digits)) {
            Some(value) => p.ast.number(&value),
            None => {
                let message = "invalid literal for int() with base 16";
                return Err(SqlglotError::Value(message.to_owned()));
            }
        },
        None => make!(
            p.ast,
            Kind::HexString,
            this = token.text.as_str(),
            is_bit = true
        ),
    };
    p.finish_at(node, token, Vec::new())
}

/// The digits without grouping underscores, or unchanged where they are invalid.
fn ungrouped(digits: &str) -> String {
    let body = digits.strip_prefix('_').unwrap_or(digits);
    let grouped = !body.starts_with('_') && !body.ends_with('_') && !body.contains("__");
    match grouped {
        true => body.replace('_', ""),
        false => digits.to_owned(),
    }
}

/// The mode keywords a function parameter can start with.
// py: parsers/postgres.py::PostgresParser.ARG_MODE_TOKENS
const ARG_MODE_TOKENS: [TokenType; 4] = [
    TokenType::IN,
    TokenType::OUT,
    TokenType::INOUT,
    TokenType::VARIADIC,
];

/// `IN`, `OUT`, `INOUT` or `VARIADIC` when it is a mode and not the parameter's name.
// py: parsers/postgres.py::PostgresParser._parse_parameter_mode
fn parse_parameter_mode(p: &mut Parser) -> Res<Option<TokenType>> {
    let mode = p.curr_type();
    if !ARG_MODE_TOKENS.contains(&mode) || !p.has_next() {
        return Ok(None);
    }
    // `MODE TYPE`: the keyword is the parameter name, as in "out INT"
    let followed_by_builtin_type = p.try_parse(true, Option::is_some, |p| {
        p.advance();
        p.parse_types(false, false, false, false)
    })?;
    if followed_by_builtin_type.is_some() {
        return Ok(None);
    }
    // `MODE NAME TYPE`: the keyword is a mode, as in "OUT x INT"
    if !p.flags.id_var_tokens.contains(p.next_type()) {
        return Ok(None);
    }
    let followed_by_any_type = p.try_parse(true, Option::is_some, |p| {
        p.advance_by(2);
        p.parse_types(false, false, true, false)
    })?;
    Ok(followed_by_any_type.map(|_| mode))
}

// py: parsers/postgres.py::PostgresParser._create_mode_constraint
fn create_mode_constraint(p: &mut Parser, mode: TokenType) -> Res<NodeId> {
    let input = matches!(mode, TokenType::IN | TokenType::INOUT);
    let output = matches!(mode, TokenType::OUT | TokenType::INOUT);
    node!(
        p,
        Kind::InOutColumnConstraint,
        input_ = input,
        output,
        variadic = mode == TokenType::VARIADIC
    )
}

// py: parsers/postgres.py::PostgresParser._parse_function_parameter
fn parse_function_parameter(p: &mut Parser) -> Res {
    let mode = parse_parameter_mode(p)?;
    if mode.is_some() {
        p.advance();
    }
    let name = p.parse_id_var_default()?;
    let column_def = p.parse_column_def(name, false)?;
    if let (Some(mode), Some(column_def)) = (mode, column_def) {
        let constraint = create_mode_constraint(p, mode)?;
        let mut constraints = vec![constraint];
        constraints.extend(nodes(&p.ast, column_def, "constraints"));
        p.ast.set(column_def, "constraints", constraints);
    }
    Ok(column_def)
}

// py: parsers/postgres.py::PostgresParser._parse_query_parameter
fn parse_query_parameter(p: &mut Parser) -> Res {
    let this = match p.peek(TokenType::L_PAREN) {
        true => p.parse_wrapped(false, |p| p.parse_id_var_default())?,
        false => None,
    };
    p.match_text_seq(&["S"]);
    node!(p, Kind::Placeholder, this).map(Some)
}

// py: parsers/postgres.py::ISO_INTERVAL_RE
/// Splits an ISO-8601 duration into (is time, number, unit letter).
fn iso_interval(text: &str) -> Option<(bool, &str, char)> {
    let rest = text.strip_prefix('P')?;
    let (time, rest) = match rest.strip_prefix('T') {
        Some(rest) => (true, rest),
        None => (false, rest),
    };
    let unit = rest.chars().next_back().filter(char::is_ascii_uppercase)?;
    let value = &rest[..rest.len() - 1];
    let unsigned = value.strip_prefix('-').unwrap_or(value);
    let (whole, fraction) = match unsigned.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (unsigned, None),
    };
    let digits = |s: &str| s.bytes().all(|c| c.is_ascii_digit());
    let valid = digits(whole)
        && fraction.is_none_or(digits)
        && (!whole.is_empty() || fraction.is_some_and(|f| !f.is_empty()));
    valid.then_some((time, value, unit))
}

/// Plain decimal text, with leading zeros of the whole part removed.
fn decimal_text(value: &str) -> String {
    let (sign, unsigned) = match value.strip_prefix('-') {
        Some(unsigned) => ("-", unsigned),
        None => ("", value),
    };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let whole = match whole.trim_start_matches('0') {
        "" => "0",
        whole => whole,
    };
    match fraction {
        "" => format!("{sign}{whole}"),
        fraction => format!("{sign}{whole}.{fraction}"),
    }
}

// py: parsers/postgres.py::PostgresParser._parse_interval_span
fn parse_interval_span(p: &mut Parser, this: NodeId, parse_function_unit: bool) -> Res {
    const UNITS: [&str; 6] = ["YEAR", "MONTH", "DAY", "HOUR", "MINUTE", "SECOND"];
    if p.ast.is_string(this) && p.ast.name(this).starts_with('P') && !p.peek_texts(&UNITS) {
        let name = p.ast.name(this).to_owned();
        if let Some((time, value, unit)) = iso_interval(&name)
            && if time { "HMS" } else { "YMWD" }.contains(unit)
        {
            let value = decimal_text(value);
            let fraction = value.contains('.').then_some(true);
            let unit = match unit == 'M' && !time {
                true => "MONTH".to_owned(),
                false => unit.to_string(),
            };
            let literal = p.ast.string(&value);
            let unit = p.ast.var(Name::Str(&unit))?;
            return node!(
                p,
                Kind::Interval,
                this = literal,
                unit,
                fraction_in_string = fraction
            )
            .map(Some);
        }
    }
    p.parse_interval_span_base(this, parse_function_unit)
}

// py: parsers/postgres.py::PostgresParser._parse_date_part
pub(super) fn parse_date_part(p: &mut Parser, part: Option<NodeId>) -> Res {
    p.match_(TokenType::COMMA);
    let mut part = part;
    if let Some(node) = part
        && p.ast.is_string(node)
    {
        let name = p.ast.name(node);
        if !name.ends_with('\n') && crate::dialects::is_safe_identifier(name) {
            let name = name.to_uppercase();
            part = Some(p.ast.var(Name::Str(&name))?);
        }
    }
    let value = p.parse_assignment()?;
    let extract = p.build_extract(part, value)?;
    p.ast.set(extract, "date_part", true);
    Ok(Some(extract))
}

// py: parsers/postgres.py::PostgresParser._build_extract
fn build_extract(p: &mut Parser, part: Option<NodeId>, value: Option<NodeId>) -> Res<NodeId> {
    let extract = p.build_extract_base(part, value)?;
    if let Some(part) = part
        && p.ast.is_any(part, &[Kind::Var, Kind::Literal])
    {
        let name = p.ast.name(part).to_uppercase();
        if name == "DOW" || name == "DOY" {
            p.ast.set(extract, "uses_session_timezone", true);
            if name == "DOW" {
                p.ast.set(extract, "zero_based_dow", true);
            }
        }
    }
    Ok(extract)
}

// py: parsers/postgres.py::PostgresParser._parse_convert
fn parse_convert(p: &mut Parser, _strict: bool, _safe: Option<bool>) -> Res {
    let args = p.parse_csv(|p| p.parse_assignment())?;
    let node = make!(
        p.ast,
        Kind::ConvertToCharset,
        this = arg(&args, 0),
        source = arg(&args, 1),
        dest = arg(&args, 2)
    );
    p.validate_expression(node, Some(args.len())).map(Some)
}

// py: parsers/postgres.py::PostgresParser._parse_unique
fn parse_unique(p: &mut Parser) -> Res<NodeId> {
    let nulls = Value::Bool(p.match_text_seq(&["NULLS", "NOT", "DISTINCT"]));
    let this = p.parse_schema(None)?;
    let include = p.parse_index_params()?;
    let options = p.parse_key_constraint_options()?;
    node!(
        p,
        Kind::UniqueColumnConstraint,
        nulls,
        this,
        include,
        options
    )
}

// py: parsers/postgres.py::PostgresParser._parse_primary_key
fn parse_primary_key(
    p: &mut Parser,
    wrapped_optional: bool,
    in_props: bool,
    named_primary_key: bool,
) -> Res<NodeId> {
    let this = p.parse_primary_key_base(wrapped_optional, in_props, named_primary_key)?;
    if p.ast.is(this, Kind::PrimaryKeyColumnConstraint) {
        let include = p.parse_index_params()?;
        p.ast.set(this, "include", include);
        let mut options = p.ast.get(this, "options").items().to_vec();
        if let Value::List(more) = p.parse_key_constraint_options()? {
            options.extend(more);
        }
        p.ast.set(this, "options", Value::List(options));
    }
    Ok(this)
}

// py: parsers/postgres.py::PostgresParser._parse_jsonb_exists
fn parse_jsonb_exists(p: &mut Parser) -> Res {
    let this = p.parse_bitwise()?;
    let path = match p.match_(TokenType::COMMA) {
        true => {
            let path = p.parse_bitwise()?;
            p.to_json_path(path)?
        }
        false => None,
    };
    node!(p, Kind::JSONBExists, this, path).map(Some)
}

// py: parsers/postgres.py::PostgresParser._parse_generated_as_identity
fn parse_generated_as_identity(p: &mut Parser) -> Res<NodeId> {
    let this = p.parse_generated_as_identity_base()?;
    if !p.match_text_seq(&["STORED"]) {
        return Ok(this);
    }
    let expression = p.ast.get(this, "expression").clone();
    node!(p, Kind::ComputedColumnConstraint, this = expression)
}

// py: parsers/postgres.py::PostgresParser._parse_user_defined_type
fn parse_user_defined_type(p: &mut Parser, identifier: NodeId) -> Res<NodeId> {
    let mut udt = identifier;
    while p.match_(TokenType::DOT) {
        if let Some(part) = p.parse_id_var_default()? {
            udt = make!(p.ast, Kind::Dot, this = udt, expression = part);
        }
    }
    Ok(make!(
        p.ast,
        Kind::DataType,
        this = DType::USERDEFINED,
        kind = udt
    ))
}
