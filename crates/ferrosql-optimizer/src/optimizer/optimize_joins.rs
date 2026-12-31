//! Join reordering, cross-join elimination and join normalization.

use ferrosql_sql::ast::nodes;
use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::errors::SqlglotError;
use crate::helper::tsort;

const QUALIFIERS: [&str; 6] = ["on", "using", "side", "kind", "method", "nearest"];

/// Removes cross joins if possible and reorders joins based on predicate dependencies.
// py: optimizer/optimize_joins.py::optimize_joins
pub fn optimize_joins(ast: &mut Ast, expression: NodeId) -> Result<NodeId, SqlglotError> {
    let selects: Vec<_> = ast.find_all(expression, &[Kind::Select], true).collect();
    for select in selects {
        let joins = nodes(ast, select, "joins");
        if !is_reorderable(ast, &joins) {
            continue;
        }
        let mut references: Vec<(String, Vec<NodeId>)> = Vec::new();
        let mut cross_joins = Vec::new();
        for &join in &joins {
            let tables = other_table_names(ast, join);
            if tables.is_empty() {
                cross_joins.push((ast.alias_or_name(join).to_owned(), join));
                continue;
            }
            for table in tables {
                match references.iter_mut().find(|(name, _)| *name == table) {
                    Some((_, dependents)) => dependents.push(join),
                    None => references.push((table, vec![join])),
                }
            }
        }
        for (name, join) in cross_joins {
            let dependents = references.iter().find(|(table, _)| *table == name);
            for &dep in dependents.map_or(&[][..], |(_, dependents)| dependents) {
                // An ANTI join's ON clause is negated, so its conjuncts can't be extracted.
                // Unlike sqlglot, nor a SEMI join's: its right side is not visible outside it.
                if matches!(
                    ast.text(dep, "kind").to_uppercase().as_str(),
                    "SEMI" | "ANTI"
                ) {
                    continue;
                }
                // Only conjuncts can be extracted
                let Some(on) = ast.child(dep, "on").filter(|on| ast.is(*on, Kind::And)) else {
                    continue;
                };
                if other_table_names(ast, dep).len() < 2 {
                    continue;
                }
                let mut predicates: Vec<_> = ast.flatten(on, true).collect();
                predicates.retain(|&p| ast.column_table_names(p, "").contains(&&*name));
                let truths: Vec<_> = predicates
                    .iter()
                    .map(|&predicate| {
                        let truth = ast.create(Kind::Boolean, [("this", true.into())]);
                        ast.replace(predicate, truth);
                        truth
                    })
                    .collect();
                // Unlike sqlglot, not where the tables would then depend on each other
                if predicates.iter().any(|&p| {
                    let read = ast.column_table_names(p, &name);
                    read.iter().any(|table| depends(ast, &joins, table, &name))
                }) {
                    for (truth, predicate) in truths.into_iter().zip(predicates) {
                        ast.replace(truth, predicate);
                    }
                    continue;
                }
                for predicate in predicates {
                    let mut conditions: Vec<_> = ast.child(join, "on").into_iter().collect();
                    conditions.push(predicate);
                    let combined = ast.and_(&conditions, false, true)?;
                    ast.on(join, &[combined], false, false)?;
                }
            }
        }
    }
    let expression = reorder_joins(ast, expression)?;
    Ok(normalize(ast, expression))
}

/// Whether the join of `table` needs that of `other`, directly or through further ones.
fn depends(ast: &Ast, joins: &[NodeId], table: &str, other: &str) -> bool {
    let mut open = vec![table.to_owned()];
    let mut seen = BTreeSet::new();
    while let Some(table) = open.pop() {
        for &join in joins
            .iter()
            .filter(|&&join| ast.alias_or_name(join) == table)
        {
            for needed in other_table_names(ast, join) {
                if needed == other {
                    return true;
                }
                if seen.insert(needed.clone()) {
                    open.push(needed);
                }
            }
        }
    }
    false
}

/// Reorders joins by topological sort order based on predicate references.
// py: optimizer/optimize_joins.py::reorder_joins
pub fn reorder_joins(ast: &mut Ast, expression: NodeId) -> Result<NodeId, SqlglotError> {
    let froms: Vec<_> = ast.find_all(expression, &[Kind::From], true).collect();
    for from in froms {
        let Some(parent) = ast[from].parent else {
            return Err(SqlglotError::Optimize(
                "FROM clause without parent expression".to_owned(),
            ));
        };
        let joins = nodes(ast, parent, "joins");
        if !is_reorderable(ast, &joins) {
            continue;
        }
        let mut by_name = BTreeMap::new();
        for &join in &joins {
            by_name.insert(ast.alias_or_name(join).to_owned(), join);
        }
        let mut dag: BTreeMap<String, BTreeSet<String>> = by_name
            .iter()
            .map(|(name, &join)| (name.clone(), other_table_names(ast, join)))
            .collect();
        let from_name = ast.alias_or_name(from);
        let order = tsort(&mut dag).map_err(|error| SqlglotError::Value(error.to_string()))?;
        let ordered = order
            .iter()
            .filter(|name| *name != from_name)
            .filter_map(|name| by_name.get(name))
            .map(|&join| Value::Node(join))
            .collect();
        ast.set(parent, "joins", Value::List(ordered));
    }
    Ok(expression)
}

