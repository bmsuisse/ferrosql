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
    assert out == "SELECT UNIX_MICROS(ts + INTERVAL '0' SECOND) / 1000000"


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
    assert spark("SELECT a | b << 1") == "SELECT SHIFTLEFT(a | b, 1)"


def duck(sql, read="databricks"):
    return ferrosql.transpile(sql, read=read, write="duckdb")[0]


SECONDS = "(VALUES (TIMESTAMP '2024-03-03 10:59:59.999')) AS v(ts)"


@pytest.mark.parametrize(
    "sql,value",
    [
        # Spark truncates the 59.999 seconds, DuckDB would round them
        ("CAST(extract(second from ts) AS INT)", 59),
        ("INT(extract(second from ts))", 59),
        ("TRY_CAST(extract(second from ts) AS INT)", 59),
        ("CAST(date_part('second', ts) AS BIGINT)", 59),
        ("CAST(hour(ts) * 3600 + minute(ts) * 60 + extract(second from ts) AS BIGINT)", 39599),
        ("extract(second from ts) DIV 10", 5),
    ],
)
def test_integer_casts_of_seconds_truncate(sql, value):
    assert duckdb.sql(duck(f"SELECT {sql} FROM {SECONDS}")).fetchall() == [(value,)]


@pytest.mark.parametrize(
    "sql,value",
    [
        ("extract(second from ts) * 1000", 59999),
        ("round(extract(second from ts))", 60),
        ("CAST(extract(second from ts) > 59.5 AS INT)", 1),
        ("sum(extract(second from ts))", 59.999),
    ],
)
def test_seconds_used_as_they_are_keep_the_fraction(sql, value):
    assert float(duckdb.sql(duck(f"SELECT {sql} FROM {SECONDS}")).fetchall()[0][0]) == value


@pytest.mark.parametrize(
    "sql",
    [
        "INSERT INTO u SELECT extract(second from ts) FROM t",
        "SELECT CAST(extract(second from ts) AS INT), count(*) FROM t GROUP BY extract(second from ts)",
        "SELECT repeat('a', extract(second from ts)) FROM t",
    ],
)
def test_seconds_of_an_unknown_use_are_whole(sql):
    assert "MICROSECOND" not in duck(sql)


def test_seconds_come_back_from_a_round_trip():
    # DuckDB's are whole
    there = spark("SELECT extract(second from ts) FROM t")
    assert duck(there) == "SELECT CAST(EXTRACT(SECOND FROM ts) AS INT) FROM t"
    # an integer cast around them takes no second one
    assert spark(duck(there)) == there
    # Spark's have the fraction, and it knows no MICROSECOND
    there = duck("SELECT extract(second from ts) FROM t")
    assert spark(there) == "SELECT EXTRACT(SECOND FROM ts) FROM t"


@pytest.mark.parametrize(
    "condition",
    [
        "x LIKE '%' || regexp_replace(y, '\\D', '', 'g') || '%'",
        "x LIKE regexp_replace(y, '\\s+', '%', 'g')",
        "x LIKE CASE WHEN x = 'a\\b' THEN 'a%' ELSE 'q' END",
        "x LIKE coalesce(nullif(y, 'a\\b'), 'a%')",
    ],
)
def test_like_keeps_the_backslashes_which_are_no_pattern_text(condition):
    written = spark(f"SELECT {condition} FROM t")
    assert "\\\\\\\\" not in written


@pytest.mark.parametrize(
    "condition,expected",
    [
        ("x LIKE CASE WHEN y THEN 'a\\_' ELSE 'b' END", "'a\\\\\\\\_'"),
        ("x LIKE '%' || coalesce(y, 'a\\_')", "'a\\\\\\\\_'"),
        ("x LIKE E'a\\\\_%'", "'a\\\\\\\\_%'"),
    ],
)
def test_like_pattern_text_is_escaped_for_spark(condition, expected):
    assert expected in spark(f"SELECT {condition} FROM t")


