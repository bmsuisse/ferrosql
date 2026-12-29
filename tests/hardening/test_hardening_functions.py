"""Functions, indexes and operators that mean something else in the target engine (`docs/fixes.md`).

DuckDB runs the source; the Spark output was compared with Spark 4.3, which is not available here.
"""

import logging

import duckdb
import pytest

import ferrosql


def spark(sql, read="duckdb"):
    return ferrosql.transpile(sql, read=read, write="databricks")[0]


@pytest.mark.parametrize("unit", ["day", "hour", "minute", "second", "millisecond", "microsecond"])
def test_date_truncated_to_a_day_or_finer_is_the_date(unit):
    sql = f"SELECT date_trunc('{unit}', CAST('2024-05-15' AS DATE))"
    assert spark(sql) == "SELECT CAST('2024-05-15' AS DATE)"
    assert str(duckdb.sql(sql).fetchall()[0][0]).startswith("2024-05-15")


@pytest.mark.parametrize(
    "sql,read,expected",
    [
        ("SELECT DATE_TRUNC(d, ISOWEEK)", "bigquery", "SELECT TRUNC(d, 'WEEK')"),
        ("SELECT DATE_TRUNC('DAY', CAST(x AS DATE))", "snowflake", "SELECT CAST(x AS DATE)"),
        ("SELECT TRUNC(x, 'DD')", "oracle", "SELECT CAST(x AS DATE)"),
        # a time of day is kept
        ("SELECT TRUNC(x, 'HH')", "oracle", "SELECT DATE_TRUNC('HOUR', x)"),
        # NULL in Spark as written
        ("SELECT trunc(x, 'DAY')", "databricks", "SELECT TRUNC(x, 'DAY')"),
        ("SELECT trunc(x, 'HOUR')", "spark2", "SELECT TRUNC(x, 'HOUR')"),
    ],
)
def test_date_truncation_towards_spark(sql, read, expected):
    assert spark(sql, read) == expected


@pytest.mark.parametrize("unit", ["decade", "century", "millennium", "isoyear", "yearweek"])
def test_date_truncation_spark_cannot_do_is_reported(unit, caplog):
    with caplog.at_level(logging.WARNING, "sqlglot"):
        spark(f"SELECT date_trunc('{unit}', CAST(d AS DATE))")
    assert "Spark cannot truncate a date to" in caplog.text


@pytest.mark.parametrize(
    "sql,expected,value",
    [
        ("SELECT [10, 20, 30][-1]", "SELECT TRY_ELEMENT_AT(ARRAY(10, 20, 30), -1)", 30),
        ("SELECT list_value(10, 20)[-2]", "SELECT TRY_ELEMENT_AT(ARRAY(10, 20), -2)", 10),
        ("SELECT [10, 20][-9]", "SELECT TRY_ELEMENT_AT(ARRAY(10, 20), -9)", None),
        (
            "SELECT [[1, 2], [3, 4]][-1][-2]",
            "SELECT TRY_ELEMENT_AT(TRY_ELEMENT_AT(ARRAY(ARRAY(1, 2), ARRAY(3, 4)), -1), -2)",
            3,
        ),
        ("SELECT l[-1] FROM (SELECT [10, 20] AS l)", "SELECT TRY_ELEMENT_AT(l, -1) FROM (SELECT ARRAY(10, 20) AS l)", 20),
    ],
)
def test_negative_list_index_counts_from_the_end(sql, expected, value):
    assert spark(sql) == expected
    assert duckdb.sql(sql).fetchall() == [(value,)]


def test_negative_index_from_another_source_is_not_from_the_end():
    # NULL in PostgreSQL
    assert "ELEMENT_AT" not in spark("SELECT (ARRAY[1, 2, 3])[-1]", "postgres")
