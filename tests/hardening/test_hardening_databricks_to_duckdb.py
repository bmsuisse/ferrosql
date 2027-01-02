"""Live DuckDB 2.0.1 verification for Databricks -> DuckDB transpilation fixes (#43–#46)."""

from __future__ import annotations

import datetime
from decimal import Decimal

import pytest

import ferrosql
from ferrosql.errors import UnsupportedError

duckdb = pytest.importorskip("duckdb")


def _run_dbx(sql: str, *, tz: str = "Europe/Zurich") -> list[tuple]:
    transpiled = ferrosql.transpile(sql, read="databricks", write="duckdb")[0]
    con = duckdb.connect(":memory:")
    try:
        con.execute(f"SET TimeZone='{tz}'")
        return con.execute(transpiled).fetchall()
    finally:
        con.close()


def test_issue_46_broken_sql_fixes() -> None:
    assert _run_dbx("SELECT MAP_CONTAINS_KEY(MAP('a', 1), 'a'), MAP_CONTAINS_KEY(MAP('a', 1), 'b')") == [(True, False)]
    assert _run_dbx("SELECT UNIX_TIMESTAMP(TIMESTAMP '2025-03-15 12:00:00')") == [(1742036400.0,)]
    assert _run_dbx("SELECT REPLACE('abc-def', '-')") == [("abcdef",)]
    assert _run_dbx("SELECT SPLIT('a,b,c', ',', 0), SPLIT('a,b,c', ',', -1)") == [(["a", "b", "c"], ["a", "b", "c"])]
    assert _run_dbx("SELECT SIZE(MAP('a', 1, 'b', 2))") == [(2,)]
    assert _run_dbx("SELECT SIZE(MAP_FILTER(MAP('a', 1, 'b', 2), (k, v) -> v > 1))") == [(1,)]

    for unsupported in (
        "SELECT TRY_ADD(1, 2)",
        "SELECT TRY_MULTIPLY(2, 3)",
        "SELECT TRY_SUBTRACT(5, 2)",
        "SELECT SPLIT('a,b,c', ',', 2)",
        "SELECT FROM_JSON('{\"a\":1}', 'STRUCT<a: INT>')",
    ):
        with pytest.raises(UnsupportedError):
            ferrosql.transpile(unsupported, read="databricks", write="duckdb", unsupported_level="raise")

    # DuckDB native FROM_JSON with a JSON schema keeps working without warning.
    assert ferrosql.transpile(
        "SELECT FROM_JSON('{\"a\":1}', '{\"a\":\"BIGINT\"}')",
        read="duckdb",
        write="duckdb",
        unsupported_level="raise",
    ) == ["SELECT FROM_JSON('{\"a\":1}', '{\"a\":\"BIGINT\"}')"]


def test_issue_45_silent_wrong_results_fixes() -> None:
    assert _run_dbx("SELECT CAST(FROM_UTC_TIMESTAMP(TIMESTAMP '2025-03-15 12:00:00', 'Europe/Zurich') AS STRING)") == [
        ("2025-03-15 13:00:00",)
    ]
    assert _run_dbx("SELECT CAST(TO_UTC_TIMESTAMP(TIMESTAMP '2025-03-15 13:00:00', 'Europe/Zurich') AS STRING)") == [
        ("2025-03-15 12:00:00",)
    ]
    assert _run_dbx("SELECT DATE_FORMAT(DATE '2025-03-15', 'u'), DATE_FORMAT(DATE '2025-03-17', 'u')") == [("6", "1")]
    assert _run_dbx("SELECT DATE_FORMAT(DATE '2025-03-15', 'yyyy-MM-dd u')") == [("2025-03-15 6",)]
    assert _run_dbx("SELECT DATE_FORMAT(DATE '2025-03-15', \"yyyy 'u' u\")") == [("2025 u 6",)]
    assert _run_dbx("SELECT DATE_FORMAT(DATE '2025-03-15', \"yyyy-MM-dd'T'HH:mm:ss\")") == [("2025-03-15T00:00:00",)]
    assert _run_dbx(
        "SELECT ARRAY_POSITION(ARRAY('a', 'b'), 'z'), "
        "ARRAY_POSITION(ARRAY('a', 'b'), 'b'), "
        "ARRAY_POSITION(ARRAY('a', 'b'), NULL)"
    ) == [(0, 2, None)]