@pytest.mark.parametrize("like", ["LIKE", "NOT LIKE", "ILIKE", "NOT ILIKE"])
def test_raw_like_pattern_round_trips(like):
    sql = f"SELECT x {like} r'a\\_%' FROM (VALUES ('a_b'), ('axb')) AS v(x)"
    there = duck(sql)
    expected = [(not like.startswith("NOT"),), (like.startswith("NOT"),)]
    assert duckdb.sql(there).fetchall() == expected
    assert spark(there).count("'a\\\\_%'") == 1 and "ESCAPE" in spark(there)


@pytest.mark.parametrize(
    "operand",
    ["TIME '10:11:12'", "CAST('10:11:12' AS TIME)", "t"],
)
def test_epoch_of_what_may_be_a_time_fails_loudly(operand):
    # `UNIX_MICROS` takes no TIME, also after adding to it; a cast to TIMESTAMP would take it
    written = spark(f"SELECT extract(epoch FROM {operand}) FROM x")
    assert "+ INTERVAL '0' SECOND) / 1000000" in written
    assert "AS TIMESTAMP) + INTERVAL" not in written


def test_epoch_cast_to_an_integer_is_rounded():
    written = spark("SELECT extract(epoch FROM ts)::BIGINT FROM t")
    assert written == (
        "SELECT CAST(RINT(UNIX_MICROS(ts + INTERVAL '0' SECOND) / 1000000) AS BIGINT) FROM t"
    )


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT CAST(extract(epoch FROM ts) AS TEXT) FROM t",
        "SELECT e FROM (SELECT extract(epoch FROM ts) AS e FROM t)",
    ],
)
def test_epoch_of_an_unknown_use_stays_loud(sql, caplog):
    with caplog.at_level(logging.WARNING, "sqlglot"):
        assert "EXTRACT(EPOCH FROM ts)" in spark(sql)
    assert "EPOCH" in caplog.text


def test_date_part_and_datepart_are_one():
    assert spark("SELECT date_part('epoch', ts) FROM t") == spark("SELECT extract(epoch FROM ts) FROM t")
    assert spark("SELECT datepart('dow', d) FROM t") == spark("SELECT date_part('dow', d) FROM t")
    assert "DAYOFWEEK" in duck("SELECT datepart('dow', d) FROM t")


@pytest.mark.parametrize("unit", ["dd", "DAY", "hour", "Q", "M", "decade"])
def test_truncation_spark_gives_null_for_is_null(unit):
    assert duck(f"SELECT trunc(d, '{unit}') FROM t") == "SELECT CAST(NULL AS DATE) FROM t"


@pytest.mark.parametrize("unit", ["q", "d", "decade", "days"])
def test_timestamp_truncation_spark_gives_null_for_is_null(unit):
    assert duck(f"SELECT date_trunc('{unit}', d) FROM t") == "SELECT CAST(NULL AS TIMESTAMP) FROM t"


def test_truncation_to_a_column_named_like_a_unit_is_left():
    assert "NULL" not in duck("SELECT trunc(d, mm) FROM t")
    assert "MONTH" not in duck("SELECT trunc(d, mm) FROM t")


@pytest.mark.parametrize("unit", ["day", "week", "month", "quarter", "year", "hour"])
def test_plural_unit_is_the_singular_for_spark(unit):
    assert spark(f"SELECT date_trunc('{unit}s', ts) FROM t") == spark(
        f"SELECT date_trunc('{unit}', ts) FROM t"
    )


@pytest.mark.parametrize(
    "sql,value",
    [
        ("transform(array(1, 2, 3), (x, i) -> i)[1]", 1),
        ("transform(array(1, 2, 3), (x, i) -> x + i)[0]", 1),
        ("transform(array(1, 2, 3), x -> x * 10)[2]", 30),
        ("filter(array(5, 6, 7), (x, i) -> i > 0)[0]", 6),
        ("element_at(transform(array(1, 2, 3), (x, i) -> i), 1)", 0),
    ],
)
def test_subscript_of_a_transformed_list(sql, value):
    assert duckdb.sql(duck(f"SELECT {sql}")).fetchall() == [(value,)]


