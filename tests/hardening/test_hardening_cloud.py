"""Cloud dialect statements that lost or changed text on a round trip (docs/fixes.md)."""

import duckdb
import pytest

import ferrosql


def one(sql: str, read: str, write: str | None = None) -> str:
    return ferrosql.transpile(sql, read=read, write=write or read)[0]


@pytest.mark.parametrize(
    ("dialect", "sql"),
    [
        ("snowflake", "CREATE OR ALTER SCHEMA s"),
        ("snowflake", "CREATE OR ALTER TABLE t (a INT)"),
        ("snowflake", "ALTER VIEW v SET SECURE"),
        ("spark", "SELECT * FROM STREAM t"),
        ("spark", "SELECT * FROM STREAM s.t AS a"),
        ("spark", "SELECT * FROM stream"),
        ("spark", "SELECT * FROM stream AS s"),
        ("spark", "SELECT DATE_TRUNC(grain, ts) FROM t"),
        ("spark", "SELECT DATE_TRUNC(`grain`, ts) FROM t"),
        ("spark", "DESCRIBE FUNCTION f"),
        ("spark", "DESCRIBE schema.t"),
        ("databricks", "DESCRIBE SCHEMA EXTENDED s"),
        ("databricks", "SELECT DATE_TRUNC(:grain, ts)"),
        ("spark", "SELECT MAX_BY(a, b, 3), MIN_BY(a, b, 2) FROM t"),
        ("spark", "SELECT PERCENTILE(c, 0.5, f) FROM t"),
        ("databricks", "SELECT PERCENTILE(c, 0.5, f) FROM t"),
        ("spark", "SELECT PARSE_JSON('[1]')"),
        ("spark", "SELECT TO_CHAR(x, '99G999')"),
        ("bigquery", "SELECT JSON_OBJECT(key, value) FROM t"),
        ("bigquery", "UPDATE t SET a = DEFAULT WHERE TRUE"),
    ],
)
def test_unchanged(dialect: str, sql: str) -> None:
    assert one(sql, dialect) == sql


@pytest.mark.parametrize(
    ("dialect", "sql", "expected"),
    [
        ("spark", "DESCRIBE TABLE t", "DESCRIBE t"),
        ("spark", "SELECT * FROM `stream` s", "SELECT * FROM `stream` AS s"),
        ("spark", "SELECT DATE_TRUNC(month, ts) FROM t", "SELECT DATE_TRUNC('MONTH', ts) FROM t"),
        ("spark", "SELECT collate('a', 'UNICODE_CI')", "SELECT COLLATE('a', 'UNICODE_CI')"),
        ("spark", "CREATE TEMPORARY TABLE t (a INT) USING PARQUET", "CREATE TEMPORARY TABLE t (a INT) USING PARQUET"),
        ("spark", "CREATE OR REPLACE TEMP TABLE t AS SELECT 1", "CREATE OR REPLACE TEMPORARY VIEW t AS SELECT 1"),
        ("snowflake", "CREATE TABLE t (j INT AS (i * 2) NOT NULL)", "CREATE TABLE t (j INT AS (i * 2) NOT NULL)"),
    ],
)
def test_rewritten(dialect: str, sql: str, expected: str) -> None:
    assert one(sql, dialect) == expected


@pytest.mark.parametrize(
    ("dialect", "sql", "rows"),
    [
        ("spark", "SELECT * FROM VALUES 4, 5 AS t(a)", [(4,), (5,)]),
        ("bigquery", "FROM (SELECT 1 AS a UNION ALL SELECT 1) |> SELECT DISTINCT a", [(1,)]),
    ],
)
def test_rows_on_duckdb(dialect: str, sql: str, rows: list) -> None:
    assert duckdb.sql(one(sql, dialect, "duckdb")).fetchall() == rows


def test_other_dialects_keep_their_spark_output() -> None:
    assert one("SELECT MIN_BY(a, b, 3)", "presto", "spark") == "SELECT MIN_BY(a, b)"
    sql = one("SELECT PARSE_JSON(x):a FROM t", "snowflake", "spark")
    assert sql == "SELECT GET_JSON_OBJECT(x, '$.a') FROM t"


def test_ctes_of_one_name_stay_in_their_queries() -> None:
    sql = one(
        "SELECT * FROM (WITH c AS (SELECT 1 AS v) SELECT v FROM c) AS a, "
        "(WITH c AS (SELECT 2 AS v) SELECT v FROM c) AS b",
        "spark",
    )
    assert duckdb.sql(sql).fetchall() == [(1, 2)]
