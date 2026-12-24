//! Port of `sqlglot/parsers/spark2.py`.

use super::hive::{arg, of_date, of_first};
use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::expressions::{Name, TypeMapping};
use crate::parser::statement::SelectArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_statement",
        "_parse_equality",
        "_parse_range_rhs",
        "_parse_property",
        "_parse_drop_column",
        "_pivot_column_names",
    ],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.statement.parse_statement = parse_statement;
    hooks.expr.parse_equality = parse_equality;
    hooks.expr.parse_range_rhs = parse_range_rhs;
    hooks.ddl.parse_property = parse_property;
    hooks.ddl.parse_drop_column = parse_drop_column;
    hooks.query.pivot_column_names = pivot_column_names;
}

// py: parsers/spark2.py::Spark2Parser.UNARY_PARSERS
// py: parsers/spark2.py::Spark2Parser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Unary, Key::Token(TokenType::PLUS)) => parse_unary_plus,
        (Table::FunctionParser, Key::Str("AND")) => |p| parse_connector_function(p, Kind::And),
        (Table::FunctionParser, Key::Str("OR")) => |p| parse_connector_function(p, Kind::Or),
        (Table::FunctionParser, Key::Str("APPROX_PERCENTILE")) => {
            |p| super::hive::parse_distinct_arg_function(p, Kind::ApproxQuantile, 0)
        }
        (Table::FunctionParser, Key::Str("BROADCAST")) => |p| parse_join_hint(p, "BROADCAST"),
        (Table::FunctionParser, Key::Str("BROADCASTJOIN")) => {
            |p| parse_join_hint(p, "BROADCASTJOIN")
        }
        (Table::FunctionParser, Key::Str("MAPJOIN")) => |p| parse_join_hint(p, "MAPJOIN"),
        (Table::FunctionParser, Key::Str("MERGE")) => |p| parse_join_hint(p, "MERGE"),
        (Table::FunctionParser, Key::Str("SHUFFLEMERGE")) => {
            |p| parse_join_hint(p, "SHUFFLEMERGE")
        }
        (Table::FunctionParser, Key::Str("MERGEJOIN")) => |p| parse_join_hint(p, "MERGEJOIN"),
        (Table::FunctionParser, Key::Str("SHUFFLE_HASH")) => {
            |p| parse_join_hint(p, "SHUFFLE_HASH")
        }
        (Table::FunctionParser, Key::Str("SHUFFLE_REPLICATE_NL")) => {
            |p| parse_join_hint(p, "SHUFFLE_REPLICATE_NL")
        }
        _ => return None,
    })
}

// py: parser.py::Parser._parse_join_hint
fn parse_join_hint(p: &mut Parser, name: &str) -> Res {
    let args = p.parse_csv(|p| p.parse_table(Default::default()))?;
    p.expression(
        Kind::JoinHint,
        [("this", name.into()), ("expressions", args.into())],
    )
    .map(Some)
}

// py: parser.py::Parser._parse_connector_function
fn parse_connector_function(p: &mut Parser, connector: Kind) -> Res {
    let args = p.parse_function_args(false)?;
    if args.is_empty() {
        p.raise_error("Expected at least one argument")?;
    }
    let condition = match connector {
        Kind::Or => p.ast.or_(&args, false, true)?,
        _ => p.ast.and_(&args, false, true)?,
    };
    // Wrapped so the connector keeps its precedence in the parent context
    p.expression(Kind::Paren, [("this", condition.into())])
        .map(Some)
}

// py: parsers/spark2.py::Spark2Parser._pivot_column_names
fn pivot_column_names(p: &mut Parser, aggregations: &[NodeId]) -> Res<Vec<String>> {
    if aggregations.len() == 1 {
        return Ok(Vec::new());
    }
    Ok(crate::dialects::helpers::pivot_column_names(
        &mut p.ast,
        aggregations,
        "spark",
    )?)
}

