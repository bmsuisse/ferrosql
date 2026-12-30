use super::hive::{formatted_time, parse_distinct_arg_function};
use super::{ColumnOperatorFn, FunctionFn, Key, ParseFn, ParserPort, Table, duckdb};
use crate::ast::{BLOCK_SAMPLE, FLOW_BY_NAME, Kind, MASK_CLAUSE, NodeId, Value};
use crate::dialects::{TokenSet, helpers};
use crate::errors::SqlglotError;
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
    hooks.ddl.parse_property = parse_property;
    hooks.ddl.parse_with_property = parse_with_property;
    hooks.ddl.parse_constraint = parse_constraint;
    hooks.ddl.parse_create = parse_create;
    hooks.primary.parse_column_constraint = parse_column_constraint;
    hooks.query.parse_join = parse_join;
    hooks.query.parse_table_sample = parse_table_sample;
    hooks.statement.parse_table_alias = parse_table_alias;
}

fn parse_table_alias(p: &mut Parser, alias_tokens: Option<TokenSet>) -> Res {
    if duckdb::opens_nearest(p) {
        return Ok(None);
    }
    p.parse_table_alias_base(alias_tokens)
}

fn parse_table_sample(p: &mut Parser, as_modifier: bool) -> Res {
    let sample = p.parse_table_sample_base(as_modifier)?;
    if let Some(sample) = sample
        && let Some(method) = p.ast.child(sample, "method")
        && p.ast.name(method).eq_ignore_ascii_case("SYSTEM")
    {
        p.ast[sample].meta.insert(BLOCK_SAMPLE.into(), true);
    }
    Ok(sample)
}

/// A join, with Databricks' `NEAREST .. BY` ranking.
fn parse_join(
    p: &mut Parser,
    skip_join_token: bool,
    parse_bracket: bool,
    alias_tokens: Option<TokenSet>,
) -> Res {
    let join = p.parse_join_base(skip_join_token, parse_bracket, alias_tokens)?;
    if let Some(join) = join
        && duckdb::opens_nearest(p)
    {
        duckdb::parse_nearest(p, join)?;
        // the `ON TRUE` given to a join without a condition; a written one stays, to be rejected
        if let Some(on) = p.ast.child(join, "on")
            && *p.ast.this(on) == Value::Bool(true)
        {
            p.ast.set(join, "on", Value::None);
        }
    }
    Ok(join)
}

/// `MASK f [USING COLUMNS (..)]` of a column, kept as its text.
fn parse_column_constraint(p: &mut Parser) -> Res {
    let index = p.index;
    let start = p.curr().clone();
    if p.match_text_seq(&["MASK"]) && p.parse_table_parts_default()?.is_some() {
        if p.match_text_seq(&["USING", "COLUMNS"]) {
            p.parse_wrapped_csv(false, |p| p.parse_disjunction())?;
        }
        let text = p.find_sql(&start, p.prev());
        let mask = p.ast.var(Name::Str(&text))?;
        p.ast[mask].meta.insert(MASK_CLAUSE.into(), true);
        return node!(p, Kind::ColumnConstraint, kind = mask).map(Some);
    }
    p.retreat(index);
    p.parse_column_constraint_base()
}

/// Clauses of materialized views, streaming tables and row filters, which sqlglot leaves a
/// `Command`: each is kept as its text, so that the statement around it still parses.
fn parse_property(p: &mut Parser) -> Res<Vec<NodeId>> {
    // The query follows without `AS`, and the tables of both are seen
    if p.match_text_seq(&["FLOW", "INSERT", "BY", "NAME"]) {
        return Ok(vec![p.ast.var(Name::Str(FLOW_BY_NAME))?]);
    }
    let index = p.index;
    // The base parser may already be past the `DEFAULT` of `DEFAULT COLLATION`
    let start = match p.index > 0 && p.prev().token_type == TokenType::DEFAULT {
        true => p.prev().clone(),
        false => p.curr().clone(),
    };
    if !parse_clause(p)? {
        p.retreat(index);
        return super::spark2::parse_property(p);
    }
    let text = p.find_sql(&start, p.prev());
    Ok(vec![p.ast.var(Name::Str(&text))?])
}

