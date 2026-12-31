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
    assert "''u'' %u" in ferrosql.transpile(
        "SELECT DATE_FORMAT(DATE '2025-03-15', \"yyyy 'u' u\")", read="databricks", write="duckdb"
    )[0]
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
    assert _run_dbx("SELECT TIMESTAMP_MILLIS(1700000000000)") == [(datetime.datetime(2023, 11, 14, 22, 13, 20),)]
    ts_sec = _run_dbx("SELECT TIMESTAMP_SECONDS(1700000000)")[0][0]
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
