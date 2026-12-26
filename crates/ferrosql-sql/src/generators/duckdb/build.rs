//! Rust spellings of the expression builders `DuckDBGenerator` calls.

use super::*;
use crate::ast::Ast;
use crate::errors::SqlglotError;
use crate::expressions::Convert;
use crate::generator::is_missing;

pub(super) type Res<T = NodeId> = Result<T, SqlglotError>;

pub(super) fn node2(ast: &mut Ast, kind: Kind, this: NodeId, expression: NodeId) -> NodeId {
    make!(ast, kind, this, expression)
}

pub(super) fn node1(ast: &mut Ast, kind: Kind, this: NodeId) -> NodeId {
    make!(ast, kind, this)
}

pub(super) fn op(ast: &mut Ast, a: NodeId, kind: Kind, b: NodeId) -> NodeId {
    ast.binop(a, kind, &Convert::Node(b), false)
}

pub(super) fn op_n(ast: &mut Ast, a: NodeId, kind: Kind, n: i64) -> NodeId {
    let b = num(ast, n);
    op(ast, a, kind, b)
}

pub(super) fn num(ast: &mut Ast, n: i64) -> NodeId {
    ast.number(&n.to_string())
}

pub(super) fn null(ast: &mut Ast) -> NodeId {
    make!(ast, Kind::Null)
}

pub(super) fn boolean(ast: &mut Ast, value: bool) -> NodeId {
    make!(ast, Kind::Boolean, this = value)
}

pub(super) fn var(ast: &mut Ast, name: &str) -> NodeId {
    make!(ast, Kind::Var, this = name)
}

pub(super) fn is_null(ast: &mut Ast, a: NodeId) -> NodeId {
    let null = null(ast);
    ast.is_(a, &Convert::Node(null))
}

pub(super) fn if_(ast: &mut Ast, this: NodeId, then: NodeId, otherwise: NodeId) -> NodeId {
    make!(ast, Kind::If, this, true = then, false = otherwise)
}

pub(super) fn case(
    ast: &mut Ast,
    operand: Option<NodeId>,
    branches: &[(NodeId, NodeId)],
    default: Option<NodeId>,
) -> Res {
    let parts = branches
        .iter()
        .flat_map(|&(condition, then)| [condition, then]);
    given(ast, parts.chain(default))?;
    let case = ast.case(operand, true);
    for &(condition, then) in branches {
        ast.when(case, condition, then, false);
    }
    if let Some(default) = default {
        ast.else_(case, default, false);
    }
    Ok(case)
}

pub(super) fn given(ast: &Ast, nodes: impl IntoIterator<Item = NodeId>) -> Res<()> {
    match nodes.into_iter().any(|node| is_missing(ast, node)) {
        true => Err(SqlglotError::parse("SQL cannot be None".to_owned())),
        false => Ok(()),
    }
}

pub(super) fn template(ast: &mut Ast, sql: &str, args: &[(&str, NodeId)]) -> Res {
    given(ast, args.iter().map(|&(_, node)| node))?;
    fill(ast, sql, args)
}

pub(super) fn fill(ast: &mut Ast, sql: &str, args: &[(&str, NodeId)]) -> Res {
    let parsed = helpers::maybe_parse(ast, sql)?;
    let args: Vec<(&str, Convert)> = args
        .iter()
        .filter(|&&(_, node)| !is_missing(ast, node))
        .map(|&(name, node)| (name, Convert::Node(node)))
        .collect();
    let filled = ast.replace_placeholders(parsed, &[], &args);
    // the root of a template is never a placeholder, so it is filled in place
    Ok(filled.as_node().unwrap_or(parsed))
}

pub(super) fn int_of(ast: &Ast, id: NodeId) -> Option<i64> {
    let negative = ast.is(id, Kind::Neg);
    let literal = match negative {
        true => ast.child(id, "this")?,
        false => id,
    };
    if !ast.is(literal, Kind::Literal) || ast.is_string(literal) {
        return None;
    }
    let value: i64 = ast.name(literal).parse().ok()?;
    Some(if negative { -value } else { value })
}

pub(super) fn sql_of(g: &mut Generator, sql: &str, args: &[(&str, NodeId)]) -> Sql {
    let node = fill(&mut g.ast, sql, args)?;
    g.sql(node)
}
