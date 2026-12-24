//! Port of the predicates of `sqlglot/optimizer/helpers.py` which the rules share.

use super::scope::{find_all_in_scope, walk_in_scope};
use crate::ast::{Ast, Kind, NodeId, Value};

// py: optimizer/helpers.py::is_implicit_group_by_all
pub fn is_implicit_group_by_all(ast: &Ast, select: NodeId) -> bool {
    ast.child(select, "group").is_some_and(|group| {
        ast.get(group, "all").truthy()
            && !["expressions", "cube", "rollup", "grouping_sets"]
                .iter()
                .any(|key| ast.get(group, key).truthy())
    })
}

// py: optimizer/helpers.py::is_auto_grouping_element
pub fn is_auto_grouping_element(ast: &Ast, key: NodeId) -> bool {
    ast.is(key, Kind::Var) && ast.name(key).to_uppercase() == "AUTO"
}

// py: optimizer/helpers.py::has_implicit_grouping
pub fn has_implicit_grouping(ast: &Ast, select: NodeId) -> bool {
    let Some(group) = ast.child(select, "group") else {
        return false;
    };
    let keys = ast.expressions(group);
    if keys.is_empty() {
        return is_implicit_group_by_all(ast, select);
    }
    keys.iter()
        .filter_map(Value::as_node)
        .any(|key| is_auto_grouping_element(ast, key))
}

/// Whether `projection` aggregates, itself or through a named window of `windows`.
/// With an `aggregate_filter` only the aggregates it accepts count, and nothing is cached.
// py: optimizer/helpers.py::projection_has_aggregate
pub fn projection_has_aggregate(
    ast: &mut Ast,
    projection: NodeId,
    windows: &[NodeId],
    aggregate_filter: Option<fn(&Ast, NodeId) -> bool>,
) -> bool {
    let mut windowed = Vec::new();
    let mut remaining: Vec<(String, NodeId)> = Vec::new();
    for &window in windows {
        let name = ast.name(window).to_owned();
        match remaining.iter_mut().find(|(known, _)| *known == name) {
            Some(entry) => entry.1 = window,
            None => remaining.push((name, window)),
        }
    }
    for node in walk_in_scope(ast, projection) {
        if ast.is(node, Kind::Window) {
            let mut target = ast.child(node, "this");
            // parens, FILTER and IGNORE NULLS wrap the function without changing which it is
            while let Some(inner) = target.filter(|inner| !ast.is(*inner, Kind::Func)) {
                target = ast.child(inner, "this");
            }
            windowed.extend(target.filter(|target| ast.is(*target, Kind::AggFunc)));
            let mut name = ast.alias(node).to_owned();
            // Named window inheritance: WINDOW w1 AS (...), w2 AS (w1 ORDER BY 1)
            while !name.is_empty() {
                let Some(at) = remaining.iter().position(|(known, _)| *known == name) else {
                    break;
                };
                let (_, window) = remaining.remove(at);
                let has = match aggregate_filter {
                    Some(filter) => find_all_in_scope(ast, window, Kind::AggFunc)
                        .into_iter()
                        .any(|agg| filter(ast, agg)),
                    None => match ast[window].meta.get("window_has_aggregate") {
                        Value::Bool(has) => *has,
                        _ => {
                            let has = !find_all_in_scope(ast, window, Kind::AggFunc).is_empty();
                            ast[window].meta.insert("window_has_aggregate".into(), has);
                            has
                        }
                    },
                };
                if has {
                    return true;
                }
                name = ast.alias(window).to_owned();
            }
        } else if ast.is(node, Kind::AggFunc)
            && !windowed.contains(&node)
            && aggregate_filter.is_none_or(|filter| filter(ast, node))
        {
            return true;
        }
    }
    false
}
