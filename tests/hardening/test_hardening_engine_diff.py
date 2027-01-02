"""Multi-engine differential execution tests (DuckDB + SQLite, plus optional PostgreSQL via PG_DSN)."""

from __future__ import annotations

import math
import os
import sqlite3
from typing import Any

import duckdb
import pytest

import ferrosql
from ferrosql.optimizer import optimize

SCHEMA: dict[str, dict[str, str]] = {
    "customers": {"id": "INT", "name": "VARCHAR", "region": "VARCHAR", "tier": "INT"},
    "orders": {"id": "INT", "customer_id": "INT", "amount": "DOUBLE", "status": "VARCHAR"},
    "empty_tbl": {"id": "INT", "val": "INT"},
}

DDL_AND_DATA: tuple[str, ...] = (
    "CREATE TABLE customers (id INT, name VARCHAR(50), region VARCHAR(20), tier INT)",
    "CREATE TABLE orders (id INT, customer_id INT, amount DOUBLE PRECISION, status VARCHAR(20))",
    "CREATE TABLE empty_tbl (id INT, val INT)",
    "INSERT INTO customers VALUES (1, 'Alice', 'north', 1), (2, 'Bob', 'south', 2), (3, 'Carol', 'north', NULL), (4, 'Dave', 'west', 1)",
    "INSERT INTO orders VALUES (10, 1, 100.5, 'paid'), (11, 1, 20.0, 'refund'), (12, 2, 50.0, 'paid'), (13, 3, NULL, 'paid'), (14, 2, -5.0, 'adjust')",
)

SQLITE_DDL_AND_DATA: tuple[str, ...] = tuple(
    stmt.replace("DOUBLE PRECISION", "REAL") for stmt in DDL_AND_DATA
)

# Queries whose semantics match across DuckDB, SQLite, and PostgreSQL.
CROSS_ENGINE_QUERIES: tuple[str, ...] = (
    "SELECT id, name FROM customers WHERE tier = 1 ORDER BY id",
    "SELECT id, name FROM customers WHERE tier IS NULL ORDER BY id",
    "SELECT id, COALESCE(tier, -1) AS t FROM customers ORDER BY id",
    "SELECT id, NULLIF(tier, 1) AS t FROM customers ORDER BY id",
    "SELECT c.id, COUNT(o.id) AS cnt FROM customers c LEFT JOIN orders o ON c.id = o.customer_id GROUP BY c.id ORDER BY c.id",
    "SELECT status, COUNT(*) AS cnt, SUM(COALESCE(amount, 0)) AS total FROM orders GROUP BY status ORDER BY status",
    "SELECT id, CASE WHEN amount > 50 THEN 'high' WHEN amount > 0 THEN 'low' ELSE 'other' END AS bucket FROM orders ORDER BY id",
    "WITH paid AS (SELECT customer_id, amount FROM orders WHERE status = 'paid') SELECT c.name, COUNT(p.amount) AS paid_cnt FROM customers c LEFT JOIN paid p ON c.id = p.customer_id GROUP BY c.name ORDER BY c.name",
    "SELECT id FROM customers WHERE id IN (SELECT customer_id FROM orders WHERE status = 'paid') ORDER BY id",
    "SELECT id FROM customers c WHERE EXISTS (SELECT 1 FROM orders o WHERE o.customer_id = c.id AND o.amount > 0) ORDER BY id",
    "SELECT id FROM customers WHERE tier = 1 UNION ALL SELECT id FROM customers WHERE region = 'south' ORDER BY id",
    "SELECT id FROM customers WHERE tier = 1 UNION SELECT id FROM customers WHERE region = 'north' ORDER BY id",
    "SELECT id FROM customers WHERE region = 'north' INTERSECT SELECT id FROM customers WHERE tier = 1 ORDER BY id",
    "SELECT id FROM customers WHERE region = 'north' EXCEPT SELECT id FROM customers WHERE tier = 1 ORDER BY id",
    "SELECT id, ROW_NUMBER() OVER (PARTITION BY status ORDER BY id) AS rn FROM orders ORDER BY id",
    "SELECT id, SUM(COALESCE(amount, 0)) OVER (ORDER BY id) AS running FROM orders ORDER BY id",
    "SELECT id, LAG(status) OVER (ORDER BY id) AS prev_status FROM orders ORDER BY id",
    "SELECT c.region, MAX(o.amount) AS max_amt FROM customers c INNER JOIN orders o ON c.id = o.customer_id GROUP BY c.region HAVING COUNT(*) >= 1 ORDER BY c.region",
    "SELECT COUNT(*) AS cnt FROM empty_tbl",
    "SELECT SUM(val) AS total FROM empty_tbl",
)


def _norm(val: Any) -> Any:
    if isinstance(val, float):
        if math.isnan(val):
            return ("nan",)
        return round(val, 9)
    return val


def _norm_rows(rows: list[tuple[Any, ...]]) -> list[tuple[Any, ...]]:
    return [tuple(_norm(v) for v in row) for row in rows]


def _setup_duckdb() -> duckdb.DuckDBPyConnection:
    con = duckdb.connect(":memory:")
    for stmt in DDL_AND_DATA:
        con.execute(stmt)
    return con


def _setup_sqlite() -> sqlite3.Connection:
    con = sqlite3.connect(":memory:")
    for stmt in SQLITE_DDL_AND_DATA:
        con.execute(stmt)
    return con


