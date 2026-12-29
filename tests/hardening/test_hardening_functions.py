"""Functions, indexes and operators that mean something else in the target engine (`docs/fixes.md`).

DuckDB runs the source; the Spark output was compared with Spark 4.3, which is not available here.
"""

import logging

import duckdb
import pytest

import ferrosql
from ferrosql import exp, parse_one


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
        ("SELECT range(5)[-1]", "SELECT TRY_ELEMENT_AT(IF(FALSE, ARRAY(), SEQUENCE(0, 4)), -1)", 4),
    ],
)
def test_negative_list_index_counts_from_the_end(sql, expected, value):
    assert spark(sql) == expected
    assert duckdb.sql(sql).fetchall() == [(value,)]


def test_negative_index_of_an_unknown_column_stays():
    assert spark("SELECT l[-1] FROM t") == "SELECT l[-1] FROM t"


def test_negative_index_from_another_source_is_not_from_the_end():
    # NULL in PostgreSQL
    assert "ELEMENT_AT" not in spark("SELECT (ARRAY[1, 2, 3])[-1]", "postgres")


TS = "TIMESTAMP '2024-03-03 10:11:12.5'"


@pytest.mark.parametrize(
    "sql,value",
    [
        # 2024-03-03 is a Sunday
        ("SELECT date_part('dayofweek', DATE '2024-03-03')", 1),
        ("SELECT date_part('DOW', DATE '2024-03-03')", 1),
        ("SELECT date_part('dayofweek_iso', DATE '2024-03-03')", 7),
        ("SELECT EXTRACT(DOW_ISO FROM DATE '2024-03-03')", 7),
        (f"SELECT date_part('second', {TS})", 12.5),
        (f"SELECT date_part('secs', {TS})", 12.5),
        (f"SELECT EXTRACT(SECOND FROM {TS})", 12.5),
    ],
)
def test_databricks_date_fields_to_duckdb(sql, value):
    out = ferrosql.transpile(sql, read="databricks", write="duckdb")[0]
    assert duckdb.sql(out).fetchall() == [(value,)]


@pytest.mark.parametrize(
    "sql,expected",
    [
        ("SELECT date_part('second', t)", "SELECT CAST(DATE_PART('second', t) AS INT)"),
        ("SELECT EXTRACT(SECOND FROM t)", "SELECT CAST(EXTRACT(SECOND FROM t) AS INT)"),
    ],
)
def test_duckdb_seconds_are_whole(sql, expected):
    assert spark(sql) == expected


@pytest.mark.parametrize(
    "sql,value",
    [
        ("SELECT filter(array(0, 2, 3), (x, i) -> x > i)", [2, 3]),
        ("SELECT transform(array(1, 2, 3), (x, i) -> x + i)", [1, 3, 5]),
        ("SELECT transform(array(5, 7), (x, I) -> i * 10 + x)", [5, 17]),
        ("SELECT transform(array(5, 7), (x, i) -> transform(array(1, 2), (y, i) -> i))", [[0, 1], [0, 1]]),
        ("SELECT transform(array(5, 7), (x, i) -> transform(array(1), y -> i + y))", [[1], [2]]),
        ("SELECT transform(array(5, 7), (x, i) -> named_struct('i', i).i)", [0, 1]),
        # a subscript is not shifted either, so the two cancel
        ("SELECT transform(array(5, 7, 9), (x, i) -> array(5, 7, 9)[i])", [5, 7, 9]),
        ("SELECT transform(array(5, 7, 9), (x, i) -> element_at(array(5, 7, 9), i + 1))", [5, 7, 9]),
    ],
)
def test_databricks_lambda_index_starts_at_zero(sql, value):
    out = ferrosql.transpile(sql, read="databricks", write="duckdb")[0]
    assert duckdb.sql(out).fetchall() == [(value,)]


@pytest.mark.parametrize(
    "sql,expected",
    [
        ("SELECT list_filter([0, 2, 3], lambda x, i: x > i)", "SELECT FILTER(ARRAY(0, 2, 3), (x, i) -> x > (i + 1))"),
        ("SELECT list_transform([1, 2], (x, i) -> x + i)", "SELECT TRANSFORM(ARRAY(1, 2), (x, i) -> x + (i + 1))"),
    ],
)
def test_duckdb_lambda_index_starts_at_one(sql, expected):
    assert spark(sql) == expected