def test_issue_43_translated_functions() -> None:
    assert _run_dbx("SELECT GET(ARRAY(10, 20, 30), 0), GET(ARRAY(10, 20, 30), -1), GET(ARRAY(10, 20, 30), 5)") == [
        (10, None, None)
    ]
    assert _run_dbx("SELECT TRY_TO_DATE('20250315', 'yyyyMMdd'), TRY_TO_DATE('bad', 'yyyyMMdd'), TRY_TO_DATE('2025-03-15')") == [
        (datetime.date(2025, 3, 15), None, datetime.date(2025, 3, 15))
    ]
    assert _run_dbx(
        "SELECT TRY_TO_TIMESTAMP('2025-03-15 14:30:00', 'yyyy-MM-dd HH:mm:ss'), "
        "TRY_TO_TIMESTAMP('bad', 'yyyy-MM-dd HH:mm:ss'), "
        "TRY_TO_TIMESTAMP('2025-03-15 14:30:00')"
    ) == [(datetime.datetime(2025, 3, 15, 14, 30), None, datetime.datetime(2025, 3, 15, 14, 30))]

    assert _run_dbx("SELECT ARRAY_UNION(ARRAY(1, 2), ARRAY(2, 3))") == [([1, 2, 3],)]
    assert _run_dbx("SELECT ARRAY_UNION(ARRAY(1, 2, 3), ARRAY(1, 3, 5))") == [([1, 2, 3, 5],)]
    assert _run_dbx("SELECT ARRAY_UNION(ARRAY(1, NULL, 2), ARRAY(NULL, 3, 1))") == [([1, None, 2, 3],)]
    assert _run_dbx("SELECT ARRAY_UNION(ARRAY(), ARRAY(2, 1))") == [([2, 1],)]
    assert _run_dbx("SELECT ARRAY_UNION(ARRAY(1, 2), CAST(NULL AS ARRAY<INT>))") == [(None,)]
    assert _run_dbx(
        "SELECT ARRAYS_OVERLAP(ARRAY(1, 2), ARRAY(2, 3)), "
        "ARRAYS_OVERLAP(ARRAY(1, 2), ARRAY(3, 4)), "
        "ARRAYS_OVERLAP(ARRAY(1, 2, NULL, 3), ARRAY(NULL, 4, 5)), "
        "ARRAYS_OVERLAP(ARRAY(1, 2, NULL), ARRAY(2, NULL)), "
        "ARRAYS_OVERLAP(ARRAY(), ARRAY(NULL)), "
        "ARRAYS_OVERLAP(ARRAY(NULL), ARRAY(NULL))"
    ) == [(True, False, None, True, False, None)]
    assert _run_dbx("SELECT ARRAY_REPEAT('x', 3), ARRAY_REPEAT('x', 0), ARRAY_REPEAT('x', -1)") == [
        (["x", "x", "x"], [], [])
    ]
    assert _run_dbx(
        "SELECT FORALL(ARRAY(1, 2, 3), x -> x > 0), "
        "FORALL(ARRAY(1, -1, 3), x -> x > 0), "
        "FORALL(ARRAY(), x -> x > 0), "
        "FORALL(CAST(NULL AS ARRAY<INT>), x -> x > 0), "
        "FORALL(ARRAY(1, NULL), x -> x > 0), "
        "FORALL(ARRAY(1, -1, NULL), x -> x > 0)"
    ) == [(True, False, True, None, None, False)]
    assert _run_dbx("SELECT ZIP_WITH(ARRAY(1, 2), ARRAY(3, 4), (x, y) -> x + y)") == [([4, 6],)]
    assert _run_dbx("SELECT ZIP_WITH(ARRAY(1, 2), CAST(NULL AS ARRAY<INT>), (x, y) -> x + y)") == [(None,)]
    assert _run_dbx("SELECT ISNULL(NULL), ISNULL(1)") == [(True, False)]
    assert _run_dbx("SELECT NANVL(CAST('NaN' AS DOUBLE), 1.0), NANVL(2.5, 1.0), NANVL(CAST(NULL AS DOUBLE), 1.0)") == [
        (1.0, Decimal("2.5"), None)
    ]
    assert _run_dbx("SELECT ZEROIFNULL(NULL), ZEROIFNULL(7)") == [(0, 7)]
    assert _run_dbx("SELECT REGEXP('12345', '^[0-9]+'), REGEXP('abc', '^[0-9]+')") == [(True, False)]
    assert _run_dbx("SELECT REGEXP_SUBSTR('abc123def', '[0-9]+'), REGEXP_SUBSTR('abcdef', '[0-9]+')") == [("123", None)]
    for tz in ("Europe/Zurich", "UTC"):
        ts_sec = _run_dbx("SELECT TIMESTAMP_SECONDS(1700000000)", tz=tz)[0][0]
        ts_ms = _run_dbx("SELECT TIMESTAMP_MILLIS(1700000000000)", tz=tz)[0][0]
        ts_us = _run_dbx("SELECT TIMESTAMP_MICROS(1700000000000000)", tz=tz)[0][0]
        assert ts_sec == ts_ms == ts_us
        assert ts_sec.timestamp() == 1700000000.0
    assert _run_dbx("SELECT TRY_PARSE_JSON('{\"a\":1}'), TRY_PARSE_JSON('not json')") == [('{"a":1}', None)]
    assert _run_dbx("SELECT MAP_FILTER(MAP('a', 1, 'b', 2), (k, v) -> v > 1)") == [({"b": 2},)]
    assert _run_dbx("SELECT TRANSFORM_KEYS(MAP('a', 1, 'b', 2), (k, v) -> UPPER(k))") == [({"A": 1, "B": 2},)]
    assert _run_dbx("SELECT TRANSFORM_VALUES(MAP('a', 1, 'b', 2), (k, v) -> v * 10)") == [({"a": 10, "b": 20},)]


