//! Port of the parts of `sqlglot/errors.py` that work on plain text.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

const UNDERLINE: &str = "\x1b[4m";
const RESET: &str = "\x1b[0m";

/// `chars[start:end]` as Python slices: negative bounds count from the end, all are clamped.
fn slice(chars: &[char], start: isize, end: isize) -> String {
    let len = chars.len() as isize;
    let bound = |i: isize| if i < 0 { (i + len).max(0) } else { i.min(len) } as usize;
    let (start, end) = (bound(start), bound(end));
    chars[start..end.max(start)].iter().collect()
}

// py: sqlglot/errors.py::highlight_sql
#[pyfunction]
#[pyo3(signature = (sql, positions, context_length=100))]
pub fn highlight_sql(
    sql: &str,
    mut positions: Vec<(isize, isize)>,
    context_length: isize,
) -> PyResult<(String, String, String, String)> {
    if positions.is_empty() {
        return Err(PyValueError::new_err(
            "positions must contain at least one (start, end) tuple",
        ));
    }
    positions.sort_by_key(|position| position.0);

    let chars: Vec<char> = sql.chars().collect();
    let mut start_context = String::new();
    let mut end_context = String::new();
    let mut first_highlight_start = 0;
    let mut formatted = String::new();
    let mut previous_part_end = 0;

    if positions[0].0 > 0 {
        first_highlight_start = positions[0].0;
        start_context = slice(
            &chars,
            first_highlight_start.saturating_sub(context_length).max(0),
            first_highlight_start,
        );
        formatted.push_str(&start_context);
        previous_part_end = first_highlight_start;
    }

    for (start, end) in positions {
        let highlight_start = start.max(previous_part_end);
        let highlight_end = end.saturating_add(1);
        if highlight_start >= highlight_end {
            continue;
        }
        formatted.push_str(&slice(&chars, previous_part_end, highlight_start));
        let highlighted = slice(&chars, highlight_start, highlight_end);
        formatted.extend([UNDERLINE, &highlighted, RESET]);
        previous_part_end = highlight_end;
    }

    if previous_part_end < chars.len() as isize {
        end_context = slice(
            &chars,
            previous_part_end,
            previous_part_end.saturating_add(context_length),
        );
        formatted.push_str(&end_context);
    }

    let highlight = slice(&chars, first_highlight_start, previous_part_end);
    Ok((formatted, start_context, highlight, end_context))
}
