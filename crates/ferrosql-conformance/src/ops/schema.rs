//! Op: schema. Builds the recorded `MappingSchema` and calls one of its methods.

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::optimizer::schema::{Mapping, MappingSchema, column_mapping};
use ferrosql_core::serde;
use serde_json::{Map, Value, json};

use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    if case.env.is_some() {
        return Outcome::NotImplemented;
    }
    let got = match std::panic::catch_unwind(|| call(case)) {
        Ok(Ok(result)) => json!({"result": result}),
        Ok(Err(SqlglotError::NotPorted(place))) => return Outcome::NotPorted(place),
        Ok(Err(SqlglotError::Schema(message))) => {
            json!({"error": "SchemaError", "message": message})
        }
        Ok(Err(error)) => return Outcome::Fail(format!("error: {error}")),
        Err(_) => return Outcome::Fail("panic".to_owned()),
    };
    super::compare(&got, &case.expect)
}

fn call(case: &Case) -> Result<Value, SqlglotError> {
    let init = &case.input["init"];
    let body = json!({"schema": {"$schema": {
        "mapping": init["schema"],
        "udf_mapping": init["udf_mapping"],
        "visible": init["visible"],
        "dialect": init["dialect"],
        "normalize": init["normalize"].as_bool().unwrap_or(true),
    }}});
    let mut schema = super::annotate::schema(&body)?;
    for added in case.input["add_table"].as_array().into_iter().flatten() {
        method(&mut schema, "add_table", &added[0], &added[1])?;
    }
    let name = case.opts["method"].as_str().unwrap_or_default();
    method(
        &mut schema,
        name,
        &case.opts["args"][0],
        &case.opts["args"][1],
    )
}

/// Calls the named method of the schema with the recorded arguments.
fn method(
    schema: &mut MappingSchema,
    name: &str,
    args: &Value,
    kwargs: &Value,
) -> Result<Value, SqlglotError> {
    let dialect = kwargs["dialect"].as_str();
    let dialect = dialect.map(Dialect::get_or_raise).transpose()?;
    let normalize = kwargs["normalize"].as_bool();
    schema.call_with(dialect, normalize, |schema| {
        if name == "get_udf_type" {
            let udf = args[0].as_str().unwrap_or_default();
            let (mut ast, call) = schema.parse_udf(udf)?;
            let found = schema.get_udf_type(&mut ast, call)?;
            return Ok(data_type(schema, found));
        }
        let (mut ast, table) = match args[0].as_str() {
            Some(table) => schema.parse_table(table)?,
            None => load(&args[0])?,
        };
        let column = |schema: &MappingSchema, ast: &mut Ast| match args[1].as_str() {
            Some(name) => schema.parse_column(ast, name),
            None => {
                let (loaded, column) = load(&args[1])?;
                Ok(ast.copy_from(&loaded, column))
            }
        };
        Ok(match name {
            "add_table" => {
                let columns = columns(&args[1])?;
                let match_depth = kwargs["match_depth"].as_bool().unwrap_or(true);
                schema.add_table(&mut ast, table, columns, match_depth)?;
                Value::Null
            }
            "column_names" => {
                let visible = kwargs["only_visible"].as_bool().unwrap_or(false);
                json!(schema.column_names(&mut ast, table, visible)?)
            }
            "has_column" => {
                let column = column(schema, &mut ast)?;
                json!(schema.has_column(&mut ast, table, column)?)
            }
            "get_column_type" => {
                let column = column(schema, &mut ast)?;
                let found = schema.get_column_type(&mut ast, table, column)?;
                data_type(schema, found)
            }
            "find" if kwargs["ensure_data_types"].as_bool() == Some(true) => {
                match schema.find(&ast, table, true)? {
                    Some(columns) => Value::Object(
                        columns
                            .into_iter()
                            .map(|(name, kind)| (name, data_type(schema, kind)))
                            .collect(),
                    ),
                    None => Value::Null,
                }
            }
            "find" => match schema.find_mapping(&ast, table, true)? {
                Some(found) => mapping_json(schema, &found),
                None => Value::Null,
            },
            _ => return Err(SqlglotError::NotPorted(format!("schema.py::{name}"))),
        })
    })
}

fn load(tree: &Value) -> Result<(Ast, NodeId), SqlglotError> {
    let invalid = |error: serde::SerdeError| SqlglotError::Value(error.to_string());
    let mut ast = Ast::new();
    let payloads = super::serde::payloads(&mut ast, &tree["$tree"]).map_err(invalid)?;
    let root = serde::load(&mut ast, payloads).map_err(invalid)?.as_node();
    let root = root.ok_or_else(|| invalid(serde::SerdeError::NotAnExpression))?;
    Ok((ast, root))
}

/// The columns of a recorded argument, as a mapping.
fn columns(value: &Value) -> Result<Vec<(String, Mapping)>, SqlglotError> {
    Ok(match value {
        Value::String(columns) => column_mapping(columns)?,
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .map(|name| (name.trim().to_owned(), Mapping::Other))
            .collect(),
        Value::Object(columns) => columns
            .iter()
            .map(|(name, kind)| {
                let kind = kind.as_str().map_or(Mapping::Other, Mapping::from);
                (name.clone(), kind)
            })
            .collect(),
        _ => Vec::new(),
    })
}

fn data_type(schema: &MappingSchema, found: Option<NodeId>) -> Value {
    let tree = match found {
        Some(node) => super::serde::tree(&schema.types, node),
        None => "DataType(this=DType.UNKNOWN)".to_owned(),
    };
    json!({"tree": tree})
}

fn mapping_json(schema: &MappingSchema, mapping: &Mapping) -> Value {
    match mapping {
        Mapping::Dict(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, value)| (key.clone(), mapping_json(schema, value)))
                .collect::<Map<_, _>>(),
        ),
        Mapping::Type(sql) => json!(sql),
        Mapping::DataType(node) => data_type(schema, Some(*node)),
        Mapping::Other => Value::Null,
    }
}
