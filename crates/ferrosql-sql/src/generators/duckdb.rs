use super::GeneratorPort;
use crate::ast::Ast;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, TEXT_TYPES, arg};
use crate::errors::SqlglotError;
use crate::generator::{Generator, Sql, SqlFn, is_missing};
use crate::transforms;

mod arrays;
mod build;
mod functions;
mod methods;
pub(crate) use methods::is_datatype_sql;
mod scalar;
mod templated;
pub(crate) use scalar::WS_CONTROL_CHARS;
mod templates;
mod temporal;
pub(crate) fn spark_add_months(g: &mut Generator, id: NodeId) -> Sql {
    temporal::add_months(g, id)
}
mod transform;

fn required(ast: &mut Ast, id: NodeId, key: &str) -> Result<NodeId, SqlglotError> {
    Ok(ast.child(id, key).unwrap_or_else(|| make!(ast, Kind::Var)))
}

fn cast(ast: &mut Ast, expression: NodeId, to: DType) -> Result<NodeId, SqlglotError> {
    if is_missing(ast, expression) {
        return Err(SqlglotError::parse("SQL cannot be None".to_owned()));
    }
    helpers::cast(ast, expression, to)
}

pub(crate) fn is_select_transform(fun: SqlFn) -> bool {
    std::ptr::fn_addr_eq(fun, transform::select_transform as SqlFn)
}

pub(crate) fn is_in_sql(fun: SqlFn) -> bool {
    std::ptr::fn_addr_eq(fun, methods::in_sql as SqlFn)
}

pub(crate) fn is_join_hook(fun: fn(&mut Generator, NodeId, Option<&str>) -> Sql) -> bool {
    std::ptr::fn_addr_eq(
        fun,
        methods::join as fn(&mut Generator, NodeId, Option<&str>) -> Sql,
    )
}

pub(crate) fn is_after_limit_hook(
    fun: fn(&mut Generator, NodeId) -> Result<Vec<String>, SqlglotError>,
) -> bool {
    std::ptr::fn_addr_eq(
        fun,
        methods::after_limit_modifiers
            as fn(&mut Generator, NodeId) -> Result<Vec<String>, SqlglotError>,
    )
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
