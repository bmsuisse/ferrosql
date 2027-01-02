"""First-class Apache DataFusion dialect tests and live DataFusion vs DuckDB differential checks."""

from __future__ import annotations

import datetime as dt
import math
from typing import Any

import duckdb
import pytest

import ferrosql
from ferrosql.dialects import Dialect, Dialects
from ferrosql.dialects.datafusion import DataFusion
from ferrosql.optimizer import optimize

try:
    import datafusion as df_mod  # type: ignore[import-not-found]
except ImportError:  # pragma: no cover
    df_mod = None

SCHEMA: dict[str, dict[str, str]] = {
    "customers": {"id": "INT", "name": "VARCHAR", "region": "VARCHAR", "tier": "INT"},
    "orders": {"id": "INT", "customer_id": "INT", "amount": "DOUBLE", "status": "VARCHAR"},
}

DATA_DDL: tuple[str, ...] = (
    "CREATE TABLE customers (id INT, name VARCHAR, region VARCHAR, tier INT)",
    "CREATE TABLE orders (id INT, customer_id INT, amount DOUBLE, status VARCHAR)",
    "INSERT INTO customers VALUES (1, 'Alice', 'north', 1), (2, 'Bob', 'south', 2), (3, 'Carol', 'north', NULL), (4, 'Dave', 'west', 1)",
    "INSERT INTO orders VALUES (10, 1, 100.5, 'paid'), (11, 1, 20.0, 'refund'), (12, 2, 50.0, 'paid'), (13, 3, NULL, 'paid'), (14, 2, -5.0, 'adjust')",
)


def _norm(val: Any) -> Any:
    if isinstance(val, float):
        if math.isnan(val):
            return ("nan",)
        return round(val, 6)
    if isinstance(val, list):
        return [_norm(v) for v in val]
    if isinstance(val, dict):
        return {k: _norm(v) for k, v in val.items()}
    if isinstance(val, dt.datetime) and val.tzinfo is not None:
        return val.astimezone(dt.timezone.utc).replace(tzinfo=None)
    return val


def _df_rows(ctx: Any, sql: str) -> list[tuple[Any, ...]]:
    table = ctx.sql(sql).to_pydict()
    if not table:
        return []
    cols = list(table.keys())
    n = len(table[cols[0]])
    return [tuple(_norm(table[c][i]) for c in cols) for i in range(n)]


def _duck_rows(con: duckdb.DuckDBPyConnection, sql: str) -> list[tuple[Any, ...]]:
    return [tuple(_norm(v) for v in row) for row in con.execute(sql).fetchall()]


def test_dialect_registration_and_subclassing() -> None:
    assert Dialects.DATAFUSION.value == "datafusion"
    assert Dialect.get_or_raise("datafusion") is not None
    assert issubclass(DataFusion, Dialect)

    class CustomDF(DataFusion):
        class Generator(DataFusion.Generator):
            PRETTY_PRINT = False

    sql = ferrosql.transpile("SELECT 5 # 3", read="postgres", write="datafusion")[0]
    assert sql == "SELECT 5 ^ 3"
    assert ferrosql.transpile("SELECT 5 ^ 3", read="datafusion", write="postgres")[0] == "SELECT 5 # 3"
    assert ferrosql.transpile("SELECT 5 ^ 3", read="datafusion", write=CustomDF)[0] == "SELECT 5 ^ 3"


