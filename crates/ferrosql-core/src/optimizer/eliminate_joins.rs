//! `sqlglot/optimizer/eliminate_joins.py`, so far only what the planner needs.

use crate::ast::{Ast, Kind, NodeId};
use crate::errors::SqlglotError;
use crate::optimizer::normalize::normalized;

/// `(source key, join key, remaining predicate)`.
pub type JoinCondition = (Vec<NodeId>, Vec<NodeId>, NodeId);

/// The join keys of `join` and what is left of its `ON` condition.
// py: optimizer/eliminate_joins.py::join_condition
pub fn join_condition(ast: &mut Ast, join: NodeId) -> Result<JoinCondition, SqlglotError> {
    let name = ast.alias_or_name(join).to_owned();
    let mut on = match ast.child(join, "on") {
        Some(on) => ast.copy(on),
        None => {
            let on = ast.push(Kind::Boolean);
            ast.set(on, "this", true);
            on
        }
    };
    let mut source_key = Vec::new();
    let mut join_key = Vec::new();

    let mut extract = |ast: &mut Ast, condition: NodeId| {
        let [left, right] = ast.unnest_operands(condition)[..] else {
            return;
        };
        let in_left = ast.column_table_names(left, "").contains(&name.as_str());
        let in_right = ast.column_table_names(right, "").contains(&name.as_str());
        let (key, source) = match (in_left, in_right) {
            (true, false) => (left, right),
            (false, true) => (right, left),
            _ => return,
        };
        join_key.push(key);
        source_key.push(source);
        let truth = ast.push(Kind::Boolean);
        ast.set(truth, "this", true);
        ast.replace(condition, truth);
    };

    if normalized(ast, on, false) {
        if !ast.is(on, Kind::And) {
            let truth = ast.push(Kind::Boolean);
            ast.set(truth, "this", true);
            on = ast.and_(&[on, truth], false, true).map_err(expr_error)?;
        }
        for condition in ast.flatten(on, true).collect::<Vec<_>>() {
            if ast.is(condition, Kind::EQ) {
                extract(ast, condition);
            }
        }
    } else if normalized(ast, on, true) {
        let mut conditions: Vec<NodeId> = Vec::new();
        for condition in ast.flatten(on, true).collect::<Vec<_>>() {
            let parts: Vec<_> = ast
                .flatten(condition, true)
                .filter(|&part| ast.is(part, Kind::EQ))
                .collect();
            if conditions.is_empty() {
                conditions = parts;
                continue;
            }
            let mut kept = Vec::new();
            for part in parts {
                let same: Vec<_> = conditions
                    .iter()
                    .copied()
                    .filter(|&c| ast.eq(part, c))
                    .collect();
                if !same.is_empty() {
                    kept.push(part);
                    kept.extend(same);
                }
            }
            conditions = kept;
        }
        for condition in conditions {
            extract(ast, condition);
        }
    }

    Ok((source_key, join_key, on))
}

fn expr_error(error: impl std::fmt::Display) -> SqlglotError {
    SqlglotError::Value(error.to_string())
}