def test_issue_44_translations_and_unsupported_warnings() -> None:
    assert _run_dbx("SELECT PMOD(7, 3), PMOD(-7, 3), PMOD(-6, 3)") == [(1, 2, 0)]
    assert _run_dbx("SELECT POSITIVE(5), NEGATIVE(5), NEGATIVE(-3)") == [(5, -5, 3)]
    assert _run_dbx("SELECT ELT(2, 'a', 'b', 'c'), ELT(5, 'a', 'b')") == [("b", None)]
    assert _run_dbx("SELECT FIELD('b', 'a', 'b', 'c'), FIELD(NULL, 'a', 'b')") == [(2, 0)]
    assert _run_dbx(
        "SELECT SUBSTRING_INDEX('a.b.c.d', '.', 2), "
        "SUBSTRING_INDEX('a.b.c.d', '.', -2), "
        "SUBSTRING_INDEX('a.b.c.d', '.', 0), "
        "SUBSTRING_INDEX('a.b.c.d', '', 2)"
    ) == [("a.b", "c.d", "", "")]

    for fn in (
        "XXHASH64(x)",
        "VARIANT_GET(v, '$.a', 'INT')",
        "TRY_VARIANT_GET(v, '$.a', 'INT')",
        "IS_VARIANT_NULL(v)",
        "SCHEMA_OF_VARIANT(v)",
        "VARIANT_EXPLODE(v)",
        "VARIANT_EXPLODE_OUTER(v)",
        "TO_VARIANT_OBJECT(x)",
        "FORMAT_NUMBER(1234.5, 2)",
        "BROUND(2.5, 0)",
        "STR_TO_MAP('a:1,b:2', ',', ':')",
        "MONOTONICALLY_INCREASING_ID()",
        "TRY_TO_NUMBER('12', '99')",
        "SCHEMA_OF_JSON('{\"a\":1}')",
    ):
        with pytest.raises(UnsupportedError, match="not supported in DuckDB"):
            ferrosql.transpile(f"SELECT {fn}", read="databricks", write="duckdb", unsupported_level="raise")


