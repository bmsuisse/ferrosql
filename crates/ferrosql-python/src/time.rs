//! Time-format helpers of `ferrosql-core`.

use std::collections::HashMap;

use ferrosql_core::time;
use pyo3::prelude::*;

// py: sqlglot/time.py::format_time
/// Converts a time string given a mapping.
///
/// Examples:
///     >>> format_time("%Y", {"%Y": "YYYY"})
///     'YYYY'
///
///     Args:
///         mapping: dictionary of time format to target time format.
///         trie: optional trie, can be passed in for performance.
///
///     Returns:
///         The converted time string.
#[pyfunction]
pub fn format_time(string: &str, mapping: HashMap<String, String>) -> Option<String> {
    time::format_time(string, &mapping, None)
}

// py: sqlglot/time.py::subsecond_precision
#[pyfunction]
pub fn subsecond_precision(timestamp_literal: &str) -> u8 {
    time::subsecond_precision(timestamp_literal)
}