/// Removes INNER and OUTER from joins as they are optional.
// py: optimizer/optimize_joins.py::normalize
pub fn normalize(ast: &mut Ast, expression: NodeId) -> NodeId {
    let joins: Vec<_> = ast.find_all(expression, &[Kind::Join], true).collect();
    for join in joins {
        let kind = ast.text(join, "kind").to_uppercase();
        let method = ast.text(join, "method").to_uppercase();
        if matches!(kind.as_str(), "ASOF" | "PASTE")
            || matches!(method.as_str(), "ASOF" | "POSITIONAL")
            || ast.get(join, "nearest").truthy()
        {
            continue;
        }
        if is_comma(ast, join) {
            // A comma binds looser than a later RIGHT or FULL join: CROSS JOIN would regroup them
            if is_followed_by_right_or_full(ast, join) {
                continue;
            }
            ast.set(join, "kind", "CROSS");
        }
        let kind = ast.text(join, "kind").to_uppercase();
        if kind == "CROSS" {
            // SQLite and MySQL allow CROSS JOIN predicates, which must keep filtering rows
            let filters = ast.child(join, "on").is_some_and(|on| {
                !(ast[on].kind == Kind::Boolean && ast.get(on, "this") == &Value::Bool(true))
            });
            if ast.get(join, "using").truthy() || filters {
                ast.set(join, "kind", Value::None);
            } else {
                ast.set(join, "on", Value::None);
            }
        } else {
            if matches!(kind.as_str(), "INNER" | "OUTER") {
                ast.set(join, "kind", Value::None);
            }
            if !ast.get(join, "on").truthy() && !ast.get(join, "using").truthy() {
                let truth = ast.create(Kind::Boolean, [("this", true.into())]);
                ast.set(join, "on", truth);
            }
        }
    }
    expression
}

/// Whether `join` has nothing but its table, as in `FROM a, b`.
pub(super) fn is_comma(ast: &Ast, join: NodeId) -> bool {
    !QUALIFIERS.iter().any(|key| ast.get(join, key).truthy())
}

/// Whether a RIGHT or FULL join comes after `join` in the same list (sqlglot #9006).
pub(super) fn is_followed_by_right_or_full(ast: &Ast, join: NodeId) -> bool {
    let (Some(parent), Some(index)) = (ast[join].parent, ast[join].index) else {
        return false;
    };
    let later = ast.get(parent, "joins").items().iter().skip(index + 1);
    later
        .filter_map(Value::as_node)
        .any(|join| ["RIGHT", "FULL"].contains(&ast.side(join).as_str()))
}

// py: optimizer/optimize_joins.py::other_table_names
fn other_table_names(ast: &Ast, join: NodeId) -> BTreeSet<String> {
    let Some(on) = ast.child(join, "on") else {
        return BTreeSet::new();
    };
    let mut names = BTreeSet::new();
    let exclude = ast.alias_or_name(join);
    let mut stack: Vec<(NodeId, Vec<&str>)> = vec![(on, Vec::new())];
    while let Some((node, bound)) = stack.pop() {
        if ast.is(node, Kind::Column) {
            let table = ast.text(node, "table");
            if !table.is_empty() && table != exclude && !bound.contains(&table) {
                names.insert(table.to_owned());
            }
            continue;
        }
        let next_bound = if ast.is(node, Kind::Select) {
            let mut next = bound;
            next.extend(
                ast.child(node, "from_")
                    .into_iter()
                    .chain(nodes(ast, node, "joins"))
                    .map(|n| ast.alias_or_name(n))
                    .filter(|alias| !alias.is_empty()),
            );
            next
        } else {
            bound
        };
        for child in ast.iter_expressions(node) {
            stack.push((child, next_bound.clone()));
        }
    }
    names
}

/// Whether joins can be reordered without changing query semantics.
// py: optimizer/optimize_joins.py::_is_reorderable
pub fn is_reorderable(ast: &Ast, joins: &[NodeId]) -> bool {
    let mut seen = (joins.len() > 16).then(BTreeSet::new);
    !joins.iter().enumerate().any(|(i, &join)| {
        let kind = ast.text(join, "kind").to_uppercase();
        let method = ast.text(join, "method").to_uppercase();
        let alias = ast.alias_or_name(join);
        !ast.text(join, "side").is_empty()
            || matches!(kind.as_str(), "SEMI" | "ANTI" | "ASOF" | "ANY" | "PASTE")
            || matches!(method.as_str(), "ASOF" | "POSITIONAL")
            || ast.get(join, "nearest").truthy()
            || alias.is_empty()
            || match &mut seen {
                Some(set) => !set.insert(alias),
                None => joins[..i]
                    .iter()
                    .any(|&prev| ast.alias_or_name(prev) == alias),
            }
    })
}
