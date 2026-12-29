"""Issues #11 to #14: where sqlglot drops comments or writes SQL the target cannot read (docs/fixes.md)."""

from __future__ import annotations

import pytest

import ferrosql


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
