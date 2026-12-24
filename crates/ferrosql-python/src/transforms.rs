//! `ferrosql.transforms`: converts Python values and calls `ferrosql-core`. A child module of `expressions`, for its node handles.

use ferrosql_core::ast::{Ast, NodeId};
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::generators::{snowflake, spark2, starrocks};
use ferrosql_core::transforms::{self as t, Transform};
use pyo3::exceptions::{PyAssertionError, PyKeyError, PyTypeError, PyValueError};
use pyo3::prelude::*;

use super::{Node, handle, wrap};
use crate::errors::to_py;

/// The transforms that take the expression alone.
const TRANSFORMS: &[(&str, Transform)] = &[
    (
        "unnest_generate_date_array_using_recursive_cte",
        t::unnest_generate_date_array_using_recursive_cte,
    ),
    ("unnest_generate_series", t::unnest_generate_series),
    ("eliminate_distinct_on", t::eliminate_distinct_on),
    ("eliminate_qualify", t::eliminate_qualify),
    (
        "remove_precision_parameterized_types",
        t::remove_precision_parameterized_types,
    ),
    ("unqualify_unnest", t::unqualify_unnest),
    (
        "add_within_group_for_percentiles",
        t::add_within_group_for_percentiles,
    ),
    (
        "remove_within_group_for_percentiles",
        t::remove_within_group_for_percentiles,
    ),
    (
        "add_recursive_cte_column_names",
        t::add_recursive_cte_column_names,
    ),
    (
        "pushdown_alias_column_names",
        t::pushdown_alias_column_names,
    ),
    ("epoch_cast_to_ts", t::epoch_cast_to_ts),
    (
        "eliminate_semi_and_anti_joins",
        t::eliminate_semi_and_anti_joins,
    ),
    ("eliminate_full_outer_join", t::eliminate_full_outer_join),
    ("move_ctes_to_top_level", t::move_ctes_to_top_level),
    ("ensure_bools", t::ensure_bools),
    ("unqualify_columns", t::unqualify_columns),
    ("_unalias_pivot", spark2::unalias_pivot),
    (
        "_unqualify_pivot_columns",
        snowflake::unqualify_pivot_columns,
    ),
    (
        "_eliminate_between_in_delete",
        starrocks::eliminate_between_in_delete,
    ),
    ("unqualify_pivot_fields", t::unqualify_pivot_fields),
    ("remove_unique_constraints", t::remove_unique_constraints),
    (
        "move_schema_columns_to_partitioned_by",
        t::move_schema_columns_to_partitioned_by,
    ),
    (
        "move_partitioned_by_to_schema_columns",
        t::move_partitioned_by_to_schema_columns,
    ),
    ("struct_kv_to_alias", t::struct_kv_to_alias),
    ("eliminate_join_marks", t::eliminate_join_marks),
    ("any_to_exists", t::any_to_exists),
    ("inherit_struct_field_names", t::inherit_struct_field_names),
];

/// Runs a rewrite on the node's tree and returns the object of the node it gives back, if any.
fn rewrite<'py>(
    expression: &Bound<'py, PyAny>,
    fun: impl FnOnce(&mut Ast, NodeId) -> Result<Option<NodeId>, SqlglotError>,
) -> PyResult<Option<Bound<'py, Node>>> {
    let py = expression.py();
    let node = expression.cast::<Node>().map_err(|_| {
        PyTypeError::new_err(format!(
            "expected an expression, got {}",
            expression.get_type()
        ))
    })?;
    let found = handle(node)?.with(&[], |tree, id, _| {
        let new = fun(tree.ast, id)?;
        Ok::<_, SqlglotError>(new.map(|new| tree.handle(new)))
    });
    let found = found.map_err(|error| to_py(py, &error))?;
    found.map(|handle| wrap(py, &handle)).transpose()
}

#[pyfunction]
fn _transform<'py>(
    name: &str,
    expression: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, Node>>> {
    let (_, transform) = TRANSFORMS
        .iter()
        .find(|(known, _)| *known == name)
        .ok_or_else(|| PyKeyError::new_err(name.to_owned()))?;
    let found = rewrite(expression, |ast, id| transform(ast, id).map(Some));
    match ASSERTING.contains(&name) {
        true => found.map_err(|error| assertion(expression.py(), error)),
        false => found,
    }
}

/// The transforms whose value errors are `assert` statements in sqlglot.
const ASSERTING: [&str; 4] = [
    "eliminate_join_marks",
    "remove_unique_constraints",
    "move_schema_columns_to_partitioned_by",
    "move_partitioned_by_to_schema_columns",
];

fn assertion(py: Python<'_>, error: PyErr) -> PyErr {
    let message = error.value(py).to_string();
    // `to_identifier` raises a real `ValueError`
    match error.is_instance_of::<PyValueError>(py) && !message.starts_with("Name needs") {
        true => PyAssertionError::new_err(message),
        false => error,
    }
}

#[pyfunction]
fn _unnest_with_offset<'py>(
    expression: &Bound<'py, PyAny>,
    require_alias: bool,
    input_columns: Option<(String, String)>,
) -> PyResult<Option<Bound<'py, Node>>> {
    let columns = input_columns
        .as_ref()
        .map(|(a, b)| (a.as_str(), b.as_str()));
    rewrite(expression, |ast, id| {
        t::unnest_with_offset(ast, id, require_alias, columns)
    })
}

#[pyfunction]
fn _unnest_to_explode<'py>(
    expression: &Bound<'py, PyAny>,
    using_arrays_zip: bool,
) -> PyResult<Option<Bound<'py, Node>>> {
    rewrite(expression, |ast, id| {
        t::unnest_to_explode(ast, id, using_arrays_zip).map(Some)
    })
}

#[pyfunction]
fn _explode_projection_to_unnest<'py>(
    expression: &Bound<'py, PyAny>,
    index_offset: i64,
    unnest_map: bool,
) -> PyResult<Option<Bound<'py, Node>>> {
    rewrite(expression, |ast, id| {
        t::explode_projection_to_unnest(ast, id, index_offset, unnest_map).map(Some)
    })
}

#[pyfunction]
fn _eliminate_window_clause<'py>(
    expression: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, Node>>> {
    rewrite(expression, |ast, id| {
        t::eliminate_window_clause(ast, id, None).map(Some)
    })
}

/// `tmp_storage_provider` is sqlglot's default, which keeps the expression.
#[pyfunction]
fn _ctas_with_tmp_tables<'py>(
    expression: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, Node>>> {
    let found = rewrite(expression, |ast, id| {
        t::ctas_with_tmp_tables_to_create_tmp_view(ast, id, |_, id| Ok(id)).map(Some)
    });
    found.map_err(|error| assertion(expression.py(), error))
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    macro_rules! add {
        ($($function:ident),*) => {
            $(module.add_function(wrap_pyfunction!($function, module)?)?;)*
        };
    }
    add!(
        _transform,
        _unnest_with_offset,
        _unnest_to_explode,
        _explode_projection_to_unnest,
        _eliminate_window_clause,
        _ctas_with_tmp_tables
    );
    let names: Vec<_> = TRANSFORMS.iter().map(|(name, _)| *name).collect();
    module.add("_TRANSFORMS", names)
}