def test_issue_54_temporal_fixes_and_types() -> None:
    # Consistent TIMESTAMPTZ types across TIMESTAMP_SECONDS / MILLIS / MICROS and DATE for DATE_FROM_UNIX_DATE.
    for expr in (
        "TIMESTAMP_SECONDS(1700000000)",
        "TIMESTAMP_MILLIS(1700000000000)",
        "TIMESTAMP_MICROS(1700000000000000)",
    ):
        assert _run_dbx(f"SELECT typeof({expr})") == [("TIMESTAMP WITH TIME ZONE",)]
    assert _run_dbx("SELECT typeof(DATE_FROM_UNIX_DATE(20162)), DATE_FROM_UNIX_DATE(20162)") == [
        ("DATE", datetime.date(2025, 3, 15))
    ]

    # TO_UNIX_TIMESTAMP default & Java format strings.
    assert _run_dbx("SELECT TO_UNIX_TIMESTAMP('2025-03-15', 'yyyy-MM-dd')") == [(1741996800.0,)]
    assert _run_dbx("SELECT TO_UNIX_TIMESTAMP('2025-03-15 12:00:00')") == [(1742040000.0,)]

    # 7-arg MAKE_TIMESTAMP, MAKE_TIMESTAMP_NTZ/LTZ, TO_TIMESTAMP_NTZ/LTZ, intervals, CURRENT_TIMEZONE.
    assert _run_dbx("SELECT MAKE_TIMESTAMP(2025, 3, 15, 12, 30, 45, 'UTC')")[0][0].timestamp() == datetime.datetime(
        2025, 3, 15, 12, 30, 45, tzinfo=datetime.timezone.utc
    ).timestamp()
    assert _run_dbx("SELECT MAKE_TIMESTAMP_NTZ(2025, 3, 15, 12, 30, 45)") == [
        (datetime.datetime(2025, 3, 15, 12, 30, 45),)
    ]
    assert _run_dbx("SELECT typeof(MAKE_TIMESTAMP_LTZ(2025, 3, 15, 12, 30, 45))") == [("TIMESTAMP WITH TIME ZONE",)]
    assert _run_dbx("SELECT TO_TIMESTAMP_NTZ('2025-03-15T12:30:45', \"yyyy-MM-dd'T'HH:mm:ss\")") == [
        (datetime.datetime(2025, 3, 15, 12, 30, 45),)
    ]
    assert _run_dbx("SELECT typeof(TO_TIMESTAMP_LTZ('2025-03-15 12:30:45'))") == [("TIMESTAMP WITH TIME ZONE",)]
    assert _run_dbx("SELECT MAKE_DT_INTERVAL(1, 2, 3, 4)") == [(datetime.timedelta(days=1, hours=2, minutes=3, seconds=4),)]
    assert _run_dbx("SELECT MAKE_YM_INTERVAL(1, 2)") == [(datetime.timedelta(days=420),)]
    assert _run_dbx("SELECT CURRENT_TIMEZONE()", tz="Europe/Zurich") == [("Europe/Zurich",)]
    assert _run_dbx("SELECT TIME_TRUNC('HOUR', TIME '12:34:56')") == [(datetime.time(12, 0),)]

    # 3-arg DATEDIFF whole units (no date truncation on Spark/Databricks), SQL_TSI_*, TIMEDIFF.
    assert _run_dbx("SELECT DATEDIFF('2009-07-31', '2009-07-30')") == [(1,)]
    assert _run_dbx("SELECT DATEDIFF('2009-07-30', '2009-07-31')") == [(-1,)]
    assert _run_dbx("SELECT DATEDIFF(WEEK, '2020-01-01', '2020-12-31')") == [(52,)]
    assert _run_dbx("SELECT TIMEDIFF(HOUR, '2025-03-15 10:00:00', '2025-03-15 15:00:00')") == [(5,)]
    assert _run_dbx("SELECT DATEDIFF(MONTH, DATE '2025-01-31', DATE '2025-02-01')") == [(0,)]
    assert _run_dbx("SELECT DATEDIFF(HOUR, TIMESTAMP '2025-03-15 23:30:00', TIMESTAMP '2025-03-16 00:10:00')") == [(0,)]
    assert _run_dbx("SELECT TIMESTAMPDIFF(SQL_TSI_DAY, DATE '2025-03-15', DATE '2025-03-20')") == [(5,)]
    assert _run_dbx("SELECT TIMEDIFF(HOUR, TIMESTAMP '2025-03-15 10:00:00', TIMESTAMP '2025-03-15 13:30:00')") == [(3,)]

    # Spark 3-arg DATEDIFF must not truncate timestamps to DATE.
    for spark_sql, expected in (
        ("SELECT DATEDIFF(HOUR, TIMESTAMP '2025-03-15 10:00:00', TIMESTAMP '2025-03-15 15:00:00')", [(5,)]),
        ("SELECT DATEDIFF(week, '2020-01-01', '2020-12-31')", [(52,)]),
        ("SELECT DATEDIFF(HOUR, '2025-03-15 10:00:00', '2025-03-15 15:00:00')", [(5,)]),
    ):
        spark_diff = ferrosql.transpile(spark_sql, read="spark", write="duckdb")[0]
        con = duckdb.connect(":memory:")
        try:
            assert con.execute(spark_diff).fetchall() == expected
        finally:
            con.close()

    # No spurious time-window warning on DATE_PART / DATEPART / WEEKDAY; YEAROFWEEK and QTR work.
    for sql, expected in (
        ("SELECT DATE_PART('YEAR', DATE '2025-03-15')", [(2025,)]),
        ("SELECT DATEPART('DOW', DATE '2025-03-15')", [(7,)]),
        ("SELECT WEEKDAY(DATE '2025-03-15')", [(5,)]),
        ("SELECT DATE_PART('YEAROFWEEK', DATE '2024-12-30')", [(2025,)]),
        ("SELECT DATE_PART('QTR', DATE '2025-03-15')", [(1,)]),
    ):
        out = ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level="raise")[0]
        con = duckdb.connect(":memory:")
        try:
            assert con.execute(out).fetchall() == expected
        finally:
            con.close()

    # Timezone offset normalization, 2-arg CONVERT_TIMEZONE, DAYNAME/MONTHNAME, ADD_MONTHS, UNIX_SECONDS, NEXT_DAY, TIME_BUCKET, Java formats.
    assert _run_dbx("SELECT CAST(FROM_UTC_TIMESTAMP(TIMESTAMP '2025-03-15 12:00:00', '+02:00') AS STRING)") == [
        ("2025-03-15 14:00:00",)
    ]
    assert _run_dbx("SELECT CAST(FROM_UTC_TIMESTAMP(TIMESTAMP '2025-03-15 12:00:00', 'Z') AS STRING)") == [
        ("2025-03-15 12:00:00",)
    ]
    assert _run_dbx("SELECT CONVERT_TIMEZONE('America/New_York', TIMESTAMP_NTZ '2025-03-15 12:00:00')") == [
        (datetime.datetime(2025, 3, 15, 7, 0),)
    ]
    assert _run_dbx("SELECT DAYNAME(DATE '2025-03-15'), MONTHNAME(DATE '2025-03-15')") == [("Sat", "Mar")]
    assert _run_dbx("SELECT typeof(ADD_MONTHS(DATE '2025-02-28', 1)), ADD_MONTHS(DATE '2025-02-28', 1)") == [
        ("DATE", datetime.date(2025, 3, 31))
    ]
    assert _run_dbx("SELECT typeof(ADD_MONTHS(TIMESTAMP '2025-01-31 12:34:56', 1)), ADD_MONTHS(TIMESTAMP '2025-01-31 12:34:56', 1)") == [
        ("DATE", datetime.date(2025, 2, 28))
    ]
    assert _run_dbx("SELECT UNIX_SECONDS(TIMESTAMP '2023-11-14 22:13:20.9+00'), UNIX_SECONDS(TIMESTAMP '1969-12-31 23:59:59.5+00')") == [
        (1700000000, -1)
    ]
    assert _run_dbx("SELECT NEXT_DAY(DATE '2025-03-15', 'M'), NEXT_DAY(DATE '2025-03-15', 'invalid')") == [(None, None)]
    assert _run_dbx("SELECT TRY_TO_DATE('2025-03-15', 'uuuu-MM-dd'), TRY_TO_DATE('2025-005', 'yyyy-DDD')") == [
        (datetime.date(2025, 3, 15), datetime.date(2025, 1, 5))
    ]
    assert _run_dbx("SELECT DATE_FORMAT(DATE '2025-01-05', 'DDD'), FROM_UNIXTIME(1700000000, 'yyyy-MM-dd u')") == [
        ("005", "2023-11-14 2")
    ]
    assert _run_dbx("SELECT TIME_BUCKET(INTERVAL '10' DAY, TIMESTAMP '2025-03-15 12:00:00')")[0][
        0
    ].astimezone(datetime.timezone.utc) == datetime.datetime(2025, 3, 13, 0, 0, tzinfo=datetime.timezone.utc)
    assert _run_dbx("SELECT TIME_BUCKET(INTERVAL '10' DAY, TIMESTAMP_NTZ '2025-03-15 12:00:00')") == [
        (datetime.datetime(2025, 3, 13, 0, 0),)
    ]

    for fn in (
        "TRY_MAKE_TIMESTAMP(2025, 3, 15, 12, 0, 0)",
        "TRY_MAKE_TIMESTAMP_NTZ(2025, 3, 15, 12, 0, 0)",
        "TRY_MAKE_TIMESTAMP_LTZ(2025, 3, 15, 12, 0, 0)",
        "TRY_MAKE_INTERVAL(1, 2)",
        "WINDOW_TIME(w)",
    ):
        with pytest.raises(UnsupportedError, match="not supported in DuckDB"):
            ferrosql.transpile(f"SELECT {fn}", read="databricks", write="duckdb", unsupported_level="raise")


