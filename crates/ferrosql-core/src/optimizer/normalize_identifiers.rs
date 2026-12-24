//! Port of `sqlglot/optimizer/normalize_identifiers.py`, with `Dialect.normalize_identifier`.

use std::borrow::Cow;

use crate::ast::{Ast, Kind, NodeId, Value, Walk};
use crate::dialects::{Dialect, NormalizationStrategy};

// py: optimizer/normalize_identifiers.py::normalize_identifiers
pub fn normalize_identifiers(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    store_original_column_identifiers: bool,
) {
    let mut walk = Walk::new(expression, true);
    while let Some(node) = walk.next(ast) {
        if ast[node].meta.get("case_sensitive").truthy() {
            walk.prune();
            continue;
        }
        // A dot chain is recorded once, at its outermost Dot
        if store_original_column_identifiers
            && ast.is_any(node, &[Kind::Column, Kind::Dot])
            && !ast[node]
                .parent
                .is_some_and(|parent| ast.is(parent, Kind::Dot))
        {
            store_dot_parts(ast, node);
        }
        if ast.is(node, Kind::Identifier) {
            normalize_identifier(ast, node, dialect);
        }
    }
}

fn store_dot_parts(ast: &mut Ast, node: NodeId) {
    let (root, dot_parts) = if ast.is(node, Kind::Column) {
        (node, part_names(ast, node))
    } else if ast.is_star(node) {
        return;
    } else {
        let mut root = node;
        let mut dot_parts = Vec::new();
        while ast.is(root, Kind::Dot) {
            if let Some(expression) = ast.child(root, "expression") {
                dot_parts.push(Value::from(ast.name(expression)));
            }
            match ast.child(root, "this") {
                Some(this) => root = this,
                None => break,
            }
        }
        dot_parts.reverse();
        // The chain may be rooted at a column (j.k), or at an arbitrary expression (f().k)
        if ast.is(root, Kind::Column) {
            let mut parts = part_names(ast, root);
            parts.append(&mut dot_parts);
            dot_parts = parts;
        }
        (root, dot_parts)
    };
    ast[root]
        .meta
        .insert(Cow::Borrowed("dot_parts"), Value::List(dot_parts));
}

/// `[p.name for p in column.parts]`.
fn part_names(ast: &Ast, column: NodeId) -> Vec<Value> {
    ["catalog", "db", "table", "this"]
        .iter()
        .filter_map(|key| ast.child(column, key))
        .map(|part| Value::from(ast.name(part)))
        .collect()
}

/// Folds the case of an identifier the way `dialect` resolves it.
// py: dialects/dialect.py::Dialect.normalize_identifier
pub fn normalize_identifier(ast: &mut Ast, expression: NodeId, dialect: &Dialect) {
    use NormalizationStrategy as Strategy;

    if !ast.is(expression, Kind::Identifier) {
        return;
    }
    let strategy = dialect.normalization_strategy;
    match strategy {
        Strategy::CaseSensitive => return,
        Strategy::CaseInsensitiveExceptTables => {
            let mut parent = ast[expression].parent;
            while let Some(dot) = parent.filter(|parent| ast.is(*parent, Kind::Dot)) {
                parent = ast[dot].parent;
            }
            // Table and UDF names are case-sensitive
            let is_name = parent.is_some_and(|parent| {
                ast.is(parent, Kind::UserDefinedFunction)
                    || (ast.is(parent, Kind::Table)
                        && !ast.text(parent, "db").is_empty()
                        && (ast[parent].meta.get("quoted_table").truthy()
                            || !ast[parent].meta.get("maybe_column").truthy()))
            });
            if is_name || ast[expression].meta.get("is_table").truthy() {
                return;
            }
        }
        _ => {
            if ast.get(expression, "quoted").truthy() && strategy != Strategy::CaseInsensitive {
                return;
            }
        }
    }
    let Some(this) = ast.this(expression).as_str() else {
        return;
    };
    let upper = strategy == Strategy::Uppercase;
    let normalized = match (upper, dialect.ascii_only_normalization) {
        (true, true) => this.to_ascii_uppercase(),
        (true, false) => this.to_uppercase(),
        (false, true) => this.to_ascii_lowercase(),
        (false, false) => this.to_lowercase(),
    };
    ast.set(expression, "this", normalized);
}
