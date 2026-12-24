//! Port of `sqlglot/optimizer/` and `sqlglot/schema.py`.

pub mod annotate_types;
pub mod canonicalize;
pub mod canonicalize_internal_names;
pub mod eliminate_ctes;
pub mod eliminate_joins;
pub mod eliminate_subqueries;
pub mod helpers;
pub mod isolate_table_selects;
pub mod journal;
pub mod merge_subqueries;
pub mod normalize;
pub mod normalize_identifiers;
pub mod optimize_joins;
// `optimizer.py`, whose names Python re-exports from the package
#[path = "optimizer.rs"]
mod pipeline;
pub mod pushdown_predicates;
pub mod pushdown_projections;
pub(crate) mod py_values;
pub mod qualify;
pub mod qualify_columns;
pub mod qualify_tables;
pub mod resolver;
pub mod schema;
pub mod scope;
pub mod simplify;
pub mod typing;
pub mod unnest_subqueries;

pub use pipeline::{Options, RULES, Rule, optimize};
