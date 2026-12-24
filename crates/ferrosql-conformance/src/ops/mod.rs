//! One file per group of recorded ops, so that they can be wired independently.

use ferrosql_core::errors::TokenError;
use serde_json::{Value, json};

use crate::Outcome;

pub mod analysis;
pub mod annotate;
pub mod core;
mod custom;
pub mod diff;
pub mod executor;
pub mod leaf;
pub mod lineage;
#[cfg(feature = "engine")]
pub mod optimizer;
pub mod port_optimizer;
pub mod schema;
pub mod serde;
pub mod tokens;

/// Passes only when the whole recorded expectation is reproduced.
fn compare(got: &Value, expect: &Value) -> Outcome {
    if got == expect {
        Outcome::Pass
    } else {
        Outcome::Fail(got.to_string())
    }
}

/// `common.py::error_dict` of a `TokenError`.
fn token_error(error: &TokenError) -> Value {
    json!({
        "error": "TokenError",
        "message": error.message,
        "start": error.start,
        "end": error.end,
    })
}