def test_datafusion_transpile_mappings() -> None:
    # Exponentiation vs bitwise XOR
    assert ferrosql.transpile("SELECT 2 ^ 3", read="postgres", write="datafusion")[0] == "SELECT POWER(2, 3)"
    assert ferrosql.transpile("SELECT POW(2, 3)", read="duckdb", write="datafusion")[0] == "SELECT POWER(2, 3)"

    # Arrow-aligned numeric types (FLOAT is 32-bit, DOUBLE is 64-bit, TINYINT & UNSIGNED stay native)
    assert ferrosql.transpile("SELECT CAST(x AS FLOAT), CAST(y AS DOUBLE), CAST(z AS TINYINT)", read="datafusion", write="datafusion")[0] == (
        "SELECT CAST(x AS FLOAT), CAST(y AS DOUBLE), CAST(z AS TINYINT)"
    )
    assert ferrosql.transpile("SELECT CAST(x AS UTINYINT), CAST(y AS UBIGINT)", read="duckdb", write="datafusion")[0] == (
        "SELECT CAST(x AS TINYINT UNSIGNED), CAST(y AS BIGINT UNSIGNED)"
    )

    # Struct types and named struct literals (both TEXT and VARCHAR map to Utf8View in DataFusion 56)
    assert ferrosql.transpile("SELECT CAST(s AS STRUCT<a INT, b VARCHAR>)", read="duckdb", write="datafusion")[0] == (
        "SELECT CAST(s AS STRUCT<a INT, b TEXT>)"
    )
    assert ferrosql.transpile("SELECT STRUCT(1 AS a, 'x' AS b)", read="bigquery", write="datafusion")[0] == (
        "SELECT NAMED_STRUCT('a', 1, 'b', 'x')"
    )
    assert ferrosql.transpile("SELECT NAMED_STRUCT('a', 1, 'b', 'x')", read="datafusion", write="duckdb")[0] == (
        "SELECT {'a': 1, 'b': 'x'}"
    )

    # Arrays, aggregates, strings, null handling, regex, UUID
    assert ferrosql.transpile("SELECT ARRAY_CONCAT(a, b, c)", read="duckdb", write="datafusion")[0] == "SELECT ARRAY_CONCAT(a, b, c)"
    assert ferrosql.transpile("SELECT ARRAY_CONTAINS(a, 2)", read="duckdb", write="datafusion")[0] == "SELECT ARRAY_CONTAINS(a, 2)"
    assert ferrosql.transpile("SELECT ARRAY_LENGTH(a)", read="duckdb", write="datafusion")[0] == "SELECT ARRAY_LENGTH(a)"
    assert ferrosql.transpile("SELECT ARRAY_REMOVE(a, 1)", read="duckdb", write="datafusion")[0] == "SELECT ARRAY_REMOVE_ALL(a, 1)"
    assert ferrosql.transpile("SELECT MAKE_ARRAY(1, 2, 3)", read="datafusion", write="duckdb")[0] == "SELECT [1, 2, 3]"
    assert ferrosql.transpile("SELECT LIST_PREPEND(0, a)", read="datafusion", write="postgres")[0] == "SELECT ARRAY_PREPEND(0, a)"
    assert ferrosql.transpile("SELECT COUNT_IF(x > 0) FROM t", read="databricks", write="datafusion")[0] == (
        "SELECT COUNT(*) FILTER(WHERE x > 0) FROM t"
    )
    assert ferrosql.transpile("SELECT APPROX_COUNT_DISTINCT(x) FROM t", read="databricks", write="datafusion")[0] == (
        "SELECT APPROX_DISTINCT(x) FROM t"
    )
    assert ferrosql.transpile("SELECT TRY_CAST(x AS INT)", read="duckdb", write="datafusion")[0] == "SELECT TRY_CAST(x AS INT)"
    assert ferrosql.transpile("SELECT TYPEOF(x)", read="duckdb", write="datafusion")[0] == "SELECT ARROW_TYPEOF(x)"
    assert ferrosql.transpile("SELECT UUID()", read="duckdb", write="datafusion")[0] == "SELECT UUID()"
    assert ferrosql.transpile("SELECT * EXCEPT (b) FROM t", read="duckdb", write="datafusion")[0] == "SELECT * EXCEPT (b) FROM t"
    assert ferrosql.transpile("SELECT * FROM t FETCH FIRST 5 ROWS ONLY", read="postgres", write="datafusion")[0] == (
        "SELECT * FROM t LIMIT 5"
    )
    assert (
        ferrosql.transpile("SELECT a FROM t QUALIFY ROW_NUMBER() OVER (ORDER BY a) = 1", read="duckdb", write="datafusion")[0]
        == "SELECT a FROM t QUALIFY ROW_NUMBER() OVER (ORDER BY a) = 1"
    )

    # Timestamps and unix conversion
    assert ferrosql.transpile("SELECT TO_TIMESTAMP_MILLIS(ts)", read="datafusion", write="duckdb")[0] == "SELECT EPOCH_MS(ts)"
    assert ferrosql.transpile("SELECT FROM_UNIXTIME(ts)", read="datafusion", write="datafusion")[0] == "SELECT FROM_UNIXTIME(ts)"
    assert ferrosql.transpile("SELECT TO_TIMESTAMP_SECONDS(ts)", read="datafusion", write="datafusion")[0] == "SELECT FROM_UNIXTIME(ts)"
    assert ferrosql.transpile("SELECT TO_TIMESTAMP_MICROS(ts)", read="datafusion", write="datafusion")[0] == "SELECT TO_TIMESTAMP_MICROS(ts)"
    assert ferrosql.transpile("SELECT TO_TIMESTAMP_NANOS(ts)", read="datafusion", write="datafusion")[0] == "SELECT TO_TIMESTAMP_NANOS(ts)"
    assert ferrosql.transpile("SELECT TO_UNIXTIME(ts)", read="datafusion", write="datafusion")[0] == "SELECT TO_UNIXTIME(ts)"

    # DDL
    ext_ddl = "CREATE EXTERNAL TABLE ext_t (a INT, b VARCHAR) STORED AS PARQUET LOCATION '/tmp/data.parquet'"
    parsed = ferrosql.parse_one(ext_ddl, read="datafusion")
    assert "CREATE EXTERNAL TABLE ext_t" in parsed.sql("datafusion")


