use super::simplify::{Simplifier, flatten};
use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::Dialect;
use crate::errors::SqlglotError;
use crate::transforms::find_all_in_scope;

pub const MAX_DISTANCE: u64 = 128;

/// Rewrites the tree into conjunctive normal form, or disjunctive normal form with `dnf`.
// py: optimizer/normalize.py::normalize
pub fn normalize(
    ast: &mut Ast,
    mut expression: NodeId,
    dnf: bool,
    max_distance: u64,
) -> Result<NodeId, SqlglotError> {
    let dialect = Dialect::get_or_raise("")?;
    let simplifier = Simplifier::new(&dialect, false);

    let connectors: Vec<_> = ast
        .walk_pruned(expression, true, |id| ast.is(id, Kind::Connector))
        .collect();
    for node in connectors {
        if !ast.is(node, Kind::Connector) || normalized(ast, node, dnf) {
            continue;
        }
        let root = node == expression;
        let original = ast.copy(node);

        rewrite_between(ast, node, &simplifier)?;
        if normalization_distance(ast, node, dnf, max_distance) > i128::from(max_distance) {
            return Ok(expression);
        }

        let mut current = node;
        loop {
            let start = ast.hash(current);
            match distributive_law(ast, current, dnf, max_distance, &simplifier) {
                Ok(next) => current = next,
                Err(SqlglotError::Optimize(_)) => {
                    ast.replace(node, original);
                    return Ok(if root { original } else { expression });
                }
                Err(error) => return Err(error),
            }
            if start == ast.hash(current) {
                break;
            }
        }
        ast.replace(node, current);
        if root {
            expression = current;
        }
    }
    Ok(expression)
}

fn rewrite_between(
    ast: &mut Ast,
    node: NodeId,
    simplifier: &Simplifier,
) -> Result<(), SqlglotError> {
    let mut failed = None;
    ast.transform(node, |ast, child| {
        match simplifier.rewrite_between(ast, child) {
            Ok(new) => Value::Node(new),
            Err(error) => {
                failed.get_or_insert(error);
                Value::Node(child)
            }
        }
    });
    failed.map_or(Ok(()), Err)
}

/// Whether the expression is in the normal form of interest.
// py: optimizer/normalize.py::normalized
pub fn normalized(ast: &Ast, expression: NodeId, dnf: bool) -> bool {
    let (ancestor, root) = match dnf {
        true => (Kind::And, Kind::Or),
        false => (Kind::Or, Kind::And),
    };
    !find_all_in_scope(ast, expression, root)
        .into_iter()
        .any(|connector| ast.find_ancestor(connector, &[ancestor]).is_some())
}

// py: optimizer/normalize.py::normalization_distance
/// The difference in predicate count from the normal form, counted no further than `max`.
pub fn normalization_distance(ast: &Ast, expression: NodeId, dnf: bool, max: u64) -> i128 {
    let connectors = ast.find_all(expression, &[Kind::Connector], true).count();
    let mut total = -(connectors as i128 + 1);
    predicate_lengths(ast, expression, dnf, max, 0, &mut |length| {
        total += i128::from(length);
        total <= i128::from(max)
    });
    total
}

/// Yields the predicate lengths when expanded to normal form; `yield_` returns whether the
/// caller wants more.
// py: optimizer/normalize.py::_predicate_lengths
fn predicate_lengths(
    ast: &Ast,
    expression: NodeId,
    dnf: bool,
    max: u64,
    depth: u64,
    yield_: &mut dyn FnMut(u64) -> bool,
) -> bool {
    ferrosql_base::helper::maybe_grow(|| {
        if depth > max {
            return yield_(depth);
        }
        let expression = ast.unnest(expression);
        let operands = ast
            .child(expression, "this")
            .zip(ast.child(expression, "expression"));
        let Some((left, right)) = operands.filter(|_| ast.is(expression, Kind::Connector)) else {
            return yield_(1);
        };
        let depth = depth + 1;
        let crosses = ast.is(expression, if dnf { Kind::And } else { Kind::Or });
        if crosses {
            predicate_lengths(ast, left, dnf, max, depth, &mut |a| {
                predicate_lengths(ast, right, dnf, max, depth, &mut |b| {
                    yield_(a.saturating_add(b))
                })
            })
        } else {
            predicate_lengths(ast, left, dnf, max, depth, yield_)
                && predicate_lengths(ast, right, dnf, max, depth, yield_)
        }
    })
}

