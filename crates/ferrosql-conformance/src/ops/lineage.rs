//! Op: lineage.

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::lineage::{Lineage, Options, Query, lineage, lineage_of};
use serde_json::{Map, Value, json};

use super::annotate::schema;
use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    if case.env.is_some() {
        return Outcome::NotImplemented;
    }
    match std::panic::catch_unwind(|| graph(case)) {
        Ok(Ok(got)) => super::compare(&json!({"graph": got}), &case.expect),
        Ok(Err(SqlglotError::NotPorted(place))) => Outcome::NotPorted(place),
        Ok(Err(error)) => super::compare(
            &json!({"error": "SqlglotError", "message": error.to_string()}),
            &case.expect,
        ),
        Err(_) => Outcome::Fail("panic".to_owned()),
    }
}

fn graph(case: &Case) -> Result<Value, SqlglotError> {
    let dialect = Dialect::get_or_raise(case.read.as_deref().unwrap_or(""))?;
    let mut schema = schema(&json!({"schema": case.opts["schema"], "dialect": case.read}))?;
    let load = |value: &Value| -> Result<(Ast, NodeId), SqlglotError> {
        let mut ast = Ast::new();
        let root = super::diff::load(&mut ast, &value["$tree"])
            .map_err(|error| SqlglotError::Value(error.to_string()))?;
        Ok((ast, root))
    };
    let mut trees = Vec::new();
    let mut texts = Vec::new();
    for (name, source) in case.opts["sources"].as_object().into_iter().flatten() {
        match source.as_str() {
            Some(sql) => texts.push((name.as_str(), sql)),
            None => trees.push((name.as_str(), load(source)?)),
        }
    }
    let sources: Vec<(&str, Query)> = case.opts["sources"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, _)| {
            let text = texts.iter().find(|(known, _)| known == name);
            let tree = trees.iter().find(|(known, _)| known == name);
            text.map(|(_, sql)| Query::Sql(sql))
                .or_else(|| tree.map(|(_, (ast, root))| Query::Tree(ast, *root)))
                .map(|query| (name.as_str(), query))
        })
        .collect();
    let flag = |key: &str, default: bool| case.opts[key].as_bool().unwrap_or(default);
    let mut options = Options {
        sources: &sources,
        trim_selects: flag("trim_selects", true),
        ..Options::default()
    };
    options.qualify.columns.expand_stars = flag("expand_stars", true);
    options.qualify.validate_qualify_columns = flag("validate_qualify_columns", false);
    let column = case.opts["column"].as_str();
    let found = match case.input.as_str() {
        Some(sql) => lineage(column, sql, &mut schema, &dialect, options)?,
        None => {
            let (ast, root) = load(&case.input)?;
            lineage_of(column, ast, root, &mut schema, &dialect, options)?
        }
    };
    let mut found = found;
    let mut graphs = Map::new();
    for (name, root) in found.roots.clone() {
        graphs.insert(name, plain(&mut found, root, &dialect)?);
    }
    Ok(match column {
        Some(_) => graphs.into_iter().next().map_or(Value::Null, |(_, g)| g),
        None => Value::Object(graphs),
    })
}

/// `tools/common.py::lineage_graph`.
fn plain(found: &mut Lineage, root: usize, dialect: &Dialect) -> Result<Value, SqlglotError> {
    let mut order = vec![root];
    let mut at = 0;
    while at < order.len() {
        for &child in &found.nodes[order[at]].downstream {
            if !order.contains(&child) {
                order.push(child);
            }
        }
        at += 1;
    }
    let mut nodes = Vec::new();
    for &index in &order {
        let node = found.nodes[index].clone();
        let downstream: Vec<usize> = node
            .downstream
            .iter()
            .filter_map(|child| order.iter().position(|known| known == child))
            .collect();
        let expression = found.ast.repr(node.expression);
        let source = found.ast.repr(node.source);
        let options = GeneratorOptions::default();
        let source_sql = dialect.generate(&mut found.ast, node.source, options)?;
        nodes.push(json!({
            "name": node.name,
            "expression": expression,
            "source": source,
            "source_sql": source_sql,
            "source_name": node.source_name,
            "reference_node_name": node.reference_node_name,
            "downstream": downstream,
        }));
    }
    Ok(json!({"nodes": nodes}))
}
