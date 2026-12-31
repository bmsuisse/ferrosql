use super::arg;
use super::hive::{of_date, of_first};
use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{DType, KNOWN_UNIT, Kind, NodeId, Value};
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
        (Table::FunctionParser, Key::Str("SHUFFLEMERGE")) => |p| parse_join_hint(p, "SHUFFLEMERGE"),
        (Table::FunctionParser, Key::Str("MERGEJOIN")) => |p| parse_join_hint(p, "MERGEJOIN"),
        (Table::FunctionParser, Key::Str("SHUFFLE_HASH")) => |p| parse_join_hint(p, "SHUFFLE_HASH"),
        (Table::FunctionParser, Key::Str("SHUFFLE_REPLICATE_NL")) => {
            |p| parse_join_hint(p, "SHUFFLE_REPLICATE_NL")
        }
        _ => return None,
    })
}

// py: parser.py::Parser._parse_join_hint
fn parse_join_hint(p: &mut Parser, name: &str) -> Res {
    let args = p.parse_csv(|p| p.parse_table(Default::default()))?;
    node!(p, Kind::JoinHint, this = name, expressions = args).map(Some)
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
    node!(p, Kind::Paren, this = condition).map(Some)
}

// py: parsers/spark2.py::Spark2Parser._pivot_column_names
fn pivot_column_names(p: &mut Parser, aggregations: &[NodeId]) -> Res<Vec<String>> {
    if aggregations.len() == 1 {
        return Ok(Vec::new());
    }
    crate::dialects::helpers::pivot_column_names(&mut p.ast, aggregations, "spark")
}

// py: parsers/spark2.py::build_as_cast
pub(super) fn build_as_cast(p: &mut Parser, to: DType, args: &[NodeId]) -> NodeId {
    let to = make!(p.ast, Kind::DataType, this = to, nested = false);
    let cast = make!(p.ast, Kind::Cast, this = arg(args, 0), to);
    p.note_cast(cast);
    cast
}

fn zoned(p: &mut Parser, kind: Kind, args: &[NodeId]) -> Res<NodeId> {
    let this = match args.first() {
        Some(&this) => this,
        None => make!(p.ast, Kind::Var, this = ""),
    };
    let mapping: TypeMapping = p.dialect.data.generator.flags().type_mapping;
    let this = p.ast.cast(this, &DType::TIMESTAMP.into(), mapping, true)?;
    let node = make!(p.ast, kind, this, zone = arg(args, 1));
    p.note_spark(node);
    Ok(node)
}

fn binary(p: &mut Parser, kind: Kind, args: &[NodeId]) -> NodeId {
    make!(p.ast, kind, this = arg(args, 0), expression = arg(args, 1))
}

// py: parser.py::build_trim
fn build_trim(p: &mut Parser, args: &[NodeId], is_left: bool) -> NodeId {
    let (mut this, mut expression) = (args.first(), args.get(1));
    if expression.is_some() {
        std::mem::swap(&mut this, &mut expression);
    }
    let position = if is_left { "LEADING" } else { "TRAILING" };
    make!(
        p.ast,
        Kind::Trim,
        this = this.copied(),
        expression = expression.copied(),
        position
    )
}

const TRUNC_UNITS: [&str; 8] = [
    "YEAR", "YYYY", "YY", "QUARTER", "MONTH", "MM", "MON", "WEEK",
];
const DATE_TRUNC_UNITS: [&str; 15] = [
    "YEAR",
    "YYYY",
    "YY",
    "QUARTER",
    "MONTH",
    "MM",
    "MON",
    "WEEK",
    "DAY",
    "DD",
    "HOUR",
    "MINUTE",
    "SECOND",
    "MILLISECOND",
    "MICROSECOND",
];

/// Notes whether Spark knows the unit of a truncation: it is NULL for any other, and the
/// constructor turns `Q` or `M` into units it does know (docs/fixes.md).
fn note_unit(p: &mut Parser, trunc: NodeId, written: Option<NodeId>, known: &[&str]) {
    let written = written.filter(|&unit| p.ast.is_string(unit));
    if let Some(unit) = written {
        let name = p.ast.name(unit);
        let known = known.iter().any(|unit| unit.eq_ignore_ascii_case(name));
        p.ast[trunc].meta.insert(KNOWN_UNIT.into(), known);
    }
}

/// A string or a bare date part.
fn names_unit(p: &Parser, unit: NodeId) -> bool {
    match p.ast[unit].kind {
        Kind::Literal => true,
        Kind::Column | Kind::Var => super::is_bare_unit(p, unit),
        _ => false,
    }
}

