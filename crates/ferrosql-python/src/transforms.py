"""`ferrosql.transforms`. Owner C, see `handoff/python-owners.md`.

`_parent` is the `ferrosql` module and `_module(name, *functions, **members)` adds
`ferrosql.<name>`, which the compat shim then offers as `sqlglot.<name>`.
"""

exp = _parent.expressions


def _transform(name):
    def transform(expression):
        return exp._transform(name, expression)

    transform.__name__ = transform.__qualname__ = name
    return transform


def unnest_with_offset(expression, *, require_alias=False, input_columns=None):
    return exp._unnest_with_offset(expression, require_alias, input_columns)


def unnest_to_explode(expression, unnest_using_arrays_zip=True):
    return exp._unnest_to_explode(expression, unnest_using_arrays_zip)


def explode_projection_to_unnest(index_offset=0, unnest_map=False):
    def _explode_projection_to_unnest(expression):
        return exp._explode_projection_to_unnest(expression, index_offset, unnest_map)

    return _explode_projection_to_unnest


def eliminate_window_clause(expression, should_inline=None):
    if should_inline is not None:
        raise NotImplementedError("eliminate_window_clause(should_inline=)")
    return exp._eliminate_window_clause(expression)


def ctas_with_tmp_tables_to_create_tmp_view(expression, tmp_storage_provider=None):
    if tmp_storage_provider is not None:
        raise NotImplementedError("ctas_with_tmp_tables_to_create_tmp_view(tmp_storage_provider=)")
    return exp._ctas_with_tmp_tables(expression)


_module(
    "transforms",
    *map(_transform, exp._TRANSFORMS),
    unnest_with_offset,
    unnest_to_explode,
    explode_projection_to_unnest,
    eliminate_window_clause,
    ctas_with_tmp_tables_to_create_tmp_view,
)


def _rewrite(name):
    def transform(expression):
        return exp._transform(name, expression)

    transform.__name__ = transform.__qualname__ = name
    return transform


for _dialect, _name in (
    ("spark2", "_unalias_pivot"),
    ("snowflake", "_unqualify_pivot_columns"),
    ("starrocks", "_eliminate_between_in_delete"),
):
    _module(f"generators.{_dialect}", _rewrite(_name))