@pytest.mark.parametrize("dialect", ["databricks", "duckdb"])
def test_lambda_index_of_the_same_dialect_stays(dialect):
    sql = "SELECT TRANSFORM(a, (x, i) -> x + i)"
    assert "- 1" not in ferrosql.transpile(sql, read=dialect, write=dialect)[0]
    assert "+ 1" not in ferrosql.transpile(sql, read=dialect, write=dialect)[0]


@pytest.mark.parametrize(
    "sql,expected,value",
    [
        ("SELECT left('abc', -1)", "SELECT LEFT('abc', LENGTH('abc') - 1)", "ab"),
        ("SELECT right('abc', -2)", "SELECT RIGHT('abc', LENGTH('abc') - 2)", "c"),
        ("SELECT substring('hello', 0, 3)", "SELECT SUBSTRING('hello', 1, 2)", "he"),
        ("SELECT substr('hello', 0, 0)", "SELECT SUBSTRING('hello', 1, 0)", ""),
        ("SELECT substring('hello' FROM 0 FOR 3)", "SELECT SUBSTRING('hello', 1, 2)", "he"),
        ("SELECT substring('hello', 0)", "SELECT SUBSTRING('hello', 0)", "hello"),
    ],
)
def test_duckdb_string_bounds(sql, expected, value):
    assert spark(sql) == expected
    assert duckdb.sql(sql).fetchall() == [(value,)]


def test_substring_from_zero_in_spark_stays():
    assert spark("SELECT substring('hello', 0, 3)", "databricks") == "SELECT SUBSTRING('hello', 0, 3)"


def duck(sql, read="databricks"):
    return ferrosql.transpile(sql, read=read, write="duckdb")[0]


@pytest.mark.parametrize("unit", ["MM", "mon", "yy", "yyyy"])
@pytest.mark.parametrize("call", ["trunc(d, '{}')", "date_trunc('{}', d)"])
def test_databricks_short_units_to_duckdb(call, unit):
    out = duck(f"SELECT {call.format(unit)} FROM (SELECT DATE '2024-05-15' AS d) AS t")
    assert str(duckdb.sql(out).fetchall()[0][0]).startswith("2024-05-01" if unit.lower().startswith("m") else "2024-01-01")


def test_last_ignoring_nulls_to_duckdb():
    out = duck("SELECT last(x, true) FROM (SELECT unnest([1, NULL]) AS x) AS t")
    assert duckdb.sql(out).fetchall() == [(1,)]


@pytest.mark.parametrize("fmt,value", [("FMDay", "Sunday"), ("Dy", "Sun")])
def test_postgres_day_names_to_duckdb(fmt, value):
    out = duck(f"SELECT TO_CHAR(DATE '2024-03-03', '{fmt}')", "postgres")
    assert duckdb.sql(out).fetchall() == [(value,)]


@pytest.mark.parametrize("read", ["duckdb", "postgres"])
def test_extract_epoch_to_databricks(read):
    out = ferrosql.transpile("SELECT EXTRACT(EPOCH FROM ts)", read=read, write="databricks")[0]
    assert out == "SELECT UNIX_MICROS(CAST(ts AS TIMESTAMP)) / 1000000"


def test_ordinality_to_bigquery_is_reported(caplog):
    with caplog.at_level(logging.WARNING, "sqlglot"):
        ferrosql.transpile("SELECT * FROM UNNEST([10, 20]) WITH ORDINALITY AS t(x, n)", read="duckdb", write="bigquery")
    assert "WITH OFFSET counts from 0" in caplog.text