def test_identifier_brace_param_in_databricks_ddl() -> None:
    # Issue #60: Spark/Databricks IDENTIFIER({param}) alongside IDENTIFIER(:param).
    for sql in (
        "CREATE TABLE IF NOT EXISTS IDENTIFIER({tbl}) (id STRING)",
        "CREATE OR REPLACE TABLE IDENTIFIER({tbl}) AS SELECT 1",
        "SELECT * FROM IDENTIFIER({tbl})",
        "CREATE TABLE IF NOT EXISTS IDENTIFIER(:tbl) (id STRING)",
    ):
        parsed = ferrosql.parse_one(sql, read="databricks")
        assert parsed.sql("databricks") == sql
        assert ferrosql.parse_one(sql, read="spark").sql("spark") == sql


def test_lateral_view_stack_to_duckdb() -> None:
    # Issue #61: LATERAL VIEW [OUTER] STACK(n, ...) -> DuckDB VALUES lateral join.
    con = duckdb.connect(":memory:")
    try:
        con.execute("CREATE TABLE t (id INT, m_0 INT, m_1 INT); INSERT INTO t VALUES (1, 10, 20), (2, NULL, 30);")
        q1 = "SELECT t.id, s.c1, s.c2 FROM t LATERAL VIEW STACK(2, 'k1', m_0, 'k2', m_1) s AS c1, c2 ORDER BY t.id, s.c1"
        tx1 = ferrosql.transpile(q1, read="databricks", write="duckdb", unsupported_level="raise")[0]
        assert con.execute(tx1).fetchall() == [(1, "k1", 10), (1, "k2", 20), (2, "k1", None), (2, "k2", 30)]

        q2 = "SELECT t.id, s.c1, s.c2 FROM t LATERAL VIEW OUTER STACK(2, 'k1', m_0, 'k2', m_1) s AS c1, c2 ORDER BY t.id, s.c1"
        tx2 = ferrosql.transpile(q2, read="databricks", write="duckdb", unsupported_level="raise")[0]
        assert "LEFT JOIN LATERAL" in tx2
        assert con.execute(tx2).fetchall() == [(1, "k1", 10), (1, "k2", 20), (2, "k1", None), (2, "k2", 30)]

        q3 = "SELECT t.id, s.col0, s.col1 FROM t LATERAL VIEW STACK(2, 'k1', m_0, 'k2') s ORDER BY t.id, s.col0"
        tx3 = ferrosql.transpile(q3, read="databricks", write="duckdb", unsupported_level="raise")[0]
        assert con.execute(tx3).fetchall() == [(1, "k1", 10), (1, "k2", None), (2, "k1", None), (2, "k2", None)]
    finally:
        con.close()

    with pytest.raises(UnsupportedError, match="STACK"):
        ferrosql.transpile(
            "SELECT * FROM t LATERAL VIEW STACK(n, 'k1', m_0) s AS c1, c2",
            read="databricks",
            write="duckdb",
            unsupported_level="raise",
        )


