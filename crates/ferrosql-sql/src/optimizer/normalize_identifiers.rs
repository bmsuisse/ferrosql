//! Folds identifier case, per dialect.

use crate::ast::{Ast, Kind, NodeId, Value};
use crate::dialects::{Dialect, NormalizationStrategy};

fn is_case_sensitive(ast: &Ast, id: NodeId) -> bool {
    ast[id].meta.get("case_sensitive").truthy()
}

/// Folds the case of an identifier as `dialect` resolves it.
// py: dialects/dialect.py::Dialect.normalize_identifier
pub fn normalize_identifier(ast: &mut Ast, id: NodeId, dialect: &Dialect) -> NodeId {
    use NormalizationStrategy as Strategy;
    if !ast.is(id, Kind::Identifier) {
        return id;
    }
    let strategy = dialect.normalization_strategy;
    let quoted = ast.get(id, "quoted").truthy();
    match strategy {
        Strategy::CaseSensitive => return id,
        Strategy::CaseInsensitiveExceptTables => {
            let mut parent = ast[id].parent;
            while let Some(dot) = parent.filter(|p| ast.is(*p, Kind::Dot)) {
                parent = ast[dot].parent;
            }
            let qualified_table = parent.is_some_and(|p| {
                ast.is(p, Kind::Table)
                    && !ast.text(p, "db").is_empty()
                    && (ast[p].meta.get("quoted_table").truthy()
                        || !ast[p].meta.get("maybe_column").truthy())
            });
            if parent.is_some_and(|p| ast.is(p, Kind::UserDefinedFunction))
                || qualified_table
                || ast[id].meta.get("is_table").truthy()
            {
                return id;
            }
        }
        Strategy::CaseInsensitive | Strategy::CaseInsensitiveUppercase => {}
        _ if quoted => return id,
        _ => {}
    }
    let upper = matches!(
        strategy,
        Strategy::Uppercase | Strategy::CaseInsensitiveUppercase
    );
    let Some(text) = ast.this(id).as_str() else {
        return id;
    };
    let already = if upper {
        !text.bytes().any(|b| b.is_ascii_lowercase())
            && (dialect.ascii_only_normalization || text.is_ascii())
    } else {
        !text.bytes().any(|b| b.is_ascii_uppercase())
            && (dialect.ascii_only_normalization || text.is_ascii())
    };
    if already {
        return id;
    }
    let normalized = match (upper, dialect.ascii_only_normalization) {
        (true, true) => text.to_ascii_uppercase(),
        (true, false) => text.to_uppercase(),
        (false, true) => text.to_ascii_lowercase(),
        (false, false) => text.to_lowercase(),
    };
    ast.set(id, "this", Value::from(normalized));
    id
}

/// Normalizes every identifier below `expression` in place.
///
/// ```
/// use ferrosql_core::dialects::Dialect;
/// use ferrosql_core::optimizer::normalize_identifiers::normalize_identifiers;
///
/// let dialect = Dialect::get_or_raise("snowflake")?;
/// let (mut ast, root) = dialect.parse_one("SELECT a FROM \"b\"", Default::default())?;
/// normalize_identifiers(&mut ast, root, &dialect, false);
/// let sql = dialect.generate(&mut ast, root, Default::default())?;
/// assert_eq!(sql, "SELECT A FROM \"b\"");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
// py: optimizer/normalize_identifiers.py::normalize_identifiers
pub fn normalize_identifiers(
    ast: &mut Ast,
    expression: NodeId,
    dialect: &Dialect,
    store_original_column_identifiers: bool,
) -> NodeId {
    if !store_original_column_identifiers {
        let ids: Vec<NodeId> = ast
            .walk_pruned(expression, true, |node| is_case_sensitive(ast, node))
            .filter(|&node| !is_case_sensitive(ast, node) && ast.is(node, Kind::Identifier))
            .collect();
        for id in ids {
            normalize_identifier(ast, id, dialect);
        }
        return expression;
    }
    let nodes: Vec<NodeId> = ast
        .walk_pruned(expression, true, |node| is_case_sensitive(ast, node))
        .collect();
    for node in nodes {
        if is_case_sensitive(ast, node) {
            continue;
        }
        let parent_is_dot = ast[node].parent.is_some_and(|p| ast.is(p, Kind::Dot));
        if ast.is_any(node, &[Kind::Column, Kind::Dot]) && !parent_is_dot {
            store_dot_parts(ast, node);
        }
        if ast.is(node, Kind::Identifier) {
            normalize_identifier(ast, node, dialect);
        }
    }
    expression
}

fn part_names(ast: &mut Ast, column: NodeId) -> Vec<Value> {
    let parts = ["catalog", "db", "table", "this"];
    let parts = parts.iter().filter_map(|key| ast.child(column, key));
    parts.map(|part| Value::from(ast.name(part))).collect()
}

fn store_dot_parts(ast: &mut Ast, node: NodeId) {
    if ast.is(node, Kind::Column) {
        let parts = part_names(ast, node);
        ast[node]
            .meta
            .insert("dot_parts".into(), Value::List(parts));
    } else if !ast.is_star(node) {
        let mut root = node;
        let mut dot_parts = Vec::new();
        while ast.is(root, Kind::Dot) {
            let name = ast.child(root, "expression").map_or("", |e| ast.name(e));
            dot_parts.push(Value::from(name.to_owned()));
            let Some(this) = ast.child(root, "this") else {
                break;
            };
            root = this;
        }
        dot_parts.reverse();
        if ast.is(root, Kind::Column) {
            let mut parts = part_names(ast, root);
            parts.append(&mut dot_parts);
            dot_parts = parts;
        }
        ast[root]
            .meta
            .insert("dot_parts".into(), Value::List(dot_parts));
    }
}
