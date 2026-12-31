//! `ferrosql.format_sql` over `ferrosql_core::format`.

use ferrosql_core::format::{self, Comma, KeywordCase, Options};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

use crate::api::resolve;
use crate::errors::to_py;

/// A statement that stayed as it was: the line to look at, from 1, and why.
#[pyclass(frozen, get_all, module = "ferrosql")]
struct Unchanged {
    line: usize,
    reason: String,
}

#[pymethods]
impl Unchanged {
    fn __repr__(&self) -> String {
        format!("Unchanged(line={}, reason={:?})", self.line, self.reason)
    }
}

/// The formatted SQL, the number of its statements and those that are `unchanged`.
#[pyclass(frozen, get_all, module = "ferrosql")]
struct Formatted {
    sql: String,
    statements: usize,
    unchanged: Vec<Py<Unchanged>>,
}

#[pymethods]
impl Formatted {
    fn __str__(&self) -> &str {
        &self.sql
    }
}

fn choice<T: Copy>(name: &str, value: &str, choices: &[(&str, T)]) -> PyResult<T> {
    let found = choices.iter().find(|(choice, _)| *choice == value);
    found.map(|&(_, choice)| choice).ok_or_else(|| {
        let known: Vec<&str> = choices.iter().map(|(choice, _)| *choice).collect();
        PyValueError::new_err(format!("{name} must be one of {}", known.join(", ")))
    })
}

/// Lays out the statements of `sql`, which stay the same but for blanks and line breaks, and the
/// case of keywords if `keyword_case` is "upper" or "lower". `comma` is "trailing" or "leading".
/// `style="sqlfmt"` selects `shandy-sqlfmt` defaults (`indent=4`, `width=88`, `keyword_case="lower"`).
#[pyfunction]
#[pyo3(signature = (sql, dialect=None, *, indent=None, width=None, keyword_case=None, comma=None, style="default"))]
fn format_sql(
    sql: &str,
    dialect: Option<&Bound<'_, PyAny>>,
    indent: Option<u8>,
    width: Option<usize>,
    keyword_case: Option<&str>,
    comma: Option<&str>,
    style: &str,
) -> PyResult<Formatted> {
    let styles = [
        ("default", Options::default()),
        ("sqlfmt", Options::sqlfmt()),
    ];
    let cases = [
        ("preserve", KeywordCase::Preserve),
        ("upper", KeywordCase::Upper),
        ("lower", KeywordCase::Lower),
    ];
    let commas = [("trailing", Comma::Trailing), ("leading", Comma::Leading)];
    let mut options = choice("style", style, &styles)?;
    options.indent = indent.unwrap_or(options.indent);
    options.width = width.unwrap_or(options.width);
    if let Some(keyword_case) = keyword_case {
        options.keyword_case = choice("keyword_case", keyword_case, &cases)?;
    }
    if let Some(comma) = comma {
        options.comma = choice("comma", comma, &commas)?;
    }
    let dialect = resolve(dialect)?;
    Python::attach(|py| {
        let found = py.detach(|| format::format_sql(sql, &dialect, &options));
        let found = found.map_err(|error| to_py(py, &error))?;
        let unchanged = found.unchanged.into_iter().map(|unchanged| {
            let reason = match &unchanged.error {
                Some(error) => format!("{}, {error}", unchanged.reason),
                None => unchanged.reason.to_string(),
            };
            let line = unchanged.line;
            Py::new(py, Unchanged { line, reason })
        });
        Ok(Formatted {
            sql: found.sql,
            statements: found.statements,
            unchanged: unchanged.collect::<PyResult<_>>()?,
        })
    })
}

pub fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<Formatted>()?;
    module.add_class::<Unchanged>()?;
    module.add("_main", include_str!("main.py"))?;
    module.add_function(wrap_pyfunction!(format_sql, module)?)
}