// py: parsers/spark2.py::Spark2Parser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "ARRAY_SORT" => |p, args| {
            let comparator = args.get(1).copied();
            let nulls_first = comparator
                .is_none()
                .then(|| make!(p.ast, Kind::Boolean, this = false));
            Ok(make!(
                p.ast,
                Kind::ArraySort,
                this = arg(&args, 0),
                expression = comparator,
                nulls_first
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
            // a column, parameter or call holds the unit at run time, so it must not
            // turn into its own name (docs/fixes.md)
            let spark = matches!(p.dialect.data.name, "spark" | "databricks");
            let column = args
                .first()
                .copied()
                .filter(|&unit| spark && !names_unit(p, unit));
            let unit = match args.first() {
                Some(_) if column.is_some() => None,
                Some(&unit) => Some(p.ast.var(Name::Node(unit))?),
                None => Some(p.ast.var(Name::Str(""))?),
            };
            let node = make!(p.ast, Kind::TimestampTrunc, this = arg(&args, 1), unit);
            let written = args.first().copied();
            note_unit(p, node, written, &DATE_TRUNC_UNITS);
            // set afterwards: the constructor reads a plain column as the unit's name
            if let Some(column) = column {
                p.ast.set(node, "unit", column);
            }
            Ok(node)
        },
        "DAYOFMONTH" => |p, args| Ok(of_date(p, Kind::DayOfMonth, &args)),
        "DAYOFWEEK" => |p, args| Ok(of_date(p, Kind::DayOfWeek, &args)),
        "DAYOFYEAR" => |p, args| Ok(of_date(p, Kind::DayOfYear, &args)),
        "DIV" => build_int_div,
        "ELEMENT_AT" => |p, args| Ok(build_element_at(p, &args, false)),
        "FROM_UTC_TIMESTAMP" => |p, args| zoned(p, Kind::AtTimeZone, &args),
        "LEFT" => {
            positional!(Left, ["this": 0, "expression": 1], ["negative_length_returns_empty"])
        }
        "LTRIM" => |p, args| Ok(build_trim(p, &args, true)),
        "MONTHS_BETWEEN" => {
            positional!(MonthsBetween, ["this": 0, "expression": 1, "roundoff": 2], ["uses_string_timezones"])
        }
        "RIGHT" => {
            positional!(Right, ["this": 0, "expression": 1], ["negative_length_returns_empty"])
        }
        "RTRIM" => |p, args| Ok(build_trim(p, &args, false)),
        "SHIFTLEFT" => |p, args| Ok(binary(p, Kind::BitwiseLeftShift, &args)),
        "SHIFTRIGHT" => |p, args| Ok(binary(p, Kind::BitwiseRightShift, &args)),
        "SLICE" => positional!(ArraySlice, ["this": 0, "start": 1, "end": 2], ["is_length"]),
        "TO_TIMESTAMP" => |p, args| match args.len() {
            1 => Ok(build_as_cast(p, DType::TIMESTAMP, &args)),
            _ => Ok(super::hive::formatted_time(
                p,
                &args,
                Kind::StrToTime,
                false,
            )),
        },
        "TO_UTC_TIMESTAMP" => |p, args| zoned(p, Kind::FromTimeZone, &args),
        "TRUNC" => |p, args| {
            let written = args.get(1).copied();
            let node = p.ast.create(
                Kind::DateTrunc,
                [("unit", arg(&args, 1)), ("this", arg(&args, 0))],
            );
            note_unit(p, node, written, &TRUNC_UNITS);
            Ok(node)
        },
        "WEEKOFYEAR" => |p, args| Ok(of_date(p, Kind::WeekOfYear, &args)),
        _ => return None,
    })
}

/// Builds `ELEMENT_AT` and `TRY_ELEMENT_AT` as 1-based bracket access.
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
        return Ok(make!(
            p.ast,
            Kind::IntDiv,
            this = arg(&args, 0),
            expression = arg(&args, 1)
        ));
    };
    let mut operand = |node: NodeId| match p.ast.is(node, Kind::Binary) {
        true => make!(p.ast, Kind::Paren, this = node),
        false => node,
    };
    let div = make!(
        p.ast,
        Kind::IntDiv,
        this = operand(this),
        expression = operand(expression)
    );
    p.note_spark(div);
    Ok(make!(p.ast, Kind::Paren, this = div))
}

// py: parsers/spark2.py::Spark2Parser._wrap_predicate_operand
// py: parsers/spark2.py::Spark2Parser._parse_equality
pub(crate) fn wrap_predicate_operand(p: &mut Parser, this: Option<NodeId>) -> Option<NodeId> {
    match this {
        Some(node)
            if p.ast.is(node, Kind::Binary)
                && p.ast.is_any(node, &[Kind::Predicate, Kind::Escape]) =>
        {
            Some(make!(p.ast, Kind::Paren, this = node))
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
pub(crate) fn parse_equality(p: &mut Parser, parse_is: bool) -> Res {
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
        && (p.is_range_token(p.curr_type()) || p.flags.is_predicate_tokens.contains(p.curr_type()))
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
        return node!(p, Kind::Pos, this = node).map(Some);
    }
    Ok(operand)
}

// py: parsers/spark2.py::Spark2Parser._parse_property
pub(super) fn parse_property(p: &mut Parser) -> Res<Vec<NodeId>> {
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
    node!(p, Kind::Property, this = key, value).map(Some)
}

// py: parsers/spark2.py::Spark2Parser._parse_drop_column
fn parse_drop_column(p: &mut Parser) -> Res {
    if !p.match_text_seq(&["DROP", "COLUMNS"]) {
        return p.parse_drop_column_base();
    }
    let exists = Value::Bool(p.parse_exists(false));
    let columns = p.parse_wrapped_csv(true, |p| p.parse_field_def())?;
    let schema = make!(p.ast, Kind::Schema, expressions = columns);
    node!(
        p,
        Kind::Drop,
        kind = "COLUMNS",
        tables = vec![schema],
        exists
    )
    .map(Some)
}
