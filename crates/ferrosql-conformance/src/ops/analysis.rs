//! Ops: jsonpath, diff, lineage, schema.

use ferrosql_core::jsonpath::{self, JsonPathError};
use serde_json::{Value, json};

use super::token_error;
use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    match (case.op.as_str(), case.input.as_str(), &case.env) {
        ("jsonpath", Some(path), None) => {
            let dialect = case.read.as_deref().unwrap_or("");
            super::compare(&jsonpath_result(path, dialect), &case.expect)
        }
        _ => Outcome::NotImplemented,
    }
}

fn jsonpath_result(path: &str, dialect: &str) -> Value {
    match jsonpath::parse(path, dialect) {
        Ok((ast, root)) => json!({"tree": ast.repr(root), "sql": ast.jsonpath_sql(root)}),
        Err(JsonPathError::Parse(error)) => {
            json!({"error": "ParseError", "message": error.message, "errors": []})
        }
        Err(JsonPathError::Token(error)) => token_error(&error),
        Err(error) => json!({"error": error.to_string()}),
    }
}