// py: parsers/spark2.py::build_as_cast
pub(super) fn build_as_cast(p: &mut Parser, to: DType, args: &[NodeId]) -> NodeId {
    let pair = [("this", to.into()), ("nested", false.into())];
    let to = p.ast.create(Kind::DataType, pair);
    let pair = [("this", arg(args, 0)), ("to", to.into())];
    p.ast.create(Kind::Cast, pair)
}

/// `exp.cast(seq_get(args, 0) or exp.Var(this=""), TIMESTAMP)`, then the zone.
fn zoned(p: &mut Parser, kind: Kind, args: &[NodeId]) -> Res<NodeId> {
    let this = match args.first() {
        Some(&this) => this,
        None => p.ast.create(Kind::Var, [("this", "".into())]),
    };
    let mapping: TypeMapping = p.dialect.data.generator.flags().type_mapping;
    let this = p.ast.cast(this, &DType::TIMESTAMP.into(), mapping, true)?;
    let pair = [("this", this.into()), ("zone", arg(args, 1))];
    Ok(p.ast.create(kind, pair))
}

fn sized(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    p.ast.create(
        kind,
        [
            ("this", arg(args, 0)),
            ("expression", arg(args, 1)),
            ("negative_length_returns_empty", true.into()),
        ],
    )
}

fn binary(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    let pair = [("this", arg(args, 0)), ("expression", arg(args, 1))];
    p.ast.create(kind, pair)
}

// py: parser.py::build_trim
fn build_trim(p: &mut Parser, args: &[NodeId], is_left: bool) -> NodeId {
    let (mut this, mut expression) = (args.first(), args.get(1));
    if expression.is_some() {
        std::mem::swap(&mut this, &mut expression);
    }
    let position = if is_left { "LEADING" } else { "TRAILING" };
    p.ast.create(
        Kind::Trim,
        [
            ("this", this.copied().into()),
            ("expression", expression.copied().into()),
            ("position", position.into()),
        ],
    )
}

// py: parsers/spark2.py::Spark2Parser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ARRAY_SORT" => |p, args| {
            let comparator = args.get(1).copied();
            let nulls_first = comparator
                .is_none()
                .then(|| p.ast.create(Kind::Boolean, [("this", false.into())]));
            Ok(p.ast.create(
                Kind::ArraySort,
                [
                    ("this", arg(&args, 0)),
                    ("expression", comparator.into()),
                    ("nulls_first", nulls_first.into()),
                ],
            ))
        },
        "BIGINT" => |p, args| Ok(build_as_cast(p, DType::BIGINT, &args)),
        "BOOLEAN" => |p, args| Ok(build_as_cast(p, DType::BOOLEAN, &args)),
        "DATE" => |p, args| Ok(build_as_cast(p, DType::DATE, &args)),
        "DOUBLE" => |p, args| Ok(build_as_cast(p, DType::DOUBLE, &args)),
        "FLOAT" => |p, args| Ok(build_as_cast(p, DType::FLOAT, &args)),
        "INT" => |p, args| Ok(build_as_cast(p, DType::INT, &args)),
        "STRING" => |p, args| Ok(build_as_cast(p, DType::TEXT, &args)),
        "TIMESTAMP" => |p, args| Ok(build_as_cast(p, DType::TIMESTAMP, &args)),
        "DATE_TRUNC" => |p, args| {
            let unit = match args.first() {
                Some(&unit) => Some(p.ast.var(Name::Node(unit))?),
                None => Some(p.ast.var(Name::Str(""))?),
            };
            let pair = [("this", arg(&args, 1)), ("unit", unit.into())];
            Ok(p.ast.create(Kind::TimestampTrunc, pair))
        },
        "DAYOFMONTH" => |p, args| Ok(of_date(p, Kind::DayOfMonth, &args)),
        "DAYOFWEEK" => |p, args| Ok(of_date(p, Kind::DayOfWeek, &args)),
        "DAYOFYEAR" => |p, args| Ok(of_date(p, Kind::DayOfYear, &args)),
        "DIV" => build_int_div,
        "ELEMENT_AT" => |p, args| Ok(build_element_at(p, &args, false)),
        "FROM_UTC_TIMESTAMP" => |p, args| zoned(p, Kind::AtTimeZone, &args),
        "LEFT" => |p, args| Ok(sized(p, Kind::Left, &args)),
        "LTRIM" => |p, args| Ok(build_trim(p, &args, true)),
        "MONTHS_BETWEEN" => |p, args| {
            Ok(p.ast.create(
                Kind::MonthsBetween,
                [
                    ("this", arg(&args, 0)),
                    ("expression", arg(&args, 1)),
                    ("roundoff", arg(&args, 2)),
                    ("uses_string_timezones", true.into()),
                ],
            ))
        },
        "RIGHT" => |p, args| Ok(sized(p, Kind::Right, &args)),
        "RTRIM" => |p, args| Ok(build_trim(p, &args, false)),
        "SHIFTLEFT" => |p, args| Ok(binary(p, Kind::BitwiseLeftShift, &args)),
        "SHIFTRIGHT" => |p, args| Ok(binary(p, Kind::BitwiseRightShift, &args)),
        "SLICE" => |p, args| {
            Ok(p.ast.create(
                Kind::ArraySlice,
                [
                    ("this", arg(&args, 0)),
                    ("start", arg(&args, 1)),
                    ("end", arg(&args, 2)),
                    ("is_length", true.into()),
                ],
            ))
        },
        "TO_TIMESTAMP" => |p, args| match args.len() {
            1 => Ok(build_as_cast(p, DType::TIMESTAMP, &args)),
            _ => Ok(super::hive::formatted_time(p, &args, Kind::StrToTime, false)),
        },
        "TO_UTC_TIMESTAMP" => |p, args| zoned(p, Kind::FromTimeZone, &args),
        "TRUNC" => |p, args| {
            let pair = [("unit", arg(&args, 1)), ("this", arg(&args, 0))];
            Ok(p.ast.create(Kind::DateTrunc, pair))
        },
        "WEEKOFYEAR" => |p, args| Ok(of_date(p, Kind::WeekOfYear, &args)),
        _ => return None,
    })
}

