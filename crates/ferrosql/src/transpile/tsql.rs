//! tsql: parser choice and rewrites. See the module docs in `mod.rs`.

use sqlparser::ast::{Expr, Statement};
use sqlparser::dialect::{Dialect, MsSqlDialect};

pub(super) fn dialect() -> Box<dyn Dialect> {
    Box::new(MsSqlDialect {})
}

pub(super) fn read_statement(_statement: &mut Statement) {}

pub(super) fn read_expr(_expr: &mut Expr) {}

pub(super) fn write_statement(_statement: &mut Statement) {}

pub(super) fn write_expr(_expr: &mut Expr) {}

pub(super) fn finish(sql: String) -> String {
    sql
}