fn parse_clause(p: &mut Parser) -> Result<bool, SqlglotError> {
    Ok(if p.match_text_seq(&["SCHEDULE"]) {
        p.match_text_seq(&["REFRESH"]);
        if p.match_text_seq(&["EVERY"]) {
            p.parse_primary()?.is_some() && p.parse_var(true, None, false)?.is_some()
        } else if p.match_text_seq(&["CRON"]) {
            p.parse_string()?.is_some()
                && (!p.match_text_seq(&["AT", "TIME", "ZONE"]) || p.parse_string()?.is_some())
        } else {
            false
        }
    } else if p.match_text_seq(&["TRIGGER", "ON", "UPDATE"]) {
        !p.match_text_seq(&["AT", "MOST", "EVERY"]) || p.parse_disjunction()?.is_some()
    } else if p.match_text_seq(&["REFRESH", "POLICY"]) {
        let policy = p.parse_var(true, None, false)?.is_some();
        p.match_text_seq(&["STRICT"]);
        policy
    } else if p.match_texts(&["COPY", "NOCOPY"]) {
        // `COPY *` of a view: whether it keeps grants and tags
        p.match_(TokenType::STAR)
    } else if p.match_text_seq(&["DEFAULT", "COLLATION"]) || p.match_text_seq(&["COLLATION"]) {
        p.parse_var(true, None, false)?.is_some()
    } else {
        false
    })
}

/// `WITH ROW FILTER f ON (..)`, kept as its text too. `WITH` is already read.
fn parse_with_property(p: &mut Parser) -> Res<Vec<NodeId>> {
    let index = p.index;
    let start = p.prev().clone();
    if p.match_text_seq(&["ROW", "FILTER"])
        && p.parse_table_parts_default()?.is_some()
        && p.match_(TokenType::ON)
    {
        p.parse_wrapped_csv(false, |p| p.parse_disjunction())?;
        let text = p.find_sql(&start, p.prev());
        return Ok(vec![p.ast.var(Name::Str(&text))?]);
    }
    p.retreat(index);
    p.parse_with_property_base()
}

/// `CONSTRAINT c EXPECT (..) ON VIOLATION ..`, an expectation of a pipeline. The base parser
/// would read `ON` as the start of another constraint.
fn parse_constraint(p: &mut Parser) -> Res {
    let index = p.index;
    if p.match_(TokenType::CONSTRAINT)
        && let Some(name) = p.parse_id_var_default()?
        && p.peek_text_seq(&["EXPECT", "("])
        && let Some(expect) = p.parse_function(false, true, false)?
    {
        let mut expressions = vec![expect];
        let start = p.curr().clone();
        if p.match_text_seq(&["ON", "VIOLATION", "DROP", "ROW"])
            || p.match_text_seq(&["ON", "VIOLATION", "FAIL", "UPDATE"])
        {
            let text = p.find_sql(&start, p.prev());
            expressions.push(p.ast.var(Name::Str(&text))?);
        }
        return node!(p, Kind::Constraint, this = name, expressions).map(Some);
    }
    p.retreat(index);
    p.parse_constraint_base()
}

/// `CREATE FLOW f AS INSERT INTO t BY NAME query`, so that both tables are seen.
fn parse_create(p: &mut Parser) -> Res {
    let index = p.index;
    if p.match_text_seq(&["FLOW"])
        // `CREATE FLOW drop AS SELECT 1` stays a command
        && let Some(flow) = p.try_parse(false, Option::is_some, parse_flow)?
    {
        return Ok(Some(flow));
    }
    p.retreat(index);
    let create = p.parse_create_base()?;
    // Databricks' own temporary table stays one
    if let Some(create) = create {
        p.note_spark(create);
    }
    Ok(create)
}

fn parse_flow(p: &mut Parser) -> Res {
    let this = p.parse_table_parts_default()?;
    let mut properties = None;
    if p.match_(TokenType::COMMENT)
        && let Some(comment) = p.parse_string()?
    {
        let comment = node!(p, Kind::SchemaCommentProperty, this = comment)?;
        properties = Some(node!(p, Kind::Properties, expressions = vec![comment])?);
    }
    if this.is_none() || !p.match_(TokenType::ALIAS) || !p.peek_text_seq(&["INSERT", "INTO"]) {
        return Ok(None);
    }
    p.advance();
    let Some(insert) = p.parse_insert()?.filter(|_| !p.has_curr()) else {
        return Ok(None);
    };
    let flow = node!(
        p,
        Kind::Create,
        this,
        kind = "FLOW",
        expression = insert,
        properties
    )?;
    Ok(Some(flow))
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

fn parse_bare_function(p: &mut Parser, kind: Kind) -> Res {
    let node = p.parse_wrapped(true, |p| Ok(make!(p.ast, kind)))?;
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
        "UNIFORM" => positional!(Uniform, ["this": 0, "expression": 1, "seed": 2], []),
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
        let optimize = make!(p.ast, Kind::Optimize, this);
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
    p.ast
        .set(command, "this", start.text.to_uppercase().as_str());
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
        return node!(p, Kind::TimeseriesKey, this = column).map(Some);
    }
    Ok(this)
}

// py: parsers/databricks.py::DatabricksParser._parse_cluster_property
fn parse_cluster_property(p: &mut Parser) -> Res<NodeId> {
    if p.match_texts(&["AUTO", "NONE"]) {
        let name = p.prev_upper();
        return node!(p, Kind::ClusterProperty, this = name);
    }
    p.parse_cluster_property_base()
}