/// `exp.Bracket(..., source_offset=1, safe=safe)` of `ELEMENT_AT` and `TRY_ELEMENT_AT`.
pub(super) fn build_element_at(p: &mut Parser, args: &[NodeId], safe: bool) -> NodeId {
    let expressions: Vec<NodeId> = args.get(1).copied().into_iter().collect();
    let node = of_first(p, Kind::Bracket, args);
    p.ast.set(node, "expressions", expressions);
    p.ast.set(node, "source_offset", Value::Int(1));
    p.ast.set(node, "safe", safe);
    node
}

// py: parsers/spark2.py::build_int_div
fn build_int_div(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let (Some(&this), Some(&expression)) = (args.first(), args.get(1)) else {
        let pair = [("this", arg(&args, 0)), ("expression", arg(&args, 1))];
        return Ok(p.ast.create(Kind::IntDiv, pair));
    };
    let mut operand = |node: NodeId| match p.ast.is(node, Kind::Binary) {
        true => p.ast.create(Kind::Paren, [("this", node.into())]),
        false => node,
    };
    let pair = [
        ("this", operand(this).into()),
        ("expression", operand(expression).into()),
    ];
    let div = p.ast.create(Kind::IntDiv, pair);
    Ok(p.ast.create(Kind::Paren, [("this", div.into())]))
}

// py: parsers/spark2.py::Spark2Parser._wrap_predicate_operand
fn wrap_predicate_operand(p: &mut Parser, this: Option<NodeId>) -> Option<NodeId> {
    match this {
        Some(node)
            if p.ast.is(node, Kind::Binary)
                && p.ast.is_any(node, &[Kind::Predicate, Kind::Escape]) =>
        {
            Some(p.ast.create(Kind::Paren, [("this", node.into())]))
        }
        this => this,
    }
}

// py: parsers/spark2.py::Spark2Parser._parse_statement
fn parse_statement(p: &mut Parser) -> Res {
    if p.is_values_identifier() {
        let query = p.try_parse(false, Option::is_some, |p| {
            p.parse_select(SelectArgs::default())
        })?;
        if query.is_some() {
            return p.parse_query_modifiers(query);
        }
    }
    p.parse_statement_base()
}

