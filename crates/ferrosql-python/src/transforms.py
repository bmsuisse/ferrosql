"""`ferrosql.transforms`. Owner C, see `handoff/python-owners.md`.

`_parent` is the `ferrosql` module and `_module(name, *functions, **members)` adds
`ferrosql.<name>`, which the compat shim then offers as `sqlglot.<name>`.
"""

import sys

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

sys.modules["ferrosql.generators.snowflake"]._unqualify_pivot_columns.__doc__ = """Snowflake doesn't allow columns referenced in UNPIVOT to be qualified,
so we need to unqualify them. Same goes for ANY ORDER BY <column>.

Example:
    >>> from sqlglot import parse_one
    >>> expr = parse_one("SELECT * FROM m_sales UNPIVOT(sales FOR month IN (m_sales.jan, feb, mar, april))")
    >>> print(_unqualify_pivot_columns(expr).sql(dialect="snowflake"))
    SELECT * FROM m_sales UNPIVOT(sales FOR month IN (jan, feb, mar, april))
"""

sys.modules["ferrosql.generators.spark2"]._unalias_pivot.__doc__ = """Spark doesn't allow PIVOT aliases, so we need to remove them and possibly wrap a
pivoted source in a subquery with the same alias to preserve the query's semantics.

Example:
    >>> from sqlglot import parse_one
    >>> expr = parse_one("SELECT piv.x FROM tbl PIVOT (SUM(a) FOR b IN ('x')) piv")
    >>> print(_unalias_pivot(expr).sql(dialect="spark"))
    SELECT piv.x FROM (SELECT * FROM tbl PIVOT(SUM(a) FOR b IN ('x'))) AS piv
"""

sys.modules["ferrosql.generators.starrocks"]._eliminate_between_in_delete.__doc__ = """StarRocks doesn't support BETWEEN in DELETE statements, so we convert
BETWEEN expressions to explicit comparisons.

https://docs.starrocks.io/docs/sql-reference/sql-statements/table_bucket_part_index/DELETE/#parameters

Example:
    >>> from sqlglot import parse_one
    >>> expr = parse_one("DELETE FROM t WHERE x BETWEEN 1 AND 10")
    >>> print(_eliminate_between_in_delete(expr).sql(dialect="starrocks"))
    DELETE FROM t WHERE x >= 1 AND x <= 10
"""

sys.modules["ferrosql.transforms"].unqualify_pivot_fields.__doc__ = """Some dialects only accept simple column names in a (UN)PIVOT's FOR clause and IN-list
(Oracle raises ORA-01748), even though the aggregate itself may stay qualified.

Example:
    >>> from sqlglot import parse_one
    >>> expr = parse_one("SELECT * FROM tbl PIVOT (SUM(tbl.sales) FOR tbl.quarter IN ('Q1', 'Q2'))")
    >>> print(unqualify_pivot_fields(expr).sql(dialect="spark"))
    SELECT * FROM tbl PIVOT(SUM(tbl.sales) FOR quarter IN ('Q1', 'Q2'))
"""