def test_count_if_databricks_to_duckdb_zero_on_all_null_or_empty() -> None:
    # Issue #62: Databricks COUNT_IF returns 0 on all-NULL / empty input in DuckDB.
    con = duckdb.connect(":memory:")
    try:
        cases = (
            ("SELECT COUNT_IF(x > 0) FROM (VALUES (NULL::INT)) v(x)", [(0,)]),
            ("SELECT COUNT_IF(x > 0) FROM (SELECT 1::INT AS x WHERE FALSE) v", [(0,)]),
            ("SELECT COUNT_IF(x > 0) FROM (VALUES (1), (2), (-1), (NULL::INT)) v(x)", [(2,)]),
            (
                "SELECT COUNT_IF(x > 0) FILTER (WHERE y = 1) FROM (VALUES (1, 1), (2, 0), (NULL::INT, 1)) v(x, y)",
                [(1,)],
            ),
            (
                "SELECT g, COUNT_IF(x > 0) OVER (PARTITION BY g) FROM (VALUES ('a', NULL::INT), ('b', 1)) v(g, x) ORDER BY g",
                [("a", 0), ("b", 1)],
            ),
        )
        for sql, expected in cases:
            tx = ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level="raise")[0]
            assert "COUNT(*) FILTER" in tx, tx
            assert con.execute(tx).fetchall() == expected, f"{sql} -> {tx}"
    finally:
        con.close()

    # Snowflake and DuckDB native COUNT_IF remain unchanged.
    assert ferrosql.transpile("SELECT COUNT_IF(b > 0) FROM t", read="snowflake", write="duckdb") == [
        "SELECT COUNT_IF((b > 0) IS TRUE) FROM t"
    ]
    assert ferrosql.transpile("SELECT COUNT_IF(x) FROM t", read="duckdb", write="duckdb") == [
        "SELECT COUNT_IF(x) FROM t"
    ]


