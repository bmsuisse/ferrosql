"""Issues #11 to #14: where sqlglot drops comments or writes SQL the target cannot read (docs/fixes.md)."""

from __future__ import annotations

import duckdb
import pytest

import ferrosql


def _to(sql: str, write: str) -> str:
    return ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ferrosql.ErrorLevel.RAISE)[0]


def _rows(*statements: str) -> list[tuple]:
    con = duckdb.connect(":memory:")
    for statement in statements:
        rows = con.execute(statement).fetchall()
    return sorted(rows, key=repr)


@pytest.mark.parametrize(
    "sql",
    [
        "WITH a AS (/* why */ SELECT 1 AS x) SELECT x FROM a",
        "SELECT 1 WHERE 1 IN (/* why */ SELECT 1)",
        "SELECT x FROM (/* why */ SELECT 1 AS x) AS t",
        "SELECT 1 WHERE EXISTS(/* why */ SELECT 1)",
        "SELECT (/* why */ SELECT 1) AS y",
        "SELECT 1 WHERE 1 > ALL (/* why */ SELECT 1)",
        "SELECT ARRAY(/* why */ SELECT 1)",
        "INSERT INTO t (/* why */ SELECT 1)",
        "CREATE TABLE t AS (/* why */ SELECT 1 AS x)",
        "SELECT * FROM u CROSS JOIN LATERAL (/* why */ SELECT u.x) AS l",
        "(/* why */ SELECT 1) UNION (/* why */ SELECT 2)",
        "WITH a AS (\n-- why\nWITH b AS (SELECT 1 AS x) SELECT x FROM b) SELECT x FROM a",
    ],
)
@pytest.mark.parametrize("dialect", ["duckdb", "databricks"])
def test_comment_after_the_parenthesis_of_a_query_stays(dialect: str, sql: str) -> None:
    once = ferrosql.transpile(sql, read=dialect, write=dialect)[0]
    assert once.count("why") == sql.count("why")
    assert ferrosql.transpile(once, read=dialect, write=dialect) == [once]


JOINED = (
    "CREATE TABLE a AS SELECT * FROM (VALUES (1, 1), (2, 2), (NULL, 3)) AS v(id, x)",
    "CREATE TABLE b AS SELECT * FROM (VALUES (1, 10), (3, 30), (NULL, 40)) AS v(id, y)",
)


@pytest.mark.parametrize(
    ("condition", "rows"),
    [("ON a.id = b.id", [(1, 1, 1, 10)]), ("USING (id)", [(1, 1, 10)])],
)
def test_cross_join_with_a_condition_is_an_inner_join(condition: str, rows: list[tuple]) -> None:
    sql = f"SELECT * FROM a CROSS JOIN b {condition}"
    assert _rows(*JOINED, _to(sql, "duckdb")) == rows
    assert _to(sql, "postgres") == f"SELECT * FROM a JOIN b {condition}"
    assert _to(sql, "databricks") == sql
