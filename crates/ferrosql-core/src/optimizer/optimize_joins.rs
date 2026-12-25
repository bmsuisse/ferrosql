//! Port of `sqlglot/optimizer/optimize_joins.py`.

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
                // An ANTI join's ON clause is negated, so its conjuncts can't be extracted
                if ast.text(dep, "kind").to_uppercase() == "ANTI" {
                    continue;
                }
                // Only conjuncts can be extracted
                let Some(on) = ast.child(dep, "on").filter(|on| ast.is(*on, Kind::And)) else {
                    continue;
                };
                if other_table_names(ast, dep).len() < 2 {
                    continue;
                }
                let predicates: Vec<_> = ast.flatten(on, true).collect();
                for predicate in predicates {
                    if !ast.column_table_names(predicate, "").contains(&&*name) {
                        continue;
                    }
                    let truth = ast.create(Kind::Boolean, [("this", true.into())]);
                    ast.replace(predicate, truth);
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

/// Reorders joins by topological sort order based on predicate references.
// py: optimizer/optimize_joins.py::reorder_joins
pub fn reorder_joins(ast: &mut Ast, expression: NodeId) -> Result<NodeId, SqlglotError> {
    let froms: Vec<_> = ast.find_all(expression, &[Kind::From], true).collect();
    // sqlglot crashes on a FROM which is the root
    let parented: Vec<_> = froms
        .into_iter()
        .filter_map(|from| ast[from].parent.map(|parent| (from, parent)))
        .collect();
    for (from, parent) in parented {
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
        if !QUALIFIERS.iter().any(|key| ast.get(join, key).truthy()) {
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

// py: optimizer/optimize_joins.py::other_table_names
fn other_table_names(ast: &Ast, join: NodeId) -> BTreeSet<String> {
    let Some(on) = ast.child(join, "on") else {
        return BTreeSet::new();
    };
    let names = ast.column_table_names(on, ast.alias_or_name(join));
    names.into_iter().map(str::to_owned).collect()
}

/// Whether joins can be reordered without changing query semantics.
// py: optimizer/optimize_joins.py::_is_reorderable
pub fn is_reorderable(ast: &Ast, joins: &[NodeId]) -> bool {
    !joins.iter().any(|&join| {
        let kind = ast.text(join, "kind").to_uppercase();
        let method = ast.text(join, "method").to_uppercase();
        !ast.text(join, "side").is_empty()
            || matches!(kind.as_str(), "ASOF" | "ANY" | "PASTE")
            || matches!(method.as_str(), "ASOF" | "POSITIONAL")
            || ast.get(join, "nearest").truthy()
            || ast.alias_or_name(join).is_empty()
    })
}

/// The expression children of the list arg `key`.
fn nodes(ast: &Ast, id: NodeId, key: &str) -> Vec<NodeId> {
    let items = ast.get(id, key).items();
    items.iter().filter_map(Value::as_node).collect()
}
