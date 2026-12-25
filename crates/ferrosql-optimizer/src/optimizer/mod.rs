//! Optimizer rules, plus re-exports of the parts `ferrosql-sql` provides.

pub use ferrosql_sql::optimizer::*;

pub mod canonicalize;
pub mod canonicalize_internal_names;
pub mod eliminate_ctes;
pub mod eliminate_joins;
pub mod eliminate_subqueries;
pub mod journal;
pub mod merge_subqueries;
pub mod optimize_joins;
// The pipeline lives in optimizer.rs; the module is renamed to avoid clashing with this one.
#[path = "optimizer.rs"]
mod pipeline;
pub mod pushdown_predicates;
pub mod pushdown_projections;
pub mod unnest_subqueries;

pub use pipeline::{Options, RULES, Rule, optimize};
