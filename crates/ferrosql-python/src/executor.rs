//! `ferrosql.executor`: converts Python values and calls `ferrosql-core`. Owner D, see
//! `handoff/python-owners.md`. A child module of `expressions`, for its node handles.

use pyo3::prelude::*;

pub(super) fn register(_module: &Bound<'_, PyModule>) -> PyResult<()> {
    Ok(())
}
