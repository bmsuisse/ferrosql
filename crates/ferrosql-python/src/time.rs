//! `sqlglot.time` of `ferrosql-core`.

use std::collections::HashMap;

use ferrosql_core::time;
use pyo3::prelude::*;

// py: sqlglot/time.py::format_time
#[pyfunction]
pub fn format_time(string: &str, mapping: HashMap<String, String>) -> Option<String> {
    time::format_time(string, &mapping, None)
}

// py: sqlglot/time.py::subsecond_precision
#[pyfunction]
pub fn subsecond_precision(timestamp_literal: &str) -> u8 {
    time::subsecond_precision(timestamp_literal)
}
