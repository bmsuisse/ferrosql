//! `check_file` through the port: the optimizer rules that ferrosql-core has.

use ferrosql_core::ast::{Ast, NodeId, Value};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::optimizer::annotate_types::annotate_types;
use ferrosql_core::optimizer::canonicalize_internal_names::canonicalize_internal_names;
use ferrosql_core::optimizer::eliminate_ctes::eliminate_ctes;
use ferrosql_core::optimizer::eliminate_joins::eliminate_joins;
use ferrosql_core::optimizer::eliminate_subqueries::eliminate_subqueries;
use ferrosql_core::optimizer::isolate_table_selects::isolate_table_selects;
use ferrosql_core::optimizer::normalize::{MAX_DISTANCE, normalize};
use ferrosql_core::optimizer::normalize_identifiers::normalize_identifiers;
use ferrosql_core::optimizer::optimize_joins::optimize_joins;
use ferrosql_core::optimizer::pushdown_predicates::pushdown_predicates;
use ferrosql_core::optimizer::pushdown_projections::pushdown_projections;
use ferrosql_core::optimizer::qualify::{Options as QualifyOptions, qualify};
use ferrosql_core::optimizer::qualify_columns::qualify_columns;
use ferrosql_core::optimizer::qualify_columns::{pushdown_cte_alias_columns, quote_identifiers};
use ferrosql_core::optimizer::qualify_tables::{self, qualify_tables};
use ferrosql_core::optimizer::scope::build_scope;
use ferrosql_core::optimizer::simplify::simplify;
use ferrosql_core::optimizer::unnest_subqueries::unnest_subqueries;
use ferrosql_core::optimizer::{Options as OptimizeOptions, RULES, Rule, optimize};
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
        "sqlglot.optimizer.qualify_tables.qualify_tables" => {
            let options = qualify_tables_options(case);
            qualify_tables(&mut ast, root, &dialect, options)?
        }
        "sqlglot.optimizer.isolate_table_selects.isolate_table_selects" => {
            let mut schema = schema(&json!({"schema": case.opts["schema"]}))?;
            isolate_table_selects(&mut ast, root, &mut schema)?
        }
        "sqlglot.optimizer.qualify_columns.quote_identifiers" => {
            quote_identifiers(&mut ast, root, &dialect, true)
        }
        "tests.test_optimizer.pushdown_ctes" => {
            if let Some((mut scopes, scope)) = build_scope(&mut ast, root)? {
                let ctes = scopes.collected(&ast, scope).ctes.clone();
                pushdown_cte_alias_columns(&mut ast, &ctes)?;
            }
            root
        }
        "tests.test_optimizer.qualify_columns" => {
            let opts = json!({"schema": case.opts["schema"], "dialect": case.read});
            let mut schema = schema(&opts)?;
            let options = QualifyOptions {
                tables: qualify_tables_options(case),
                validate_qualify_columns: case.opts["validate_qualify_columns"]
                    .as_bool()
                    .unwrap_or(true),
                identify: false,
                ..QualifyOptions::default()
            };
            qualify(&mut ast, root, &dialect, &mut schema, options)?
        }
        "sqlglot.optimizer.optimize_joins.optimize_joins" => optimize_joins(&mut ast, root)?,
        "sqlglot.optimizer.eliminate_ctes.eliminate_ctes" => eliminate_ctes(&mut ast, root, None)?,
        "sqlglot.optimizer.eliminate_joins.eliminate_joins" => eliminate_joins(&mut ast, root)?,
        "sqlglot.optimizer.eliminate_subqueries.eliminate_subqueries" => {
            eliminate_subqueries(&mut ast, root)?
        }
        "sqlglot.optimizer.unnest_subqueries.unnest_subqueries" => {
            unnest_subqueries(&mut ast, root)?
        }
        "sqlglot.optimizer.pushdown_predicates.pushdown_predicates" => {
            pushdown_predicates(&mut ast, root, &dialect)?
        }
        "tests.test_optimizer.pushdown_projections" => {
            let options = qualify_tables::Options::default();
            let tables = qualify_tables(&mut ast, root, &Dialect::get_or_raise("")?, options)?;
            let named = normalize_identifiers(&mut ast, tables, &dialect, false);
            let mut schema = schema(&json!({"schema": case.opts["schema"], "dialect": case.read}))?;
            let columns = qualify_columns(&mut ast, named, &mut schema, Default::default())?;
            pushdown_projections(&mut ast, columns, None)?
        }
        "tests.test_optimizer.qualify_then_canonicalize" => {
            let mut schema = schema(&json!({"schema": case.opts["schema"], "dialect": case.read}))?;
            let options = QualifyOptions {
                tables: qualify_tables_options(case),
                validate_qualify_columns: case.opts["validate_qualify_columns"]
                    .as_bool()
                    .unwrap_or(true),
                ..QualifyOptions::default()
            };
            let qualified = qualify(&mut ast, root, &dialect, &mut schema, options)?;
            canonicalize_internal_names(&mut ast, qualified)?
        }
        "sqlglot.optimizer.optimizer.optimize" => {
            let rules: Option<Vec<Rule>> = match case.opts["rules"].as_array() {
                Some(rules) => rules.iter().map(rule).collect(),
                None => Some(RULES.to_vec()),
            };
            let Some(rules) = rules else {
                return Ok(None);
            };
            let mut schema = schema(&json!({"schema": case.opts["schema"], "dialect": case.read}))?;
            let options = OptimizeOptions {
                rules: &rules,
                leave_tables_isolated: case.opts["leave_tables_isolated"]
                    .as_bool()
                    .unwrap_or(false),
                ..OptimizeOptions::default()
            };
            optimize(&mut ast, root, &dialect, &mut schema, options)?
        }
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

/// A rule by the dotted name of the Python function.
fn rule(name: &serde_json::Value) -> Option<Rule> {
    Rule::from_name(name.as_str()?.rsplit('.').next()?)
}

fn qualify_tables_options(case: &Case) -> qualify_tables::Options<'_> {
    qualify_tables::Options {
        db: case.opts["db"].as_str(),
        catalog: case.opts["catalog"].as_str(),
        canonicalize_table_aliases: case.opts["canonicalize_table_aliases"]
            .as_bool()
            .unwrap_or(false),
        on_qualify: None,
    }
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