def _new_ctx_and_duck() -> tuple[Any, duckdb.DuckDBPyConnection]:
    assert df_mod is not None
    ctx = df_mod.SessionContext()
    duck = duckdb.connect(":memory:")
    for stmt in DATA_DDL:
        # DataFusion Python executes DDL/INSERT lazily, so collect() is required to materialize rows.
        ctx.sql(stmt).collect()
        duck.execute(stmt)
    return ctx, duck


SCALAR_DIFF_CASES: tuple[tuple[str, str], ...] = (
    ("duckdb", "SELECT XOR(5, 3) AS x"),
    ("postgres", "SELECT 5 # 3 AS x"),
    ("postgres", "SELECT 2 ^ 3 AS x"),
    ("duckdb", "SELECT TRY_CAST('42' AS INT) AS a, TRY_CAST('bad' AS INT) AS b"),
    ("duckdb", "SELECT ARRAY_LENGTH([1, 2, 3]) AS n"),
    ("duckdb", "SELECT ARRAY_CONCAT([1, 2], [3], [4, 5]) AS a"),
    ("duckdb", "SELECT ARRAY_CONTAINS([10, 20, 30], 20) AS hit, ARRAY_CONTAINS([10, 20], 99) AS miss"),
    ("duckdb", "SELECT ARRAY_POSITION([10, 20, 30], 20) AS hit, ARRAY_POSITION([10, 20], 99) AS miss"),
    ("spark", "SELECT ARRAY_REMOVE(ARRAY(1, 2, 1, 3), 1) AS a"),
    ("duckdb", "SELECT ARRAY_SORT(ARRAY_DISTINCT([1, 2, 1, 3])) AS a"),
    ("duckdb", "SELECT ARRAY_SORT([3, 1, 2]) AS a"),
    ("duckdb", "SELECT ARRAY_REVERSE([1, 2, 3]) AS a"),
    ("duckdb", "SELECT ARRAY_SLICE([10, 20, 30, 40], 2, 3) AS a"),
    ("duckdb", "SELECT ARRAY_TO_STRING([1, 2, 3], ',') AS s"),
    ("bigquery", "SELECT STRUCT(1 AS a, 'x' AS b) AS s"),
    ("databricks", "SELECT COUNT_IF(amount > 50) AS hi, COUNT_IF(amount > 9999) AS zero FROM orders"),
    ("snowflake", "SELECT IFF(1 > 0, 'yes', 'no') AS r, NVL(NULL, 7) AS n"),
    ("duckdb", "SELECT CAST(1.5 AS FLOAT) AS f, CAST(1.5 AS DOUBLE) AS d, CAST(7 AS TINYINT) AS t"),
    ("duckdb", "SELECT CAST(DATE '2024-01-10' AS DATE) - CAST(DATE '2024-01-01' AS DATE) AS d"),
    ("postgres", "SELECT id FROM customers ORDER BY id FETCH FIRST 2 ROWS ONLY"),
    ("duckdb", "SELECT id, name FROM customers QUALIFY ROW_NUMBER() OVER (ORDER BY id) <= 2"),
    ("duckdb", "SELECT * EXCLUDE (tier) FROM customers ORDER BY id"),
    ("duckdb", "SELECT DATEDIFF('day', DATE '2024-01-01', DATE '2024-01-10') AS d"),
    ("duckdb", "SELECT DATEDIFF('week', DATE '2024-01-06', DATE '2024-01-08') AS w"),
    ("duckdb", "SELECT DATEDIFF('week', DATE '2024-01-01', DATE '2024-01-08') AS w"),
    ("duckdb", "SELECT DATEDIFF('month', DATE '2024-01-15', DATE '2024-04-01') AS m"),
    ("duckdb", "SELECT DATEDIFF('hour', TIMESTAMP '2024-01-01 00:00:00', TIMESTAMP '2024-01-02 03:00:00') AS h"),
    ("duckdb", "SELECT DATEDIFF('millisecond', TIMESTAMP '2024-01-01 00:00:00.000', TIMESTAMP '2024-01-01 00:00:01.005') AS ms"),
    ("duckdb", "SELECT DATEDIFF('microsecond', TIMESTAMP '2024-01-01 00:00:00.000000', TIMESTAMP '2024-01-01 00:00:01.000005') AS us"),
    ("duckdb", "SELECT APPROX_COUNT_DISTINCT(region) AS r FROM customers"),
    ("duckdb", "SELECT MEDIAN(amount) AS m FROM orders"),
    ("databricks", "SELECT REGEXP_LIKE('Hello', '^h', 'i') AS ci, REGEXP_LIKE('Hello', '^h') AS cs"),
)