/// x OR (y AND z) -> (x OR y) AND (x OR z)
// py: optimizer/normalize.py::distributive_law
fn distributive_law(
    ast: &mut Ast,
    expression: NodeId,
    dnf: bool,
    max_distance: u64,
    simplifier: &Simplifier,
) -> Result<NodeId, SqlglotError> {
    ferrosql_base::helper::maybe_grow(|| {
        if normalized(ast, expression, dnf) {
            return Ok(expression);
        }
        let distance = normalization_distance(ast, expression, dnf, max_distance);
        if distance > i128::from(max_distance) {
            return Err(SqlglotError::Optimize(format!(
                "Normalization distance {distance} exceeds max {max_distance}"
            )));
        }
        let mut failed = None;
        ast.replace_children(expression, |ast, child| {
            if failed.is_none() {
                match distributive_law(ast, child, dnf, max_distance, simplifier) {
                    Ok(new) => return Value::Node(new),
                    Err(error) => failed = Some(error),
                }
            }
            Value::Node(child)
        });
        if let Some(error) = failed {
            return Err(error);
        }
        let (to, from) = match dnf {
            true => (Kind::Or, Kind::And),
            false => (Kind::And, Kind::Or),
        };
        if ast.is(expression, from)
            && let [a, b] = ast.unnest_operands(expression)[..]
        {
            let (a_is, b_is) = (ast.is(a, to), ast.is(b, to));
            let count = |id| ast.find_all(id, &[Kind::Connector], true).count();
            let pair = if a_is && b_is {
                Some(if count(a) > count(b) { (a, b) } else { (b, a) })
            } else if a_is {
                Some((b, a))
            } else if b_is {
                Some((a, b))
            } else {
                None
            };
            if let Some((a, b)) = pair {
                return distribute(ast, a, b, from, to, simplifier);
            }
        }
        Ok(expression)
    })
}

// py: optimizer/normalize.py::_distribute
fn distribute(
    ast: &mut Ast,
    a: NodeId,
    b: NodeId,
    from: Kind,
    to: Kind,
    simplifier: &Simplifier,
) -> Result<NodeId, SqlglotError> {
    let (Some(left), Some(right)) = (ast.child(b, "this"), ast.child(b, "expression")) else {
        return Ok(a);
    };
    let cross = |ast: &mut Ast, c: NodeId| -> Result<NodeId, SqlglotError> {
        let mut terms = Vec::new();
        for other in [left, right] {
            let term = combine(ast, from, &[c, other], true)?;
            let term = flatten(ast, term);
            terms.push(simplifier.uniq_sort(ast, term, true)?);
        }
        combine(ast, to, &terms, false)
    };
    // Connectors of the same polarity: distribute `b` across the children of `a`
    if ast.is(a, Kind::Connector) && ast.is(a, ast[b].kind) {
        let mut failed = None;
        ast.replace_children(a, |ast, child| match cross(ast, child) {
            Ok(new) => Value::Node(new),
            Err(error) => {
                failed.get_or_insert(error);
                Value::Node(child)
            }
        });
        return failed.map_or(Ok(a), Err);
    }
    cross(ast, a)
}

fn combine(
    ast: &mut Ast,
    kind: Kind,
    operands: &[NodeId],
    copy: bool,
) -> Result<NodeId, SqlglotError> {
    Ok(match kind {
        Kind::And => ast.and_(operands, copy, true)?,
        _ => ast.or_(operands, copy, true)?,
    })
}
