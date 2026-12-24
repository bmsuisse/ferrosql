//! Rust spellings of the expression builders `DuckDBGenerator` calls.

use super::*;
use crate::ast::Ast;
use crate::errors::SqlglotError;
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
) -> NodeId {
    let case = ast.case(operand, true);
    for &(condition, then) in branches {
        ast.when(case, condition, then, false);
    }
    if let Some(default) = default {
        ast.else_(case, default, false);
    }
    case
}

/// `exp.replace_placeholders(exp.maybe_parse(template), **args)`. With the placeholders spelled
/// as arguments this is also `exp.func(..)`, which runs the same builders of the base dialect.
pub(super) fn template(ast: &mut Ast, sql: &str, args: &[(&str, NodeId)]) -> Res {
    let parsed = helpers::maybe_parse(ast, sql)?;
    let args: Vec<(&str, Convert)> = args
        .iter()
        .map(|&(name, node)| (name, Convert::Node(node)))
        .collect();
    let filled = ast.replace_placeholders(parsed, &[], &args);
    filled
        .as_node()
        .ok_or_else(|| SqlglotError::Value("empty template".to_owned()))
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

/// The type `annotate_types` would give, where it needs no inference.
pub(super) fn inferred(ast: &Ast, id: NodeId) -> Res<DType> {
    if ast.type_of(id).is_none()
        && ast.is_any(id, &[Kind::Cast, Kind::TryCast])
        && let Some(to) = ast.child(id, "to")
        && let Some(dtype) = ast.this(to).as_dtype()
    {
        return Ok(dtype);
    }
    helpers::known_type(ast, id)
}

pub(super) fn sql_of(g: &mut Generator, sql: &str, args: &[(&str, NodeId)]) -> Sql {
    let node = template(&mut g.ast, sql, args)?;
    g.sql(node)
}