def _run_duck(con: duckdb.DuckDBPyConnection, sql: str) -> list[tuple[Any, ...]]:
    return _norm_rows(con.execute(sql).fetchall())


def _run_sqlite(con: sqlite3.Connection, sql: str) -> list[tuple[Any, ...]]:
    return _norm_rows(con.execute(sql).fetchall())


@pytest.mark.parametrize("sql", CROSS_ENGINE_QUERIES)
def test_duckdb_and_sqlite_transpile_and_optimize_equivalence(sql: str) -> None:
    duck = _setup_duckdb()
    sq = _setup_sqlite()
    try:
        duck_rows = _run_duck(duck, sql)
        sq_rows = _run_sqlite(sq, sql)
        assert duck_rows == sq_rows, f"baseline mismatch for {sql}: duck={duck_rows} sqlite={sq_rows}"

        # Transpile across dialect pairs and assert identical rows.
        duck_to_sq = ferrosql.transpile(sql, read="duckdb", write="sqlite")[0]
        sq_to_duck = ferrosql.transpile(sql, read="sqlite", write="duckdb")[0]
        pg_to_duck = ferrosql.transpile(sql, read="postgres", write="duckdb")[0]
        pg_to_sq = ferrosql.transpile(sql, read="postgres", write="sqlite")[0]
        dbx_to_duck = ferrosql.transpile(sql, read="databricks", write="duckdb")[0]
        dbx_to_sq = ferrosql.transpile(sql, read="databricks", write="sqlite")[0]

        assert _run_sqlite(sq, duck_to_sq) == duck_rows, f"duckdb->sqlite: {duck_to_sq}"
        assert _run_duck(duck, sq_to_duck) == duck_rows, f"sqlite->duckdb: {sq_to_duck}"
        assert _run_duck(duck, pg_to_duck) == duck_rows, f"postgres->duckdb: {pg_to_duck}"
        assert _run_sqlite(sq, pg_to_sq) == duck_rows, f"postgres->sqlite: {pg_to_sq}"
        assert _run_duck(duck, dbx_to_duck) == duck_rows, f"databricks->duckdb: {dbx_to_duck}"
        assert _run_sqlite(sq, dbx_to_sq) == duck_rows, f"databricks->sqlite: {dbx_to_sq}"

        # Optimizer row equivalence on both DuckDB and SQLite.
        opt_duck = optimize(ferrosql.parse_one(sql, read="duckdb"), schema=SCHEMA, dialect="duckdb").sql("duckdb")
        opt_sq = optimize(ferrosql.parse_one(sql, read="sqlite"), schema=SCHEMA, dialect="sqlite").sql("sqlite")
        assert _run_duck(duck, opt_duck) == duck_rows, f"optimize(duckdb): {opt_duck}"
        assert _run_sqlite(sq, opt_sq) == duck_rows, f"optimize(sqlite): {opt_sq}"
    finally:
        duck.close()
        sq.close()


def _pg_dsn() -> str | None:
    return os.environ.get("PG_DSN") or None


@pytest.mark.skipif(_pg_dsn() is None, reason="PG_DSN not set")
@pytest.mark.parametrize("sql", CROSS_ENGINE_QUERIES)
def test_postgres_duckdb_sqlite_differential(sql: str) -> None:
    import psycopg  # type: ignore[import-not-found]

    dsn = _pg_dsn()
    assert dsn is not None
    duck = _setup_duckdb()
    pg = psycopg.connect(dsn, autocommit=True)
    try:
        with pg.cursor() as cur:
            for tbl in ("orders", "customers", "empty_tbl"):
                cur.execute(f"DROP TABLE IF EXISTS {tbl}")
            for stmt in DDL_AND_DATA:
                cur.execute(stmt)

            cur.execute(sql)
            pg_rows = _norm_rows(cur.fetchall())
            duck_rows = _run_duck(duck, sql)
            assert pg_rows == duck_rows, f"baseline pg vs duck mismatch for {sql}"

            # 1. optimize(q, dialect="postgres") on real Postgres.
            opt_pg = optimize(ferrosql.parse_one(sql, read="postgres"), schema=SCHEMA, dialect="postgres").sql(
                "postgres"
            )
            cur.execute(opt_pg)
            assert _norm_rows(cur.fetchall()) == pg_rows, f"optimize(postgres): {opt_pg}"

            # 2. postgres -> duckdb on real DuckDB.
            pg_to_duck = ferrosql.transpile(sql, read="postgres", write="duckdb")[0]
            assert _run_duck(duck, pg_to_duck) == pg_rows, f"postgres->duckdb: {pg_to_duck}"

            # 3. duckdb -> postgres on real Postgres.
            duck_to_pg = ferrosql.transpile(sql, read="duckdb", write="postgres")[0]
            cur.execute(duck_to_pg)
            assert _norm_rows(cur.fetchall()) == pg_rows, f"duckdb->postgres: {duck_to_pg}"

            # 4. databricks -> postgres vs databricks -> duckdb.
            dbx_to_pg = ferrosql.transpile(sql, read="databricks", write="postgres")[0]
            dbx_to_duck = ferrosql.transpile(sql, read="databricks", write="duckdb")[0]
            cur.execute(dbx_to_pg)
            assert _norm_rows(cur.fetchall()) == _run_duck(duck, dbx_to_duck), (
                f"databricks->pg ({dbx_to_pg}) vs databricks->duck ({dbx_to_duck})"
            )
    finally:
        pg.close()
        duck.close()
