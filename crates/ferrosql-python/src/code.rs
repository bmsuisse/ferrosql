//! The package's Python files. Each is built in, and installed beside the extension too, where
//! Python keeps it compiled in `__pycache__`: every start compiled them otherwise.

use std::ffi::CString;
use std::path::PathBuf;

use pyo3::prelude::*;
use pyo3::types::PyDict;

/// The name and text of one of the files.
macro_rules! python_file {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!("../data/platlib/ferrosql/_code/", $name, ".py")),
        )
    };
}
pub(crate) use python_file;

/// Runs a file in `globals`: the installed copy if it is the text built in, else that text.
pub(crate) fn run(
    py: Python<'_>,
    (name, text): (&str, &str),
    globals: &Bound<'_, PyDict>,
) -> PyResult<()> {
    // None if the extension is loaded under another name, as a vendored copy is
    let package = py
        .import("ferrosql")
        .and_then(|package| package.getattr("__file__"));
    let package = package.and_then(|file| file.extract::<PathBuf>()).ok();
    let installed = package
        .and_then(|file| Some(file.parent()?.join("_code").join(format!("{name}.py"))))
        .filter(|path| std::fs::read(path).is_ok_and(|found| found == text.as_bytes()));
    let Some(path) = installed else {
        return py.run(&CString::new(text)?, Some(globals), None);
    };
    let full = format!("ferrosql._code.{name}");
    let code = py
        .import("importlib.machinery")?
        .call_method1("SourceFileLoader", (&full, path.into_os_string()))?
        .call_method1("get_code", (&full,))?;
    py.import("builtins")?
        .call_method1("exec", (code, globals))?;
    Ok(())
}
