//! Rust spellings of the expression builders `DuckDBGenerator` calls.

use super::*;
use crate::ast::Ast;
use crate::errors::SqlglotError;
use crate::generator::is_missing;
use crate::expressions::Convert;

pub(super) type Res<T = NodeId> = Result<T, SqlglotError>;

/// `this <op> expression` with the operands attached as they are.
pub(super) fn node2(ast: &mut Ast, kind: Kind, this: NodeId, expression: NodeId) -> NodeId {
    ast.create(kind, [("this", this.into()), ("expression", expression.into())])
}

pub(super) fn node1(ast: &mut Ast, kind: Kind, this: NodeId) -> NodeId {
    ast.create(kind, [("this", this.into())])
}

/// A Python operator: `a + b` copies and wraps both sides.
pub(super) fn op(ast: &mut Ast, a: NodeId, kind: Kind, b: NodeId) -> NodeId {
    ast.binop(a, kind, &Convert::Node(b), false)
}

/// `a <op> number`.
pub(super) fn op_n(ast: &mut Ast, a: NodeId, kind: Kind, n: i64) -> NodeId {
    let b = num(ast, n);
    op(ast, a, kind, b)
}

pub(super) fn num(ast: &mut Ast, n: i64) -> NodeId {
    ast.number(&n.to_string())
}

pub(super) fn null(ast: &mut Ast) -> NodeId {
    ast.create(Kind::Null, [])
}

pub(super) fn boolean(ast: &mut Ast, value: bool) -> NodeId {
    ast.create(Kind::Boolean, [("this", value.into())])
}

pub(super) fn var(ast: &mut Ast, name: &str) -> NodeId {
    ast.create(Kind::Var, [("this", name.into())])
}

/// `a.is_(exp.null())`.
pub(super) fn is_null(ast: &mut Ast, a: NodeId) -> NodeId {
    let null = null(ast);
    ast.is_(a, &Convert::Node(null))
}

pub(super) fn if_(ast: &mut Ast, this: NodeId, then: NodeId, otherwise: NodeId) -> NodeId {
    let args = [
        ("this", this.into()),
        ("true", then.into()),
        ("false", otherwise.into()),
    ];
    ast.create(Kind::If, args)
}

/// `exp.case(operand).when(..).else_(..)`.
pub(super) fn case(
    ast: &mut Ast,
    operand: Option<NodeId>,
    branches: &[(NodeId, NodeId)],
    default: Option<NodeId>,
) -> Res {
    let parts = branches.iter().flat_map(|&(condition, then)| [condition, then]);
    given(ast, parts.chain(default))?;
    let case = ast.case(operand, true);
    for &(condition, then) in branches {
        ast.when(case, condition, then, false);
    }
    default.into_iter().for_each(|default| {
        ast.else_(case, default, false);
    });
    Ok(case)
}

/// Python's builders raise on the `None` that `required` stands in for.
pub(super) fn given(ast: &Ast, nodes: impl IntoIterator<Item = NodeId>) -> Res<()> {
    match nodes.into_iter().any(|node| is_missing(ast, node)) {
        true => Err(SqlglotError::parse("SQL cannot be None".to_owned())),
        false => Ok(()),
    }
}

/// `exp.func(..)` spelled with placeholders, which runs the builders of the base dialect.
pub(super) fn template(ast: &mut Ast, sql: &str, args: &[(&str, NodeId)]) -> Res {
    given(ast, args.iter().map(|&(_, node)| node))?;
    fill(ast, sql, args)
}

/// `exp.replace_placeholders(exp.maybe_parse(template), **args)`: a `None` leaves its placeholder.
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

/// `int(literal.to_py())` of an `is_int` node.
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
