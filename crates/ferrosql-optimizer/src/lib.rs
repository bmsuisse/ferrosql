//! The optimizer rules that nothing in parsing or generating calls.
//!
//! Internal: depend on `ferrosql`, which exports the public part. Anything here may change in any
//! release.

use ferrosql_sql::{ast, dialects, errors, expressions, helper};

pub mod optimizer;
