//! Op: annotate_types. Loads the recorded tree, annotates it and compares its `repr`.

use ferrosql_core::ast::{Ast, DType, Value as Arg};
use ferrosql_core::dialects::Dialect;
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::optimizer::annotate_types::annotate_types;
use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
use ferrosql_core::parser::ParserOptions;
use ferrosql_core::serde;
use serde_json::Value;

use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    let (None, Some(want)) = (&case.env, case.expect.get("tree").and_then(Value::as_str)) else {
        return Outcome::NotImplemented;
    };
    match std::panic::catch_unwind(|| annotate(case)) {
        Ok(Ok(got)) if got == want => Outcome::Pass,
        Ok(Ok(got)) => Outcome::Fail(got),
        Ok(Err(Failure::Sqlglot(SqlglotError::NotPorted(place)))) => Outcome::NotPorted(place),
        Ok(Err(Failure::Sqlglot(error))) => Outcome::Fail(format!("error: {error}")),
        Ok(Err(Failure::Load(error))) => Outcome::Fail(format!("error: {error}")),
        Err(_) => Outcome::Fail("panic".to_owned()),
    }
}

enum Failure {
    Sqlglot(SqlglotError),
    Load(serde::SerdeError),
}

impl From<SqlglotError> for Failure {
    fn from(error: SqlglotError) -> Self {
        Self::Sqlglot(error)
    }
}

impl From<serde::SerdeError> for Failure {
    fn from(error: serde::SerdeError) -> Self {
        Self::Load(error)
    }
}

fn annotate(case: &Case) -> Result<String, Failure> {
    let mut ast = Ast::new();
    let payloads = super::serde::payloads(&mut ast, &case.input)?;
    let Some(root) = serde::load(&mut ast, payloads)?.as_node() else {
        return Err(serde::SerdeError::NotAnExpression.into());
    };
    let mut schema = schema(&case.opts)?;
    let overwrite = case.opts["overwrite_types"].as_bool().unwrap_or(true);
    annotate_types(&mut ast, root, &mut schema, overwrite)?;
    Ok(super::serde::tree(&ast, root))
}

/// `ensure_schema(opts["schema"], dialect=opts["dialect"])`.
pub(super) fn schema(opts: &Value) -> Result<MappingSchema, SqlglotError> {
    let value = &opts["schema"];
    let body = value.get("$schema");
    let dialect = match body {
        Some(body) => &body["dialect"],
        None => &opts["dialect"],
    };
    let dialect = Dialect::get_or_raise(dialect.as_str().unwrap_or(""))?;
    let mut types = Ast::new();
    let mut read = |key: &str| {
        let value = match body {
            Some(body) => &body[key],
            None if key == "mapping" => value,
            None => &Value::Null,
        };
        match value {
            Value::Null => Ok(Mapping::Dict(Vec::new())),
            value => mapping(&mut types, &dialect, value),
        }
    };
    let (tables, udfs, visible) = (read("mapping")?, read("udf_mapping")?, read("visible")?);
    let normalize = body.is_none_or(|body| body["normalize"].as_bool().unwrap_or(true));
    let mut schema = MappingSchema::new(tables, udfs, types, dialect, normalize)?;
    schema.visible = visible;
    Ok(schema)
}

fn mapping(types: &mut Ast, dialect: &Dialect, value: &Value) -> Result<Mapping, SqlglotError> {
    Ok(match value {
        Value::String(sql) => Mapping::Type(sql.clone()),
        // the set of visible columns of a table
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .map(|name| (name, Mapping::Other))
            .collect(),
        Value::Object(object) => {
            if let Some(datatype) = object.get("$datatype") {
                let sql = datatype["sql"].as_str().unwrap_or_default();
                let options = ParserOptions::default();
                let (parsed, root) = dialect.parse_one(&format!("CAST(x AS {sql})"), options)?;
                let to = parsed.child(root, "to");
                let node = match to {
                    Some(to) => types.copy_from(&parsed, to),
                    None => types.data_type(DType::UNKNOWN),
                };
                types.set(node, "nullable", Arg::Bool(false));
                return Ok(Mapping::DataType(node));
            }
            if let Some(tree) = object.get("$tree") {
                let payloads = super::serde::payloads(types, tree)
                    .map_err(|error| SqlglotError::Value(error.to_string()))?;
                let loaded = serde::load(types, payloads)
                    .map_err(|error| SqlglotError::Value(error.to_string()))?;
                return Ok(loaded.as_node().map_or(Mapping::Other, Mapping::DataType));
            }
            object
                .iter()
                .map(|(key, value)| Ok((key.as_str(), mapping(types, dialect, value)?)))
                .collect::<Result<Mapping, SqlglotError>>()?
        }
        _ => Mapping::Other,
    })
}
