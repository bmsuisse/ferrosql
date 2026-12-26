"""Rewrites of paths that were quadratic keep their output. Sizes are small: timing is not asserted."""

import ferrosql
from ferrosql import parse_one
from ferrosql.optimizer.simplify import simplify


def to_tsql(sql: str) -> str:
    return ferrosql.transpile(sql, read="duckdb", write="tsql")[0]


def test_connector_chain() -> None:
    sql = "SELECT 1 WHERE a /* x */ AND b AND (c OR d OR e)"
    assert parse_one(sql).sql() == sql
