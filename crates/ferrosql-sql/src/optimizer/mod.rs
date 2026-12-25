//! The parts of `sqlglot/optimizer/` that the parser and generator use, and `sqlglot/schema.py`.
//! The other rules are in `ferrosql-optimizer`.

pub mod annotate_types;
pub mod helpers;
pub mod isolate_table_selects;
pub mod normalize;
pub mod normalize_identifiers;
pub mod py_values;
pub mod qualify;
pub mod qualify_columns;
pub mod qualify_tables;
pub mod resolver;
pub mod schema;
pub mod scope;
pub mod simplify;
pub mod typing;
