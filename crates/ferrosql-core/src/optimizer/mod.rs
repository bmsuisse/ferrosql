//! Port of `sqlglot/optimizer/` and `sqlglot/schema.py`.

pub mod annotate_types;
pub mod canonicalize;
pub mod helpers;
pub mod normalize;
pub mod normalize_identifiers;
pub mod optimize_joins;
mod py_values;
pub mod schema;
pub mod scope;
pub mod simplify;
pub mod typing;
