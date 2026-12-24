//! Port of `sqlglot/generators/duckdb.py`; `handoff/duckdb.md` lists what is missing.

use super::GeneratorPort;
use crate::ast::{DType, Kind, NodeId, Value};
use crate::dialects::helpers::{self, TEXT_TYPES, arg, cast, required};
use crate::generator::{Generator, Sql, SqlFn};
use crate::{not_ported, transforms};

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
