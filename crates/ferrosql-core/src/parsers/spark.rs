//! Port of `sqlglot/parsers/spark.py`.

use super::hive::{arg, day_add, of_date, with_ignore_nulls};
use super::spark2::{build_as_cast, build_element_at};
use super::{FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::expressions::Name;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_substring",
        "_parse_field_def",
        "_parse_generated_as_identity",
        "_parse_pivot_aggregation",
    ],
    hooks,
    parser,
    function,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.functions.parse_substring = parse_substring;
    hooks.primary.parse_field_def = parse_field_def;
    hooks.ddl.parse_generated_as_identity = parse_generated_as_identity;
    hooks.query.parse_pivot_aggregation = parse_pivot_aggregation;
}

// py: parsers/spark.py::SparkParser.PLACEHOLDER_PARSERS
// py: parsers/spark.py::SparkParser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    match (table, key) {
        (Table::Placeholder, Key::Token(TokenType::L_BRACE)) => Some(parse_query_parameter),
        (Table::FunctionParser, Key::Str("SUBSTR")) => Some(|p| p.parse_substring()),
        (Table::FunctionParser, Key::Str("LISTAGG")) => Some(|p| p.parse_string_agg()),
        _ => None,
    }
}

// py: parsers/spark.py::SparkParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        // py: parsers/spark.py::SparkParser.EXTRACT_FUNCTIONS
        "DAYOFWEEK" | "DOW" => |p, args| Ok(of_date(p, Kind::DayOfWeek, &args)),
        "ANY_VALUE" => |p, args| Ok(with_ignore_nulls(p, Kind::AnyValue, &args)),
        "ARRAY_INSERT" => |p, args| {
            Ok(p.ast.create(
                Kind::ArrayInsert,
                [
                    ("this", arg(&args, 0)),
                    ("position", arg(&args, 1)),
                    ("expression", arg(&args, 2)),
                    ("offset", Value::Int(1)),
                ],
            ))
        },
        "DATE_ADD" | "DATEADD" | "TIMESTAMPADD" => build_dateadd,
        "TIMESTAMPDIFF" => |p, args| {
            let kind = Kind::TimestampDiff;
            Ok(helpers::build_date_delta(
                &mut p.ast,
                &args,
                kind,
                &[],
                Some("DAY"),
                false,
            ))
        },
        "DATEDIFF" | "DATE_DIFF" => build_datediff,
        "TIMESTAMP_LTZ" => |p, args| Ok(build_as_cast(p, DType::TIMESTAMPLTZ, &args)),
        "TIMESTAMP_NTZ" => |p, args| Ok(build_as_cast(p, DType::TIMESTAMPNTZ, &args)),
        "TRY_ELEMENT_AT" => |p, args| Ok(build_element_at(p, &args, true)),
        "LIKE" => |p, args| Ok(helpers::build_like(&mut p.ast, &args, Kind::Like, false)),
        "ILIKE" => |p, args| Ok(helpers::build_like(&mut p.ast, &args, Kind::ILike, false)),
        _ => return None,
    })
}

// py: parsers/spark.py::_build_datediff
fn build_datediff(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    let mut unit = None;
    let mut this = args.first().copied();
    let expression = args.get(1).copied();
    if let [first, _, third] = args[..] {
        let name = p.ast.name(first).to_owned();
        unit = Some(p.ast.var(Name::Str(&name))?);
        this = Some(third);
    }
    let mut date = |node: Option<NodeId>| {
        p.ast
            .create(Kind::TsOrDsToDate, [("this", node.into())])
    };
    let (this, expression) = (date(this), date(expression));
    Ok(p.ast.create(
        Kind::DateDiff,
        [
            ("this", this.into()),
            ("expression", expression.into()),
            ("unit", unit.into()),
        ],
    ))
}

// py: parsers/spark.py::_build_dateadd
fn build_dateadd(p: &mut Parser, args: Vec<NodeId>) -> Res<NodeId> {
    if args.len() == 2 {
        // DATE_ADD(startDate, numDays INTEGER)
        return Ok(day_add(p, arg(&args, 0), arg(&args, 1)));
    }
    // DATE_ADD / DATEADD / TIMESTAMPADD(unit, value integer, expr)
    Ok(p.ast.create(
        Kind::TimestampAdd,
        [
            ("this", arg(&args, 2)),
            ("expression", arg(&args, 1)),
            ("unit", arg(&args, 0)),
        ],
    ))
}

// py: parsers/spark.py::SparkParser._parse_query_parameter
fn parse_query_parameter(p: &mut Parser) -> Res {
    let this = p.parse_id_var_default()?;
    p.match_(TokenType::R_BRACE);
    p.expression(
        Kind::Placeholder,
        [("this", this.into()), ("widget", true.into())],
    )
    .map(Some)
}

// py: parsers/spark.py::SparkParser._parse_substring
fn parse_substring(p: &mut Parser) -> Res {
    let result = p.parse_substring_base()?;
    if let Some(node) = result {
        p.ast.set(node, "zero_start", true);
    }
    Ok(result)
}

// py: parsers/spark.py::SparkParser._parse_field_def
fn parse_field_def(p: &mut Parser) -> Res {
    // ALTER TABLE ... ADD COLUMNS (a.b INT) adds field b to the struct column a
    let field = p.parse_field(true, None, false)?;
    let column = p.parse_column_ops(field)?;
    p.parse_column_def(column, true)
}

// py: parsers/spark.py::SparkParser._parse_generated_as_identity
fn parse_generated_as_identity(p: &mut Parser) -> Res<NodeId> {
    let this = p.parse_generated_as_identity_base()?;
    let Some(expression) = p.ast.child(this, "expression") else {
        return Ok(this);
    };
    p.expression(
        Kind::ComputedColumnConstraint,
        [("this", expression.into())],
    )
}

// py: parsers/spark.py::SparkParser._parse_pivot_aggregation
fn parse_pivot_aggregation(p: &mut Parser) -> Res {
    // Spark 3+ and Databricks support non aggregate functions in PIVOT too
    let this = p.parse_disjunction()?;
    p.parse_alias(this, false)
}
