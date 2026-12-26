"""A column two sources of a subquery have is ambiguous; it is not the outer query's (`docs/fixes.md`)."""

import pytest

from ferrosql import parse_one
from ferrosql.errors import OptimizeError
from ferrosql.optimizer.qualify import qualify

SCHEMA = {"t": {"a": "int", "b": "int"}, "u": {"a": "int"}, "v": {"a": "int"}}


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT t.a FROM t WHERE EXISTS (SELECT 1 FROM u JOIN v ON u.a = v.a WHERE a > 0)",
        "SELECT t.a, (SELECT MAX(a) FROM u, v) FROM t",
    ],
)
def test_ambiguous_column_is_not_bound_outside(sql: str) -> None:
    with pytest.raises(OptimizeError, match="Ambiguous column 'a'"):
        qualify(parse_one(sql), schema=SCHEMA)


def test_correlation_past_an_unambiguous_subquery_stays() -> None:
    sql = "SELECT t.a FROM t WHERE EXISTS (SELECT 1 FROM u JOIN v ON u.a = v.a WHERE b > 0)"
    assert '"t"."b" > 0' in qualify(parse_one(sql), schema=SCHEMA).sql()