@pytest.mark.parametrize(
    "sql,rows",
    [
        ("SELECT t.col FROM explode(array(1, 2)) AS t", [(1,), (2,)]),
        ("SELECT col FROM explode(array(1, 2))", [(1,), (2,)]),
        ("SELECT c FROM explode(array(1, 2)) AS t(c)", [(1,), (2,)]),
        ("SELECT key, value FROM explode(map(1, 'a', 2, 'b'))", [(1, "a"), (2, "b")]),
        ("SELECT t.col FROM explode_outer(array(1, 2)) AS t", [(1,), (2,)]),
        ("SELECT col FROM explode_outer(CAST(array() AS ARRAY<INT>))", [(None,)]),
        ("SELECT t.pos, t.col FROM posexplode(array(10, 20)) AS t", [(0, 10), (1, 20)]),
        ("SELECT t.x, t.y FROM inline(array(named_struct('x', 1, 'y', 'a'))) AS t", [(1, "a")]),
        ("SELECT * FROM inline(array(struct(1, 'a'), struct(2, 'b')))", [(1, "a"), (2, "b")]),
        ("SELECT x FROM inline_outer(array(named_struct('x', 1)))", [(1,)]),
        ("SELECT * FROM explode(array(1)), explode(array(2))", [(1, 2)]),
        ("SELECT t.col FROM a, LATERAL explode(a.x) AS t", [(1,), (2,)]),
        ("SELECT col FROM a, LATERAL explode(a.x)", [(1,), (2,)]),
        ("SELECT t.col FROM a, explode(a.x) AS t", [(1,), (2,)]),
        ("SELECT t.col FROM a LEFT JOIN LATERAL explode(a.x) AS t ON TRUE", [(1,), (2,)]),
        ("SELECT t.col FROM a, LATERAL explode_outer(a.x) AS t", [(1,), (2,)]),
        ("SELECT col FROM a LATERAL VIEW explode(x) t", [(1,), (2,)]),
    ],
)
def test_table_generators_name_their_columns_for_duckdb(sql, rows):
    out = duck(sql.replace("FROM a ", "FROM (SELECT array(1, 2) AS x) AS a ").replace("FROM a,", "FROM (SELECT array(1, 2) AS x) AS a,"))
    assert sorted(duckdb.sql(out).fetchall(), key=repr) == sorted(rows, key=repr)


def test_table_generator_output():
    assert duck("SELECT t.col FROM explode(array(1, 2)) AS t") == "SELECT t.col FROM UNNEST([1, 2]) AS t(col)"


ESCAPED = [
    r"'a_1' LIKE 'a\\_%'",
    r"'a_1' ILIKE 'A\\_%'",
    r"'ab1' LIKE 'a\\_%'",
    r"'a_1' NOT LIKE 'a\\_%'",
    r"like('a_1', 'a\\_%')",
    r"'a_1' LIKE ANY ('a\\_%', 'b')",
    r"'a_1' LIKE ALL ('a\\_%', '%1')",
]


@pytest.mark.parametrize("read", ["databricks", "postgres"])
@pytest.mark.parametrize("sql", ESCAPED)
def test_backslash_escapes_a_like_pattern(sql, read):
    if read == "postgres":
        sql = sql.replace("\\\\", "\\")
    out = duck(f"SELECT {sql}", read)
    assert "ESCAPE '\\'" in out
    assert duckdb.sql(out).fetchall() == [(not ("'ab1'" in sql or "NOT" in sql),)]


@pytest.mark.parametrize("write", ["databricks", "postgres"])
def test_duckdb_backslash_in_a_like_pattern_is_literal(write):
    out = ferrosql.transpile(r"SELECT x LIKE 'stg\_%'", read="duckdb", write=write)[0]
    assert parse_one(out, write).find(exp.Literal).this == r"stg\\_%"


def test_like_of_the_same_dialect_stays():
    for dialect in ["databricks", "duckdb", "postgres"]:
        sql = ferrosql.transpile(r"SELECT x LIKE 'a\\_%'", read=dialect, write=dialect)[0]
        assert "ESCAPE" not in sql
        assert parse_one(sql, dialect) == parse_one(r"SELECT x LIKE 'a\\_%'", dialect)


@pytest.mark.parametrize(
    "sql,value",
    [
        ("SELECT 1 | 2 ^ 3", 1),
        ("SELECT 5 | 2 & 4", 5),
        ("SELECT 6 & 3 << 1", 6),
        ("SELECT 5 ^ 3 & 6 | 8", 15),
        ("SELECT 1 | 1 << 2 & 6", 5),
        ("SELECT 8 >> 1 | 1 & 3 ^ 7", 6),
    ],
)
def test_databricks_bitwise_precedence(sql, value):
    assert duckdb.sql(duck(sql)).fetchall() == [(value,)]


@pytest.mark.parametrize("sql", ["SELECT 5 | 2 & 4", "SELECT 6 & 3 | 8 & 9", "SELECT 1 | 2 << 1 & 3", "SELECT 13 | 2 & 3 & 1"])
def test_duckdb_bitwise_reads_left_to_right(sql):
    # DuckDB's value from Spark's reading of the output
    back = duck(spark(sql))
    assert duckdb.sql(back).fetchall() == duckdb.sql(sql).fetchall()


def test_spark_shifts_need_no_parentheses():
    assert spark("SELECT (a | b) << 1") == "SELECT SHIFTLEFT(a | b, 1)"