@pytest.mark.parametrize(
    "sql",
    ["SELECT 5 | 6 & 3", "SELECT 5 ^ 6 & 3", "SELECT 8 | 1 & 2 ^ 3", "SELECT 5 | (6 & 3)"],
)
def test_spark_adds_no_parentheses_of_its_own(sql):
    written = spark(sql, "databricks")
    assert written.count("(") == sql.count("(") + written.count("XOR(")


@pytest.mark.parametrize("index", ["(-1)", "-(1)", "((-1))"])
def test_negative_index_in_parentheses(index):
    assert "TRY_ELEMENT_AT" in spark(f"SELECT [10, 20][{index}]")


def test_lateral_inline_outer_keeps_the_row_without_elements():
    written = duck("SELECT id, a FROM t, LATERAL inline_outer(st) AS u")
    con = duckdb.connect()
    con.execute("CREATE TABLE t AS SELECT 1 AS id, [{'a': 2}] AS st UNION ALL SELECT 2, []")
    assert sorted(con.execute(written).fetchall()) == [(1, 2), (2, None)]


def test_volatile_negative_length_is_reported_once(caplog):
    with caplog.at_level(logging.WARNING, "sqlglot"):
        spark("SELECT left(CAST(uuid() AS TEXT), -1)")
    assert len(caplog.records) == 1


def test_like_pattern_ending_in_a_lone_backslash_gets_no_escape():
    written = duck("SELECT 'a' LIKE 'a\\'", "postgres")
    assert "ESCAPE" not in written
    assert duckdb.sql(written).fetchall() == [(False,)]


VALUES = "(VALUES (7, 2, CAST(12.75 AS DECIMAL(4, 2)))) AS v(a, b, c)"


@pytest.mark.parametrize(
    "sql,value",
    [
        ("CAST(12.75 AS INT)", 12),
        ("CAST(-2.5 AS INT)", -2),
        ("CAST(a / b AS INT)", 3),
        ("INT(a / b)", 3),
        ("(a / b)::BIGINT", 3),
        ("TRY_CAST(a * 1.5 AS SMALLINT)", 10),
        ("CAST(CAST(c AS DOUBLE) AS TINYINT)", 12),
        ("bigint(round(a / b, 1) + 1)", 4),
        ("CAST(avg(a / b) AS INT)", 3),
        ("CAST(((SELECT max(2.5))) AS INT)", 2),
        ("CAST(a DIV 2.5 AS INT)", 2),
        ("CAST(rint(2.5) AS INT)", 2),
    ],
)
def test_integer_cast_truncates_as_spark_does(sql, value):
    written = duck(f"SELECT {sql} FROM {VALUES}")
    assert duckdb.sql(written).fetchall() == [(value,)]
    # Spark truncates by itself: the way back adds nothing, a second way out not more
    assert "TRUNC" not in spark(written)
    assert duck(spark(written)).count("TRUNC(") == written.count("TRUNC(")


@pytest.mark.parametrize(
    "sql,written",
    [
        ("CAST(2.5 AS INT)", "CAST(ROUND(2.5) AS INT)"),
        ("CAST(a / b AS BIGINT)", "CAST(RINT(a / b) AS BIGINT)"),
        ("TRY_CAST(CAST(a AS DOUBLE) AS INT)", "TRY_CAST(RINT(CAST(a AS DOUBLE)) AS INT)"),
        ("CAST(a AS DECIMAL(9, 2))::INT", "CAST(ROUND(CAST(a AS DECIMAL(9, 2))) AS INT)"),
        # DuckDB's `floor` of an integer is a DOUBLE
        ("CAST(2.5 - floor(length(a)) AS INT)", "CAST(RINT(2.5 - FLOOR(LENGTH(a))) AS INT)"),
        ("CAST(trunc(a / b) AS INT)", "CAST(a / b AS INT)"),
    ],
)
def test_integer_cast_rounds_as_duckdb_does(sql, written):
    out = spark(f"SELECT {sql} FROM t")
    assert out == f"SELECT {written} FROM t"
    # and the way back says the same to DuckDB
    assert duck(spark(duck(out))) == duck(out)


