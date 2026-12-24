//! Port of the parts of `sqlglot/optimizer/helpers.py` that the port calls.

use crate::ast::{Ast, Kind, NodeId};
use crate::optimizer::scope::walk_in_scope;

// py: optimizer/helpers.py::projection_has_aggregate
/// Only the form with an `aggregate_filter`, so nothing is cached in `meta`.
pub fn projection_has_aggregate(
    ast: &Ast,
    projection: NodeId,
    windows: &[NodeId],
    aggregate_filter: impl Fn(&Ast, NodeId) -> bool,
) -> bool {
    let is_aggregate = |node: NodeId| ast[node].kind.is_subclass(Kind::AggFunc);
    let mut windowed_aggregates = Vec::new();
    let mut remaining: Vec<NodeId> = windows.to_vec();

    for node in walk_in_scope(ast, projection) {
        if ast.is(node, Kind::Window) {
            let mut target = ast.child(node, "this");
            // parens, FILTER and IGNORE NULLS wrap that function without changing which one it is
            while let Some(inner) = target.filter(|&t| !ast[t].kind.is_subclass(Kind::Func)) {
                target = ast.child(inner, "this");
            }
            windowed_aggregates.extend(target.filter(|&t| is_aggregate(t)));

            // `WINDOW w1 AS (PARTITION BY SUM(x)), w2 AS (w1 ORDER BY 1)`: follow inheritance
            let mut name = ast.alias(node);
            while !name.is_empty() {
                // A dict keeps the last window of a name.
                let Some(&window) = remaining.iter().rev().find(|&&w| ast.name(w) == name) else {
                    break;
                };
                remaining.retain(|&w| ast.name(w) != name);
                if walk_in_scope(ast, window)
                    .into_iter()
                    .any(|n| is_aggregate(n) && aggregate_filter(ast, n))
                {
                    return true;
                }
                name = ast.alias(window);
            }
        } else if is_aggregate(node)
            && !windowed_aggregates.contains(&node)
            && aggregate_filter(ast, node)
        {
            return true;
        }
    }
    false
}
