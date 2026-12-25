//! Port of the rules of `sqlglot/optimizer/`, and re-exports of what `ferrosql-sql` has of it.

pub use ferrosql_sql::optimizer::*;

pub mod canonicalize;
pub mod canonicalize_internal_names;
pub mod eliminate_ctes;
pub mod eliminate_joins;
pub mod eliminate_subqueries;
pub mod journal;
pub mod merge_subqueries;
pub mod optimize_joins;
// `optimizer.py`, whose names Python re-exports from the package
#[path = "optimizer.rs"]
mod pipeline;
pub mod pushdown_predicates;
pub mod pushdown_projections;
pub mod unnest_subqueries;

pub use pipeline::{Options, RULES, Rule, optimize};
