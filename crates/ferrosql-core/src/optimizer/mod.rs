//! Port of `sqlglot/optimizer/` and `sqlglot/schema.py`.

pub mod annotate_types;
pub mod canonicalize;
pub mod eliminate_joins;
pub mod isolate_table_selects;
pub mod normalize;
pub mod normalize_identifiers;
pub mod optimize_joins;
pub(crate) mod py_values;
pub mod qualify;
pub mod qualify_columns;
pub mod qualify_tables;
pub mod resolver;
pub mod schema;
pub mod scope;
pub mod simplify;
pub mod typing;