def test_spark2_and_temporal_semantic_fixes() -> None:
    # spark2 carries FROM_SPARK metadata just like spark / databricks.
    tx_spark2 = ferrosql.transpile(
        "SELECT COUNT_IF(x > 0) FROM (VALUES (NULL::INT)) v(x)",
        read="spark2",
        write="duckdb",
        unsupported_level="raise",
    )[0]
    assert "COUNT(*) FILTER" in tx_spark2
    con = duckdb.connect(":memory:")
    try:
        assert con.execute(tx_spark2).fetchall() == [(0,)]

        # MAKE_INTERVAL kwargs preserve unit names (years => 1, days => 2).
        mk_kw = ferrosql.transpile(
            "SELECT MAKE_INTERVAL(years => 1, days => 2)",
            read="databricks",
            write="duckdb",
            unsupported_level="raise",
        )[0]
        assert mk_kw == "SELECT INTERVAL '1 year 2 day'", mk_kw
        assert con.execute(mk_kw).fetchall() == con.execute("SELECT INTERVAL '1 year 2 day'").fetchall()

        # MAKE_INTERVAL with a non-literal column expression.
        con.execute("CREATE TABLE durations (d INT); INSERT INTO durations VALUES (3), (0);")
        mk_dyn = ferrosql.transpile(
            "SELECT MAKE_INTERVAL(0, 0, 0, d) FROM durations ORDER BY d",
            read="databricks",
            write="duckdb",
            unsupported_level="raise",
        )[0]
        assert con.execute(mk_dyn).fetchall() == [
            (datetime.timedelta(days=0),),
            (datetime.timedelta(days=3),),
        ]

        # MONTHS_BETWEEN default roundOff=True (8 decimals) vs FALSE (full precision).
        mb_default = ferrosql.transpile(
            "SELECT MONTHS_BETWEEN(DATE '2025-03-31', DATE '2025-01-15')",
            read="databricks",
            write="duckdb",
            unsupported_level="raise",
        )[0]
        mb_false = ferrosql.transpile(
            "SELECT MONTHS_BETWEEN(DATE '2025-03-31', DATE '2025-01-15', FALSE)",
            read="databricks",
            write="duckdb",
            unsupported_level="raise",
        )[0]
        assert con.execute(mb_default).fetchall() == [(round(2 + 16 / 31.0, 8),)]
        assert con.execute(mb_false).fetchall() == [(2 + 16 / 31.0,)]

        # ANSI INTERVAL spans execute cleanly on DuckDB.
        for sql in (
            "SELECT INTERVAL '1-2' YEAR TO MONTH",
            "SELECT INTERVAL '-1-2' YEAR TO MONTH",
            "SELECT INTERVAL '2 05' DAY TO HOUR",
            "SELECT INTERVAL '2 05:30' DAY TO MINUTE",
            "SELECT INTERVAL '1 02:03:04' DAY TO SECOND",
            "SELECT INTERVAL '1 02:03:04.5' DAY TO SECOND",
            "SELECT INTERVAL '03:15' HOUR TO MINUTE",
            "SELECT INTERVAL '03:15:20' HOUR TO SECOND",
            "SELECT INTERVAL '12:30.25' MINUTE TO SECOND",
        ):
            tx = ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level="raise")[0]
            assert con.execute(tx).fetchall(), f"{sql} -> {tx}"
    finally:
        con.close()
