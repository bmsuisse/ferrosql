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


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT t.a FROM t WHERE EXISTS (SELECT 1 FROM u JOIN v ON u.a = v.a AND b > 4 "
        "JOIN w ON w.b = v.a JOIN x ON x.b = w.b)",
        "SELECT t.a, (SELECT MAX(z) FROM u, UNNEST([b]) AS l(z), w, x) FROM t",
        "SELECT t.a, (SELECT MAX(z) FROM u, LATERAL (SELECT b AS z) AS l, w, x) FROM t",
        "SELECT t.b FROM t WHERE EXISTS "
        "(SELECT 1 FROM u JOIN v USING (a) WHERE EXISTS (SELECT 1 FROM w WHERE w.b = a))",
        "SELECT t.a FROM t WHERE EXISTS (SELECT 1 FROM u NATURAL JOIN v WHERE a > 0)",
        "SELECT z FROM u JOIN v USING (a), UNNEST([a]) AS l(z)",
        "SELECT z FROM u NATURAL JOIN v, UNNEST([a]) AS l(z)",
        "SELECT t.a, (SELECT MAX(z) FROM u JOIN v USING (a), UNNEST([a]) AS l(z)) FROM t",
        "SELECT z FROM w SEMI JOIN v ON w.b = v.a, u, UNNEST([a]) AS l(z), x",
    ],
)
def test_sources_not_visible_to_a_column_do_not_make_it_ambiguous(sql: str) -> None:
    schema = {**SCHEMA, "t": {"a": "int", "b": "int"}, "w": {"b": "int"}, "x": {"b": "int"}}
    qualify(parse_one(sql, read="duckdb"), schema=schema, dialect="duckdb")
