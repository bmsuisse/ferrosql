//! Rewrites sqlglot applies whatever the dialect. Runs after the dialect hooks.

use sqlparser::ast::{Expr, Statement};

pub(super) fn statement(_statement: &mut Statement) {}

pub(super) fn expr(_expr: &mut Expr) {}

pub(super) fn finish(sql: String) -> String {
    sql
}