@pytest.mark.skipif(df_mod is None, reason="datafusion package not installed")
@pytest.mark.parametrize(("read", "sql"), SCALAR_DIFF_CASES)
def test_live_datafusion_matches_duckdb(read: str, sql: str) -> None:
    ctx, duck = _new_ctx_and_duck()
    try:
        # DuckDB uses `#` for XOR only in Postgres, so execute Postgres queries via transpiled DuckDB SQL.
        duck_sql = sql if read == "duckdb" else ferrosql.transpile(sql, read=read, write="duckdb")[0]
        df_sql = ferrosql.transpile(sql, read=read, write="datafusion")[0]
        expected = _duck_rows(duck, duck_sql)
        actual = _df_rows(ctx, df_sql)
        assert actual == expected, f"{read}->datafusion mismatch\n  df_sql={df_sql}\n  duck_sql={duck_sql}"
    finally:
        duck.close()


OPTIMIZE_CASES: tuple[str, ...] = (
    "SELECT id, name FROM customers WHERE tier = 1 ORDER BY id",
    "SELECT c.id, COUNT(o.id) AS cnt FROM customers c LEFT JOIN orders o ON c.id = o.customer_id GROUP BY c.id ORDER BY c.id",
    "WITH paid AS (SELECT customer_id, amount FROM orders WHERE status = 'paid') SELECT c.name, COUNT(p.amount) AS paid_cnt FROM customers c LEFT JOIN paid p ON c.id = p.customer_id GROUP BY c.name ORDER BY c.name",
    "SELECT id FROM customers WHERE id IN (SELECT customer_id FROM orders WHERE status = 'paid') ORDER BY id",
    "SELECT id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.amount > 0) ORDER BY id",
    "SELECT id, ROW_NUMBER() OVER (PARTITION BY status ORDER BY id) AS rn FROM orders ORDER BY id",
)


@pytest.mark.skipif(df_mod is None, reason="datafusion package not installed")
@pytest.mark.parametrize("sql", OPTIMIZE_CASES)
def test_live_datafusion_optimize_equivalence(sql: str) -> None:
    ctx, duck = _new_ctx_and_duck()
    try:
        expected = _duck_rows(duck, sql)
        optimized = optimize(ferrosql.parse_one(sql, read="datafusion"), schema=SCHEMA, dialect="datafusion").sql(
            "datafusion"
        )
        assert _df_rows(ctx, sql) == expected
        assert _df_rows(ctx, optimized) == expected, f"optimize(datafusion) mismatch: {optimized}"
    finally:
        duck.close()


