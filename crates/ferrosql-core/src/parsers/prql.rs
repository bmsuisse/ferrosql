//! Port of `sqlglot/parsers/prql.py`.

use super::{FunctionFn, ParserPort};
use crate::ast::{Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::parser::query::TableArgs;
use crate::parser::{Parser, ParserHooks, Res};
use crate::tokens::TokenType;

pub const PORT: ParserPort = ParserPort {
    ported: &[
        "_parse_equality",
        "_parse_expression",
        "_parse_from",
        "_parse_ordered",
        "_parse_statement",
        "_parse_table",
    ],
    hooks,
    function,
    ..ParserPort::NONE
};

/// The keys of `TRANSFORM_PARSERS`.
const TRANSFORMS: [&str; 9] = [
    "DERIVE",
    "SELECT",
    "TAKE",
    "FILTER",
    "APPEND",
    "REMOVE",
    "INTERSECT",
    "SORT",
    "AGGREGATE",
];

fn hooks(hooks: &mut ParserHooks) {
    hooks.expr.parse_equality = parse_equality;
    hooks.expr.parse_expression = parse_expression;
    hooks.statement.parse_statement = parse_statement;
    hooks.query.parse_from = parse_from;
    hooks.query.parse_table = parse_table;
    hooks.query.parse_ordered = parse_ordered;
}

// py: parsers/prql.py::PRQLParser.FUNCTIONS
fn function(name: &str) -> Option<FunctionFn> {
    Some(match name {
        "SUM" => |p, args| {
            let this = Value::from(args.first().copied());
            let sum = p.ast.create(Kind::Sum, [("this", this)]);
            let zero = p.ast.number("0");
            match p.build_function("COALESCE", vec![sum, zero])? {
                Some(coalesce) => Ok(coalesce),
                None => Err(SqlglotError::Value("Unknown function COALESCE".to_owned())),
            }
        },
        _ => return None,
    })
}

// py: parsers/prql.py::PRQLParser._parse_equality
fn parse_equality(p: &mut Parser, parse_is: bool) -> Res {
    let Some(eq) = p.parse_equality_base(parse_is)? else {
        return Ok(None);
    };
    if !p.ast.is_any(eq, &[Kind::EQ, Kind::NEQ]) {
        return Ok(Some(eq));
    }
    // https://prql-lang.org/book/reference/spec/null.html
    let (Some(this), Some(expression)) = (p.ast.child(eq, "this"), p.ast.child(eq, "expression"))
    else {
        return Ok(Some(eq));
    };
    let (value, null) = match () {
        () if p.ast.is(expression, Kind::Null) => (this, expression),
        () if p.ast.is(this, Kind::Null) => (expression, this),
        () => return Ok(Some(eq)),
    };
    let negate = !p.ast.is(eq, Kind::EQ);
    let pairs = [("this", value.into()), ("expression", null.into())];
    let is = p.ast.create(Kind::Is, pairs);
    Ok(Some(match negate {
        true => p.ast.create(Kind::Not, [("this", is.into())]),
        false => is,
    }))
}

// py: parsers/prql.py::PRQLParser._parse_statement
fn parse_statement(p: &mut Parser) -> Res {
    match p.parse_expression()? {
        Some(expression) => Ok(Some(expression)),
        None => parse_query(p),
    }
}

// py: parsers/prql.py::PRQLParser._parse_query
fn parse_query(p: &mut Parser) -> Res {
    let Some(from) = p.parse_from(false, false, false)? else {
        return Ok(None);
    };
    let mut query = Some(select_all(p, from)?);
    while p.match_texts(&TRANSFORMS) {
        let name = p.prev_upper();
        let Some(current) = query else {
            let message = format!("'NoneType' object has no attribute for {name}");
            return Err(SqlglotError::Value(message));
        };
        query = transform(p, &name, current)?;
    }
    Ok(query)
}

/// `exp.select("*").from_(from_)`, also `_select_all`.
// py: parsers/prql.py::_select_all
fn select_all(p: &mut Parser, from: NodeId) -> Res<NodeId> {
    let star = p.ast.create(Kind::Star, []);
    let select = p.ast.select(&[star], false)?;
    Ok(p.ast.from_(select, from, false))
}

// py: parsers/prql.py::PRQLParser.TRANSFORM_PARSERS
fn transform(p: &mut Parser, name: &str, query: NodeId) -> Res {
    let query = match name {
        "DERIVE" => parse_selection(p, query, Parser::parse_expression, true)?,
        "SELECT" => parse_selection(p, query, Parser::parse_expression, false)?,
        "AGGREGATE" => parse_selection(p, query, parse_aggregate, false)?,
        "TAKE" => {
            return Ok(p
                .parse_number()?
                .map(|number| p.ast.limit(query, number, false)));
        }
        "FILTER" => {
            let condition = p.parse_disjunction()?;
            p.ast
                .where_(query, condition.as_slice(), true, false)?
        }
        "SORT" => parse_order_by(p, query)?,
        _ => {
            let kind = match name {
                "APPEND" => Kind::Union,
                "REMOVE" => Kind::Except,
                _ => Kind::Intersect,
            };
            let Some(table) = p.parse_table(TableArgs::default())? else {
                return Err(SqlglotError::parse("SQL cannot be None".to_owned()));
            };
            let other = select_all(p, table)?;
            p.ast.set_operation(kind, &[query, other], false, false)?
        }
    };
    Ok(Some(query))
}

// py: parsers/prql.py::PRQLParser._parse_selection
fn parse_selection(
    p: &mut Parser,
    query: NodeId,
    parse: fn(&mut Parser) -> Res,
    append: bool,
) -> Res<NodeId> {
    let selects = if p.match_(TokenType::L_BRACE) {
        let selects = p.parse_csv(parse)?;
        if !p.match_expr(TokenType::R_BRACE, Some(query)) {
            p.raise_error("Expecting }")?;
        }
        selects
    } else {
        parse(p)?.into_iter().collect()
    };

    let projections: Vec<(String, NodeId)> = p
        .ast
        .selects(query)?
        .into_iter()
        .map(|select| {
            let name = p.ast.alias_or_name(select).to_owned();
            let value = match p.ast.is(select, Kind::Alias) {
                true => p.ast.child(select, "this").unwrap_or(select),
                false => select,
            };
            (name, value)
        })
        .collect();

    let mut resolved = Vec::with_capacity(selects.len());
    for select in selects {
        // py: parsers/prql.py::_resolve_projection
        let replaced = p.ast.transform(select, |ast, node| {
            if ast.is(node, Kind::Column) {
                let name = ast.name(node);
                // A later projection of the same name wins
                if let Some(&(_, value)) = projections.iter().rev().find(|(key, _)| key == name) {
                    return ast.copy(value).into();
                }
            }
            node.into()
        });
        resolved.extend(replaced.as_node());
    }
    Ok(p.ast.query_select(query, &resolved, append, false)?)
}

// py: parsers/prql.py::PRQLParser._parse_ordered
fn parse_ordered(p: &mut Parser) -> Res {
    p.match_(TokenType::PLUS);
    let desc = p.match_(TokenType::DASH);
    let term = p.parse_ordered_base()?;
    if let Some(term) = term
        && desc
    {
        p.ast.set(term, "desc", true);
        p.ast.set(term, "nulls_first", false);
    }
    Ok(term)
}

// py: parsers/prql.py::PRQLParser._parse_order_by
fn parse_order_by(p: &mut Parser, query: NodeId) -> Res<NodeId> {
    let brace = p.match_(TokenType::L_BRACE);
    let expressions = p.parse_csv(Parser::parse_ordered)?;
    if brace && !p.match_(TokenType::R_BRACE) {
        p.raise_error("Expecting }")?;
    }
    let order = p.expression(Kind::Order, [("expressions", expressions.into())])?;
    Ok(p.ast.order_by(query, &[order], true, false)?)
}

// py: parsers/prql.py::PRQLParser._parse_aggregate
fn parse_aggregate(p: &mut Parser) -> Res {
    let mut alias = None;
    if p.next_type() == TokenType::ALIAS {
        alias = p.parse_id_var(true, None)?;
        p.match_(TokenType::ALIAS);
    }

    let name = p.curr_upper();
    if !p.has_function(&name)? {
        p.raise_error(&format!("Unsupported aggregation function {name}"))?;
        return Ok(None);
    }
    p.advance();
    let args = p.parse_column()?;
    let func = p.build_function(&name, args.into_iter().collect())?;
    match alias {
        Some(alias) => {
            let pairs = [("this", func.into()), ("alias", alias.into())];
            p.expression(Kind::Alias, pairs).map(Some)
        }
        None => Ok(func),
    }
}

// py: parsers/prql.py::PRQLParser._parse_expression
fn parse_expression(p: &mut Parser) -> Res {
    if p.next_type() == TokenType::ALIAS {
        let alias = p.parse_id_var(true, None)?;
        p.match_(TokenType::ALIAS);
        let this = p.parse_assignment()?;
        let pairs = [("this", this.into()), ("alias", alias.into())];
        return p.expression(Kind::Alias, pairs).map(Some);
    }
    p.parse_assignment()
}

// py: parsers/prql.py::PRQLParser._parse_table
fn parse_table(p: &mut Parser, _: TableArgs) -> Res {
    p.parse_table_parts(false, false, false)
}

// py: parsers/prql.py::PRQLParser._parse_from
fn parse_from(p: &mut Parser, joins: bool, skip_from_token: bool, _: bool) -> Res {
    if !skip_from_token && !p.match_(TokenType::FROM) {
        return Ok(None);
    }
    let comments = p.prev_comments.clone();
    let table = p.parse_table(TableArgs {
        joins,
        ..Default::default()
    })?;
    let from = p.ast.create(Kind::From, [("this", table.into())]);
    p.finish(from, comments).map(Some)
}
