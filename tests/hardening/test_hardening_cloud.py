"""Cloud dialect statements that lost or changed text on a round trip (docs/fixes.md)."""

import duckdb
import pytest

import ferrosql
from ferrosql.errors import UnsupportedError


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


@pytest.mark.parametrize(
    ("read", "write", "sql", "expected"),
    [
        ("spark", "spark", "CREATE TEMP TABLE IF NOT EXISTS x AS SELECT 1 AS a",
         "CREATE TEMPORARY VIEW x AS SELECT 1 AS a"),
        ("databricks", "databricks", "CREATE TEMP TABLE IF NOT EXISTS x AS SELECT 1 AS a",
         "CREATE TEMPORARY TABLE IF NOT EXISTS x AS SELECT 1 AS a"),
        ("duckdb", "databricks", "CREATE TEMP TABLE t (a INT)", "CREATE TEMPORARY TABLE t (a INT)"),
        ("duckdb", "spark", "CREATE TEMP TABLE t (a INT)", "CREATE TEMPORARY TABLE t (a INT) USING PARQUET"),
        ("databricks", "spark", "SELECT PARSE_JSON(x):a FROM t", "SELECT GET_JSON_OBJECT(x, '$.a') FROM t"),
        ("databricks", "spark", "WITH c AS (SELECT PARSE_JSON(x) AS v FROM t) SELECT v:a FROM c",
         "WITH c AS (SELECT x AS v FROM t) SELECT GET_JSON_OBJECT(v, '$.a') FROM c"),
        ("databricks", "bigquery", "SELECT default FROM t", "SELECT `default` FROM t"),
        ("spark", "spark", "UPDATE stream s SET a = 1", "UPDATE stream AS s SET a = 1"),
        ("spark", "spark", "DELETE FROM stream s WHERE s.a = 1", "DELETE FROM stream AS s WHERE s.a = 1"),
        ("spark", "spark", "MERGE INTO stream s USING u ON s.a = u.a WHEN MATCHED THEN DELETE",
         "MERGE INTO stream AS s USING u ON s.a = u.a WHEN MATCHED THEN DELETE"),
        ("spark", "spark", "SELECT * FROM stream VERSION AS OF 1", "SELECT * FROM stream VERSION AS OF 1"),
        ("spark", "spark", "SELECT * FROM stream TIMESTAMP AS OF '2024-01-01'",
         "SELECT * FROM stream TIMESTAMP AS OF '2024-01-01'"),
        ("spark", "spark", "SELECT * FROM a JOIN STREAM b ON a.i = b.i", "SELECT * FROM a JOIN STREAM b ON a.i = b.i"),
        ("postgres", "postgres", "SELECT JSON_OBJECT(key VALUE value) FROM t",
         "SELECT JSON_OBJECT(key: value) FROM t"),
        ("postgres", "postgres", "SELECT JSON_OBJECT(k VALUE value) FROM t", "SELECT JSON_OBJECT(k: value) FROM t"),
        ("mysql", "mysql", "SELECT * FROM (VALUES ROW(1, 2), ROW(3, 4)) AS t",
         "SELECT * FROM (SELECT 1, 2 UNION ALL SELECT 3, 4) AS t"),
    ],
)
def test_review_cases(read: str, write: str, sql: str, expected: str) -> None:
    assert one(sql, read, write) == expected


@pytest.mark.parametrize("write", ["databricks", "spark", "bigquery", "postgres", "duckdb"])
def test_or_alter_is_reported_where_it_does_not_exist(write: str) -> None:
    with pytest.raises(UnsupportedError):
        ferrosql.transpile("CREATE OR ALTER VIEW v AS SELECT 1", read="snowflake", write=write, unsupported_level=ferrosql.ErrorLevel.RAISE)


def test_pipe_distinct_after_limit_keeps_the_limit_first() -> None:
    sql = one("FROM (SELECT 1 AS a UNION ALL SELECT 1 UNION ALL SELECT 2) |> ORDER BY a |> LIMIT 2 |> SELECT DISTINCT a",
              "bigquery", "duckdb")
    assert duckdb.sql(sql).fetchall() == [(1,)]


def test_spark_column_as_trunc_unit_stays_a_column_in_duckdb() -> None:
    sql = one("SELECT DATE_TRUNC(grain, ts) AS d FROM VALUES ('MONTH', TIMESTAMP '2024-05-17') AS t(grain, ts)",
              "spark", "duckdb")
    assert "'GRAIN'" not in sql
    assert str(duckdb.sql(sql).fetchall()[0][0]).startswith("2024-05-01")


@pytest.mark.parametrize("read", ["spark", "databricks"])
@pytest.mark.parametrize("write", ["spark", "databricks"])
def test_to_json_stays_around_a_kept_parse_json(read: str, write: str) -> None:
    sql = "SELECT TO_JSON(PARSE_JSON(x)) = TO_JSON(PARSE_JSON(y)) FROM t"
    assert one(sql, read, write) == sql


@pytest.mark.parametrize("dialect", ["oracle", "trino", "postgres"])
@pytest.mark.parametrize("value", ["-1", "NULL", "TRUE", "CASE WHEN a THEN 1 END", ":p", "value"])
def test_json_object_key_keyword_is_read_first(dialect: str, value: str) -> None:
    out = one(f"SELECT JSON_OBJECT(KEY value VALUE {value})", dialect)
    assert out == one(f"SELECT JSON_OBJECT(value: {value})", dialect)


def test_pipe_distinct_after_limit_keeps_the_table_name() -> None:
    sql = one("FROM t |> ORDER BY a |> LIMIT 2 |> SELECT DISTINCT t.a", "bigquery", "duckdb")
    db = duckdb.connect()
    db.execute("CREATE TABLE t AS FROM (VALUES (1), (1), (2)) AS v(a)")
    assert db.execute(sql).fetchall() == [(1,)]