@pytest.mark.skipif(df_mod is None, reason="datafusion package not installed")
def test_live_datafusion_timestamps_and_uuid() -> None:
    ctx, _ = _new_ctx_and_duck()
    df_sql = ferrosql.transpile(
        "SELECT TO_TIMESTAMP_SECONDS(1700000000) AS s, TO_TIMESTAMP_MILLIS(1700000000000) AS ms, "
        "TO_TIMESTAMP_MICROS(1700000000000000) AS us, TO_TIMESTAMP_NANOS(1700000000000000000) AS ns, "
        "UUID() AS u, ARROW_TYPEOF(CAST(1.5 AS FLOAT)) AS ftype, ARROW_TYPEOF(CAST(1.5 AS DOUBLE)) AS dtype",
        read="datafusion",
        write="datafusion",
    )[0]
    row = _df_rows(ctx, df_sql)[0]
    expected_ts = dt.datetime(2023, 11, 14, 22, 13, 20)
    assert row[:4] == (expected_ts, expected_ts, expected_ts, expected_ts)
    assert isinstance(row[4], str) and len(row[4]) == 36
    assert row[5:] == ("Float32", "Float64")


@pytest.mark.skipif(df_mod is None, reason="datafusion package not installed")
def test_live_datafusion_specific_features() -> None:
    ctx, _ = _new_ctx_and_duck()
    # ARRAY_REMOVE removes only the first occurrence in DataFusion; ARRAY_REMOVE_ALL removes all matches.
    row = _df_rows(
        ctx,
        "SELECT ARRAY_REMOVE([1, 2, 1, 3], 1) AS first_only, "
        "ARRAY_REMOVE_ALL([1, 2, 1, 3], 1) AS all_removed, "
        "LIST_PREPEND(0, ARRAY[1, 2]) AS prepended, "
        "DATE_BIN(INTERVAL '15 minutes', TIMESTAMP '2024-01-01 00:17:00') AS binned, "
        "TO_CHAR(DATE '2024-01-15', '%Y-%m-%d') AS formatted, "
        "TO_TIMESTAMP(1700000000.5) AS float_ts, "
        "ARROW_TYPEOF(CAST('abc' AS BYTEA)) AS bytea_t, "
        "ARROW_TYPEOF(CAST('abc' AS BINARY)) AS bin_t, "
        "ARROW_TYPEOF(CAST(5 AS TINYINT UNSIGNED)) AS u8_t, "
        "ARROW_TYPEOF(CAST(5 AS BIGINT UNSIGNED)) AS u64_t, "
        "ARROW_TYPEOF(DATE '2024-01-10' - DATE '2024-01-01') AS diff_t, "
        "ARROW_TYPEOF(CAST(NAMED_STRUCT('a', 1, 'b', 'x') AS STRUCT<a INT, b TEXT>)) AS struct_text_t, "
        "ARROW_TYPEOF(CAST(NAMED_STRUCT('a', 1, 'b', 'x') AS STRUCT<a INT, b VARCHAR>)) AS struct_varchar_t",
    )[0]
    assert row[0] == [2, 1, 3]
    assert row[1] == [2, 3]
    assert row[2] == [0, 1, 2]
    assert row[3] == dt.datetime(2024, 1, 1, 0, 15, 0)
    assert row[4] == "2024-01-15"
    assert row[5] == dt.datetime(2023, 11, 14, 22, 13, 20, 500000)
    assert row[6:11] == ("Binary", "Binary", "UInt8", "UInt64", "Int64")
    assert row[11] == row[12] == 'Struct("a": Int32, "b": Utf8View)'

    sha_sql = ferrosql.transpile("SELECT SHA256('abc') AS h", read="datafusion", write="datafusion")[0]
    sha_val = _df_rows(ctx, sha_sql)[0][0]
    assert isinstance(sha_val, (bytes, bytearray)) and len(sha_val) == 32

    except_sql = ferrosql.transpile(
        "SELECT * EXCLUDE (tier) FROM customers ORDER BY id", read="duckdb", write="datafusion"
    )[0]
    assert "EXCEPT (tier)" in except_sql
    assert _df_rows(ctx, except_sql) == [
        (1, "Alice", "north"),
        (2, "Bob", "south"),
        (3, "Carol", "north"),
        (4, "Dave", "west"),
    ]

    ext_sql = ferrosql.transpile(
        "CREATE EXTERNAL TABLE ext_t (a INT, b VARCHAR) STORED AS PARQUET LOCATION '/tmp/data.parquet'",
        read="datafusion",
        write="datafusion",
    )[0]
    ctx.sql(ext_sql)