// py: parsers/spark2.py::Spark2Parser._parse_equality
fn parse_equality(p: &mut Parser, parse_is: bool) -> Res {
    // Spark groups comparisons left to right before applying a range predicate.
    let mut this = p.parse_bitwise()?;
    let operators = p.flags.comparison_operators.unwrap_or_default();
    while let Some(&(_, kind)) = operators.iter().find(|(t, _)| *t == p.curr_type()) {
        p.advance();
        let comments = p.prev_comments.clone();
        let left = wrap_predicate_operand(p, this);
        let right = p.parse_bitwise()?;
        let right = wrap_predicate_operand(p, right);
        this = Some(p.build_predicate(kind, left, right, comments, false)?);
    }
    if parse_is
        && (p.is_range_token(p.curr_type())
            || p.flags.is_predicate_tokens.contains(p.curr_type()))
    {
        let this = wrap_predicate_operand(p, this);
        return p.parse_range(this, true);
    }
    Ok(this)
}

// py: parsers/spark2.py::Spark2Parser._parse_range_rhs
fn parse_range_rhs(p: &mut Parser) -> Res {
    let this = p.parse_equality(false)?;
    Ok(wrap_predicate_operand(p, this))
}

// py: parsers/spark2.py::Spark2Parser._parse_unary_plus
fn parse_unary_plus(p: &mut Parser) -> Res {
    let operand = p.parse_unary()?;
    // In -+2147483648, the plus prevents the minus from being part of the integer literal.
    if let Some(node) = operand
        && p.ast.is(node, Kind::Literal)
        && !p.ast.is_string(node)
        && !p.ast.name(node).is_empty()
        && p.ast.name(node).chars().all(char::is_numeric)
    {
        return p.expression(Kind::Pos, [("this", node.into())]).map(Some);
    }
    Ok(operand)
}

// py: parsers/spark2.py::Spark2Parser._parse_property
fn parse_property(p: &mut Parser) -> Res<Vec<NodeId>> {
    if p.peek_text_seq(&["OPTIONS", "("]) {
        p.advance();
        let expressions = p.parse_wrapped_csv(false, parse_optional_key_value)?;
        let pair = [("expressions", expressions.into())];
        return Ok(vec![p.expression(Kind::OptionsProperty, pair)?]);
    }
    p.parse_property_base()
}

// py: parser.py::Parser._parse_key_value_property (optional=True)
fn parse_optional_key_value(p: &mut Parser) -> Res {
    let mut key = match p.parse_string()? {
        Some(key) => Some(key),
        None => p.parse_column()?,
    };
    p.match_(TokenType::EQ);
    if let Some(column) = key
        && p.ast.is(column, Kind::Column)
    {
        key = Some(match p.ast.parts(column)?.len() > 1 {
            true => p.ast.to_dot(column, true)?,
            false => {
                let name = p.ast.name(column).to_owned();
                p.ast.var(Name::Str(&name))?
            }
        });
    }
    let mut value = match p.parse_bitwise()? {
        Some(value) => Some(value),
        None => p.parse_var(true, None, false)?,
    };
    if let Some(column) = value
        && p.ast.is(column, Kind::Column)
    {
        let name = p.ast.name(column).to_owned();
        value = Some(p.ast.var(Name::Str(&name))?);
    }
    let pair = [("this", key.into()), ("value", value.into())];
    p.expression(Kind::Property, pair).map(Some)
}

// py: parsers/spark2.py::Spark2Parser._parse_drop_column
fn parse_drop_column(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["DROP", "COLUMNS"]) {
        return p.parse_drop_column_base();
    }
    let exists = Value::Bool(p.parse_exists(false));
    let columns = p.parse_wrapped_csv(true, |p| p.parse_field_def())?;
    let schema = p
        .ast
        .create(Kind::Schema, [("expressions", columns.into())]);
    p.expression(
        Kind::Drop,
        [
            ("kind", "COLUMNS".into()),
            ("tables", vec![schema].into()),
            ("exists", exists),
        ],
    )
    .map(Some)
}
