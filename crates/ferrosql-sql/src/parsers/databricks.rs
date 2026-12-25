//! Port of `sqlglot/parsers/databricks.py`.

use super::arg;
use super::hive::{formatted_time, parse_distinct_arg_function};
use super::{ColumnOperatorFn, FunctionFn, Key, ParseFn, ParserPort, Table};
use crate::ast::{Kind, NodeId, Value};
use crate::dialects::helpers;
use crate::expressions::Name;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &["_parse_primary_key_part", "_parse_cluster_property"],
    hooks,
    parser,
    function,
    column_operator,
    ..ParserPort::NONE
};

fn hooks(hooks: &mut ParserHooks) {
    hooks.ddl.parse_primary_key_part = parse_primary_key_part;
    hooks.ddl.parse_cluster_property = parse_cluster_property;
}

// py: parsers/databricks.py::DatabricksParser.STATEMENT_PARSERS
// py: parsers/databricks.py::DatabricksParser.NO_PAREN_FUNCTION_PARSERS
// py: parsers/databricks.py::DatabricksParser.FUNCTION_PARSERS
fn parser(table: Table, key: Key) -> Option<ParseFn> {
    Some(match (table, key) {
        (Table::Statement, Key::Token(TokenType::OPTIMIZE)) => parse_optimize,
        (Table::NoParenFunction, Key::Str("CURDATE")) => {
            |p| parse_bare_function(p, Kind::CurrentDate)
        }
        (Table::NoParenFunction, Key::Str("CURRENT_PATH")) => {
            |p| parse_bare_function(p, Kind::CurrentPath)
        }
        (Table::FunctionParser, Key::Str("REGR_AVGX")) => {
            |p| parse_distinct_arg_function(p, Kind::RegrAvgx, 1)
        }
        (Table::FunctionParser, Key::Str("REGR_AVGY")) => {
            |p| parse_distinct_arg_function(p, Kind::RegrAvgy, 0)
        }
        (Table::FunctionParser, Key::Str("REGR_SXX")) => {
            |p| parse_distinct_arg_function(p, Kind::RegrSxx, 1)
        }
        (Table::FunctionParser, Key::Str("REGR_SXY")) => {
            |p| parse_distinct_arg_function(p, Kind::RegrSxy, 0)
        }
        (Table::FunctionParser, Key::Str("REGR_SYY")) => {
            |p| parse_distinct_arg_function(p, Kind::RegrSyy, 1)
        }
        _ => return None,
    })
}

/// `self.expression(self._parse_wrapped(kind, optional=True))`.
fn parse_bare_function(p: &mut Parser, kind: Kind) -> Res {
    let node = p.parse_wrapped(true, |p| Ok(p.ast.create(kind, [])))?;
    p.finish(node, Vec::new()).map(Some)
}

// py: parsers/databricks.py::DatabricksParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "DATEDIFF" | "DATE_DIFF" => |p, args| {
            let kind = Kind::DateDiff;
            Ok(helpers::build_date_delta(
                &mut p.ast,
                &args,
                kind,
                &[],
                Some("DAY"),
                false,
            ))
        },
        "TO_DATE" => |p, args| Ok(formatted_time(p, &args, Kind::TsOrDsToDate, false)),
        "UNIFORM" => |p, args| {
            Ok(p.ast.create(
                Kind::Uniform,
                [
                    ("this", arg(&args, 0)),
                    ("expression", arg(&args, 1)),
                    ("seed", arg(&args, 2)),
                ],
            ))
        },
        _ => return None,
    })
}

// py: parsers/databricks.py::DatabricksParser.COLUMN_OPERATORS
fn column_operator(token: TokenType) -> Option<ColumnOperatorFn> {
    match token {
        TokenType::QDCOLON => Some(|p, this, to| {
            let args = vec![("this", this.into()), ("to", to.into())];
            p.build_cast(false, args).map(Some)
        }),
        _ => None,
    }
}

// py: parsers/databricks.py::DatabricksParser._parse_optimize
fn parse_optimize(p: &mut Parser) -> Res {
    let start = p.prev().clone();
    if let Some(table) = p.parse_table_parts_fast(true)?
        && p.ast.parts(table)?.len() <= 3
    {
        let this = p.validate_expression(table, None)?;
        let optimize = p.ast.create(Kind::Optimize, [("this", this.into())]);
        if p.match_expr(TokenType::FULL, Some(optimize)) {
            p.ast.set(optimize, "full", true);
        }
        let filter = p.parse_where(false)?;
        p.ast.set(optimize, "where", filter);
        if p.match_text_seq(&["ZORDER", "BY"]) {
            p.add_comments(Some(optimize));
            let columns = p.parse_wrapped_csv(false, parse_zorder_column)?;
            p.ast.set(optimize, "zorder", columns);
        }
        if !p.has_curr() {
            return p.finish(optimize, Vec::new()).map(Some);
        }
    }
    let command = p.parse_as_command(&start)?;
    p.ast.set(command, "this", start.text.to_uppercase().as_str());
    p.finish(command, Vec::new()).map(Some)
}

fn parse_zorder_column(p: &mut Parser) -> Res {
    let Some(table) = p.parse_table_parts_fast(true)? else {
        p.raise_error("Expected a column name in ZORDER BY")?;
        return Ok(None);
    };
    let column = table_to_column(p, table)?;
    let comments = p.ast[table].comments.clone();
    p.finish(column, comments).map(Some)
}

// py: expressions/query.py::Table.to_column
fn table_to_column(p: &mut Parser, table: NodeId) -> Res<NodeId> {
    let parts = p.ast.parts(table)?;
    let column = match parts.last() {
        Some(&last) if p.ast.is(last, Kind::Identifier) => {
            let mut names = parts.iter().take(4).rev().map(|&part| Name::Node(part));
            let this = names.next().unwrap_or(Name::Node(last));
            let qualifiers = [names.next(), names.next(), names.next()];
            let fields: Vec<Name> = parts.iter().skip(4).map(|&part| Name::Node(part)).collect();
            p.ast.column(this, qualifiers, &fields, None, false)?
        }
        last => last.copied().unwrap_or(table),
    };
    match p.ast.child(table, "alias") {
        Some(alias) => {
            let name = p.ast.child(alias, "this").map(Name::Node);
            Ok(p.ast.alias_(column, name, None, None, false)?)
        }
        None => Ok(column),
    }
}

// py: parsers/databricks.py::DatabricksParser._parse_primary_key_part
fn parse_primary_key_part(p: &mut Parser) -> Res {
    let this = p.parse_primary_key_part_base()?;
    if let Some(column) = this
        && p.match_text_seq(&["TIMESERIES"])
    {
        let pair = [("this", Value::from(column))];
        return p.expression(Kind::TimeseriesKey, pair).map(Some);
    }
    Ok(this)
}

// py: parsers/databricks.py::DatabricksParser._parse_cluster_property
fn parse_cluster_property(p: &mut Parser) -> Res<NodeId> {
    if p.match_texts(&["AUTO", "NONE"]) {
        let name = p.prev_upper();
        return p.expression(Kind::ClusterProperty, [("this", name.into())]);
    }
    p.parse_cluster_property_base()
}