@pytest.mark.parametrize(
    "sql", ["CAST(x AS INT)", "CAST(x + y AS INT)", "CAST(length(x) AS INT)", "CAST(a AS DATE)"]
)
def test_integer_cast_of_no_visible_fraction_is_kept(sql):
    assert duck(f"SELECT {sql} FROM t") == f"SELECT {sql} FROM t".replace("length", "LENGTH")
    assert spark(f"SELECT {sql} FROM t") == f"SELECT {sql} FROM t".replace("length", "LENGTH")


@pytest.mark.parametrize("dialect", ["duckdb", "databricks", "spark"])
def test_integer_cast_in_one_dialect_is_kept(dialect):
    sql = "SELECT CAST(a / b AS INT), CAST(12.75 AS BIGINT)"
    assert ferrosql.transpile(sql, read=dialect, write=dialect)[0] == sql


def test_integer_cast_of_an_unknown_fraction_type_rounds_as_a_decimal():
    written = spark("SELECT CAST(a * 2.5 AS INT) FROM t")
    assert written == "SELECT CAST(ROUND(a * 2.5) AS INT) FROM t"
    assert spark(duck(written)) == written


def test_spark_truncates_an_unknown_fraction_type():
    assert duck("SELECT CAST(a * 2.5 AS INT) FROM t") == "SELECT CAST(TRUNC(a * 2.5) AS INT) FROM t"


def test_epoch_of_parsed_seconds_is_whole():
    written = spark("SELECT CAST(epoch(strptime(s, '%Y-%m-%d %H:%M:%S')) AS INT) FROM t")
    assert "RINT" not in written and "ROUND" not in written


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT (array_agg(x))[-1] FROM t",
        "SELECT q.l[-1] FROM (SELECT [1, 2] AS l) AS q",
        "WITH c AS (SELECT [1, 2] AS l) SELECT l[-1] FROM c",
    ],
)
def test_negative_index_of_a_list_behind_a_name_counts_from_the_end(sql):
    assert "TRY_ELEMENT_AT(" in spark(sql)


@pytest.mark.parametrize(
    "sql,value",
    [
        ("CAST(rint(extract(second from ts)) AS INT)", 60),
        ("CAST(rint(nullif(date_part('second', ts), 0)) AS BIGINT)", 60),
        ("sum(CAST(rint(extract(second from ts)) AS DOUBLE))", 60),
    ],
)
def test_rint_rounds_the_fraction_of_seconds(sql, value):
    assert duckdb.sql(duck(f"SELECT {sql} FROM {SECONDS}")).fetchall() == [(value,)]


def test_integer_cast_beside_round_even_of_a_double_rounds_half_to_even():
    written = spark("SELECT CAST(greatest(round_even(CAST(a AS DOUBLE), 0), 0.5) AS INT) FROM t")
    assert "CAST(RINT(GREATEST(" in written


@pytest.mark.parametrize(
    "seconds",
    [
        "if(true, extract(second from ts), 0)",
        "nvl2(ts, extract(second from ts), 0)",
        "decode(1, 1, extract(second from ts), 0)",
    ],
)
def test_seconds_in_a_tree_the_generator_builds_are_whole(seconds):
    # an integer division of the fraction would keep it
    out = duck(f"SELECT {seconds} DIV 10 FROM {SECONDS}")
    assert duckdb.sql(out).fetchall() == [(5,)]


@pytest.mark.parametrize(
    "seconds",
    [
        "if(true, extract(second from ts), 0)",
        "nvl2(ts, extract(second from ts), 0)",
        "decode(1, 1, extract(second from ts), 0)",
    ],
)
def test_seconds_in_a_tree_the_generator_builds_keep_the_fraction(seconds):
    out = duck(f"SELECT {seconds} FROM {SECONDS}")
    assert float(duckdb.sql(out).fetchall()[0][0]) == 59.999


