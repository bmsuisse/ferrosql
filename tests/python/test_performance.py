"""Rewrites of paths that were quadratic keep their output. Sizes are small: timing is not asserted."""

import ferrosql
from ferrosql import parse_one
from ferrosql.optimizer.simplify import simplify


def to_tsql(sql: str) -> str:
    return ferrosql.transpile(sql, read="duckdb", write="tsql")[0]


def test_connector_chain() -> None:
    sql = "SELECT 1 WHERE a /* x */ AND b AND (c OR d OR e)"
    assert parse_one(sql).sql() == sql


def test_nested_ctes_move_to_the_top_in_order() -> None:
    sql = (
        "SELECT * FROM (WITH b AS (WITH a AS (SELECT 1 AS x) SELECT x FROM a) SELECT x FROM b) AS s "
        "UNION ALL SELECT * FROM (WITH c AS (SELECT 2 AS x) SELECT x FROM c) AS t"
    )
    assert to_tsql(sql) == (
        "WITH a AS (SELECT 1 AS x), b AS (SELECT x AS x FROM a), c AS (SELECT 2 AS x) "
        "SELECT * FROM (SELECT x AS x FROM b) AS s UNION ALL SELECT * FROM (SELECT x AS x FROM c) AS t"
    )
