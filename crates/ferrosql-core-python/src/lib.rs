//! The extension module behind the `ferrosql_core` Python package. All behaviour is in
//! ferrosql-core; this crate converts values and calls Python overrides.

mod errors;
mod expression;
mod overrides;

use ferrosql_core::dialects::{Dialect, Identify};
use ferrosql_core::errors::ErrorLevel;
use ferrosql_core::generator::GeneratorOptions;
use ferrosql_core::parser::ParserOptions;
use pyo3::prelude::*;

use crate::errors::to_py;
use crate::expression::Expression;
use crate::overrides::{Target, resolve};

fn generator_options(pretty: bool, identify: bool) -> GeneratorOptions {
    GeneratorOptions {
        pretty,
        identify: match identify {
            true => Identify::Always,
            false => Identify::Never,
        },
        ..GeneratorOptions::default()
    }
}

fn parser_options(error_level: Option<&str>) -> PyResult<ParserOptions> {
    let error_level = match error_level {
        None | Some("IMMEDIATE") => ErrorLevel::Immediate,
        Some("RAISE") => ErrorLevel::Raise,
        Some("WARN") => ErrorLevel::Warn,
        Some("IGNORE") => ErrorLevel::Ignore,
        Some(other) => {
            return Err(pyo3::exceptions::PyValueError::new_err(format!(
                "unknown error level '{other}'"
            )));
        }
    };
    Ok(ParserOptions {
        error_level,
        ..ParserOptions::default()
    })
}

/// `sqlglot.transpile`. A dialect is a name or a `ferrosql_core.Dialect` subclass.
#[pyfunction]
#[pyo3(signature = (sql, read=None, write=None, *, pretty=false, identify=false, error_level=None))]
fn transpile(
    py: Python<'_>,
    sql: &str,
    read: Option<Target<'_>>,
    write: Option<Target<'_>>,
    pretty: bool,
    identify: bool,
    error_level: Option<&str>,
) -> PyResult<Vec<String>> {
    let read = resolve(py, read.as_ref())?;
    // `write` defaults to `read`
    let write = match write {
        Some(write) => resolve(py, Some(&write))?,
        None => read.clone(),
    };
    let parser = parser_options(error_level)?;
    let options = generator_options(pretty, identify);
    let result: Result<Vec<String>, _> = (|| {
        let (mut ast, statements) = read.dialect.parse(sql, parser)?;
        statements
            .into_iter()
            .map(|statement| match statement {
                Some(root) => write.dialect.generate(&mut ast, root, options.clone()),
                None => Ok(String::new()),
            })
            .collect()
    })();
    read.raise_pending()?;
    write.raise_pending()?;
    result.map_err(|error| to_py(py, &error))
}

/// `sqlglot.parse_one`.
#[pyfunction]
#[pyo3(signature = (sql, read=None, *, error_level=None))]
fn parse_one(
    py: Python<'_>,
    sql: &str,
    read: Option<Target<'_>>,
    error_level: Option<&str>,
) -> PyResult<Expression> {
    let read = resolve(py, read.as_ref())?;
    let result = read.dialect.parse_one(sql, parser_options(error_level)?);
    read.raise_pending()?;
    let (ast, root) = result.map_err(|error| to_py(py, &error))?;
    Ok(Expression::new(ast, root))
}

/// Whether the dialect name is known.
#[pyfunction]
fn has_dialect(name: &str) -> bool {
    Dialect::get_or_raise(name).is_ok()
}

#[pymodule]
fn _ferrosql_core(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(transpile, module)?)?;
    module.add_function(wrap_pyfunction!(parse_one, module)?)?;
    module.add_function(wrap_pyfunction!(has_dialect, module)?)?;
    module.add_class::<Expression>()?;
    module.add_class::<overrides::PyGenerator>()?;
    errors::register(module)
}