def test_seconds_of_try_divide_are_whole():
    assert "MICROSECOND" not in duck("SELECT try_divide(extract(second from ts), 1) DIV 10 FROM t")


@pytest.mark.parametrize(
    "sql",
    [
        "CAST(b + ROUND(2.5) AS INT)",
        "CAST(b + FLOOR(2.5) AS INT)",
        "CAST(b + CEIL(n / 2) AS INT)",
        "CAST(b * FLOOR(n) AS INT)",
        "CAST(b + FLOOR(7) AS INT)",
    ],
)
def test_integer_cast_is_not_changed_only_on_the_way_back(sql):
    there = duck(f"SELECT {sql} FROM t")
    assert there.count("TRUNC(") == 0
    back = spark(there)
    assert "RINT(" not in back and back.count("ROUND(") == sql.count("ROUND(")


@pytest.mark.parametrize("sql", ["CAST(TRUNC(x) AS INT)", "CAST(TRUNC(x + y) AS BIGINT)"])
def test_trunc_of_an_unknown_fraction_survives_the_round_trip(sql):
    there = spark(f"SELECT {sql} FROM t")
    assert "BIGINT" in duck(there)


@pytest.mark.parametrize(
    "sql,value",
    [
        ("CAST(rint(2.5) AS STRING)", "2.0"),
        ("CAST(rint(7) AS STRING)", "7.0"),
        ("CAST(rint(CAST(2.5 AS DECIMAL(3, 1))) AS STRING)", "2.0"),
    ],
)
def test_rint_is_a_double(sql, value):
    there = duck(f"SELECT {sql}")
    assert duckdb.sql(there).fetchall() == [(value,)]
    assert duck(spark(there)) == there


@pytest.mark.parametrize(
    "sql",
    ["CAST(IF(TRUE, 0.5, -1.7 // 2) AS INT)", "CAST(7.5 // 1 AS INT)", "CAST(a // 2.5 AS INT)"],
)
def test_integer_division_of_fractions_is_a_double(sql):
    assert "CAST(RINT(" in spark(f"SELECT {sql} FROM t")


@pytest.mark.parametrize(
    "sql",
    [
        "CAST(a + b AS INT)",
        "CAST(a * 2 - -b AS BIGINT)",
        "CAST((a % 3) + 'x' AS INT)",
        "CAST(a / b AS INT)",
        "CAST(a + 1.5 AS INT)",
        "CAST(a + 1e2 AS INT)",
        "CAST(COALESCE(a, 0.5) AS INT)",
    ],
)
def test_integer_cast_is_the_same_however_it_is_written(sql):
    # pretty printing takes the longer way
    for read, write in (("duckdb", "databricks"), ("databricks", "duckdb")):
        short = ferrosql.transpile(f"SELECT {sql} FROM t", read=read, write=write)[0]
        pretty = ferrosql.transpile(f"SELECT {sql} FROM t", read=read, write=write, pretty=True)[0]
        assert "".join(pretty.split()) == "".join(short.split())


@pytest.mark.parametrize(
    "value",
    [
        "months_between(DATE '2024-03-30', d)",
        "try_divide(a, b)",
        "ceil(a, 2)",
        "to_double(a)",
        "corr(a, b)",
    ],
)
def test_integer_cast_of_a_function_which_gives_a_fraction(value):
    # DuckDB's spelling of these shows the fraction, which the way back reads
    there = duck(f"SELECT CAST({value} AS INT) FROM t")
    assert there.startswith("SELECT CAST(TRUNC(")
    assert "RINT(" not in spark(there)


@pytest.mark.parametrize("value", ["corr(a, b)", "covar_pop(a, b)", "regr_slope(a, b)"])
def test_integer_cast_of_duckdb_statistics_rounds(value):
    assert spark(f"SELECT CAST({value} AS INT) FROM t").startswith("SELECT CAST(RINT(")
