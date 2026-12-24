//! `check_file` through the port: the optimizer rules that ferrosql-core has.

use ferrosql_core::ast::{Ast, NodeId, Value};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::optimizer::annotate_types::annotate_types;
use ferrosql_core::optimizer::normalize::{MAX_DISTANCE, normalize};
use ferrosql_core::optimizer::normalize_identifiers::normalize_identifiers;
use ferrosql_core::optimizer::optimize_joins::optimize_joins;
use ferrosql_core::optimizer::simplify::simplify;
use ferrosql_core::parser::ParserOptions;
use serde_json::json;

use super::annotate::schema;
use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    let (Some(input), Some(want)) = (case.input.as_str(), case.expect["sql"].as_str()) else {
        return Outcome::NotImplemented;
    };
    match std::panic::catch_unwind(|| check_file(case, input)) {
        Ok(Ok(Some(got))) if got == want => Outcome::Pass,
        Ok(Ok(Some(got))) => Outcome::Fail(got),
        Ok(Ok(None)) => Outcome::NotImplemented,
        Ok(Err(SqlglotError::NotPorted(place))) => Outcome::NotPorted(place),
        Ok(Err(error)) => Outcome::Fail(format!("error: {error}")),
        Err(_) => Outcome::Fail("panic".to_owned()),
    }
}

/// `Ok(None)` when the port has no counterpart for the function under test.
fn check_file(case: &Case, input: &str) -> Result<Option<String>, SqlglotError> {
    let dialect = Dialect::get_or_raise(case.read.as_deref().unwrap_or(""))?;
    let (mut ast, root) = dialect.parse_one(input, ParserOptions::default())?;
    let func = case.opts["func"].as_str().unwrap_or_default();
    let new = match func {
        "sqlglot.optimizer.normalize_identifiers.normalize_identifiers" => {
            normalize_identifiers(&mut ast, root, &dialect, false)
        }
        "sqlglot.optimizer.optimize_joins.optimize_joins" => optimize_joins(&mut ast, root)?,
        // Both annotate the types of the input first
        "tests.test_optimizer.simplify" => {
            annotate(&mut ast, root, case, case.read.as_deref())?;
            simplify(&mut ast, root, true, true, &dialect)?
        }
        "tests.test_optimizer.normalize" => {
            let normal = normalize(&mut ast, root, false, MAX_DISTANCE)?;
            annotate(&mut ast, normal, case, None)?;
            let base = Dialect::get_or_raise("")?;
            simplify(&mut ast, normal, false, false, &base)?
        }
        _ => return Ok(None),
    };
    if !links_hold(&ast, new) {
        return Ok(Some("broken tree links".to_owned()));
    }
    let options = GeneratorOptions {
        pretty: case.opts["pretty"].as_bool().unwrap_or(false),
        ..GeneratorOptions::default()
    };
    Ok(Some(dialect.generate(&mut ast, new, options)?))
}

/// `annotate_types(expression, schema=opts["schema"], dialect=dialect)`.
fn annotate(
    ast: &mut Ast,
    expression: NodeId,
    case: &Case,
    dialect: Option<&str>,
) -> Result<(), SqlglotError> {
    let opts = json!({"schema": case.opts["schema"], "dialect": dialect});
    let mut schema = schema(&opts)?;
    annotate_types(ast, expression, &mut schema, true)?;
    Ok(())
}

/// Whether every child points back at its parent and arg, as `parse_and_optimize` asserts.
fn links_hold(ast: &Ast, root: NodeId) -> bool {
    ast.walk(root, true).all(|node| {
        ast[node].args.iter().all(|(key, value)| {
            let children = match value {
                Value::List(values) => values.as_slice(),
                value => std::slice::from_ref(value),
            };
            children
                .iter()
                .filter_map(Value::as_node)
                .all(|child| ast[child].parent == Some(node) && ast[child].arg_key == Some(key))
        })
    })
}
