//! databricks: parser choice and rewrites. See the module docs in `mod.rs`.

use sqlparser::ast::{Expr, Statement};
use sqlparser::dialect::{DatabricksDialect, Dialect};

pub(super) fn dialect() -> Box<dyn Dialect> {
    Box::new(DatabricksDialect {})
}

pub(super) fn read_statement(_statement: &mut Statement) {}

pub(super) fn read_expr(_expr: &mut Expr) {}

pub(super) fn write_statement(_statement: &mut Statement) {}

pub(super) fn write_expr(_expr: &mut Expr) {}

pub(super) fn finish(sql: String) -> String {
    sql
}
