//! Op: diff. Loads the two recorded dumps, runs the diff and compares the `repr` of every edit.

use ferrosql_core::ast::{Ast, NodeId, Value as Arg};
use ferrosql_core::diff::{DiffError, DiffOptions, Edit, diff};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::serde::{self, SerdeError};
use serde_json::{Value, json};

use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    if case.env.is_some() {
        return Outcome::NotImplemented;
    }
    match replay(case) {
        Ok(got) => super::compare(&got, &case.expect),
        Err(error) => match error.downcast_ref() {
            Some(DiffError::Sql(SqlglotError::NotPorted(place))) => {
                Outcome::NotPorted(place.clone())
            }
            _ => Outcome::Fail(format!("error: {error}")),
        },
    }
}

pub(super) fn load(ast: &mut Ast, dump: &Value) -> Result<NodeId, SerdeError> {
    let payloads = super::serde::payloads(ast, dump)?;
    let loaded = serde::load(ast, payloads)?;
    loaded.as_node().ok_or(SerdeError::NotAnExpression)
}

/// Follows a recorded path of argument keys and indices from a node.
pub(super) fn follow(ast: &Ast, mut node: NodeId, path: &Value) -> Option<NodeId> {
    for step in path.as_array()? {
        let arg = ast.get(node, step[0].as_str()?);
        let arg = match step[1].as_u64() {
            Some(index) => arg.items().get(usize::try_from(index).ok()?)?,
            None => arg,
        };
        node = Arg::as_node(arg)?;
    }
    Some(node)
}

fn replay(case: &Case) -> Result<Value, Box<dyn std::error::Error>> {
    let mut ast = Ast::new();
    let source = load(&mut ast, &case.input[0])?;
    let target = load(&mut ast, &case.input[1])?;
    let mut matchings = Vec::new();
    for pair in case.opts["matchings"].as_array().into_iter().flatten() {
        let source = follow(&ast, source, &pair[0]).ok_or(SerdeError::NotAnExpression)?;
        let target = follow(&ast, target, &pair[1]).ok_or(SerdeError::NotAnExpression)?;
        matchings.push((source, target));
    }
    let defaults = DiffOptions::default();
    let mut options = DiffOptions::default();
    options.f = case.opts["f"].as_f64().unwrap_or(defaults.f);
    options.t = case.opts["t"].as_f64().unwrap_or(defaults.t);
    options.dialect = case.opts["dialect"].as_str().unwrap_or(defaults.dialect);
    let delta_only = case.opts["delta_only"].as_bool().unwrap_or(false);
    let edits = diff(&mut ast, source, target, &matchings, delta_only, options)?;
    let edits: Vec<Value> = edits
        .into_iter()
        .map(|edit| match edit {
            Edit::Insert(node) => json!(["Insert", ast.repr(node)]),
            Edit::Remove(node) => json!(["Remove", ast.repr(node)]),
            Edit::Move { source, target } => json!(["Move", ast.repr(source), ast.repr(target)]),
            Edit::Update { source, target } => {
                json!(["Update", ast.repr(source), ast.repr(target)])
            }
            Edit::Keep { source, target } => json!(["Keep", ast.repr(source), ast.repr(target)]),
        })
        .collect();
    Ok(json!({ "edits": edits }))
}
