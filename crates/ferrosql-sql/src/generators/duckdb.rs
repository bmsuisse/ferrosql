//! Port of `sqlglot/generators/duckdb.py`.

use super::GeneratorPort;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::ast::Ast;
use crate::dialects::helpers::{self, TEXT_TYPES, arg};
use crate::errors::SqlglotError;
use crate::generator::{Generator, Sql, SqlFn, is_missing};
use crate::transforms;

mod arrays;
mod build;
mod extra;
mod methods;
mod more;
mod scalar;
pub(crate) use scalar::WS_CONTROL_CHARS;
mod temporal;
mod templates;
mod transform;

/// `expression.args.get(key)` where Python carries a missing one on as `None`: an argument-less
/// `Var`, which renders as nothing and which `format_args` leaves out.
fn required(ast: &mut Ast, id: NodeId, key: &str) -> Result<NodeId, SqlglotError> {
    Ok(ast
        .child(id, key)
        .unwrap_or_else(|| ast.create(Kind::Var, [])))
}

/// `exp.cast(expression, to)`, which refuses the `None` that `required` stands in for.
fn cast(ast: &mut Ast, expression: NodeId, to: DType) -> Result<NodeId, SqlglotError> {
    if is_missing(ast, expression) {
        return Err(SqlglotError::parse("SQL cannot be None".to_owned()));
    }
    helpers::cast(ast, expression, to)
}

pub const PORT: GeneratorPort = GeneratorPort {
    ported: &[
        "arrayagg_sql",
        "attimezone_sql",
        "bracket_sql",
        "chr_sql",
        "collate_sql",
        "concat_sql",
        "datatype_sql",
        "dpipe_sql",
        "extract_sql",
        "filter_sql",
        "window_sql",
        "hexstring_sql",
        "lambda_sql",
        "placeholder_sql",
        "tablesample_sql",
        "in_sql",
        "interval_sql",
        "join_sql",
        "after_limit_modifiers",
    ],
    hooks: |hooks| {
        hooks.query.join_sql = methods::join;
        hooks.query.after_limit_modifiers = methods::after_limit_modifiers;
    },
    method: methods::method,
    transform: transform::transform,
};
