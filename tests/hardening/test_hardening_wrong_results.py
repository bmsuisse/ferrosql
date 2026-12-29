"""Silent wrong results, most of them shared with sqlglot (`docs/fixes.md`). DuckDB decides."""

import time

import duckdb
import pytest

import ferrosql
from ferrosql.optimizer import optimize

SCHEMA = {"t": {"id": "INT", "a": "INT", "b": "INT", "d": "DOUBLE"}}


@pytest.fixture(scope="module")
def con():
    con = duckdb.connect()
    con.execute("CREATE TABLE t (id INT, a INT, b INT, d DOUBLE)")
    con.execute("INSERT INTO t VALUES (5, 1, 3, 0.1), (2, 2, 2, 1e-17), (3, 3, 1, 0.3), (NULL, NULL, 0, NULL)")
    return con


def optimized(sql, schema=SCHEMA):
    return optimize(ferrosql.parse_one(sql, "duckdb"), schema=schema, dialect="duckdb").sql("duckdb")


@pytest.mark.parametrize(
    "sql",
    [
        # constants must not move across a comparison of floats
        "SELECT * FROM t WHERE d + 0.2 = 0.3",
        "SELECT * FROM t WHERE d + 1 = 1",
        "SELECT d + 0.1 + 0.2 AS x FROM t",
        "SELECT -0.2 + CAST(0.3 AS DOUBLE) < 0.1 AS x",
        "SELECT CAST(0.1 AS DOUBLE) + CAST(0.2 AS DOUBLE) = 0.3 AS x",
        # DuckDB reads `~a + b` as `~(a + b)`
        "SELECT CASE WHEN TRUE THEN ~id END + 1 AS x FROM t",
        "SELECT (~id) * 2 AS x, IF(TRUE, ~id, 0) - 1 AS y, COALESCE(~id) + 1 AS z FROM t",
        "SELECT x + 1 AS y FROM (SELECT ~id AS x FROM t) AS s",
        "SELECT -(~id) / 2 AS x FROM t",
        # a sort key must not turn into a column position or a literal
        "SELECT a, b FROM t ORDER BY 1 + 1, a",
        "SELECT a FROM t ORDER BY CASE WHEN TRUE THEN 2 END, a",
        "SELECT * FROM (SELECT 1 = 0 AS c0, b FROM t) AS o ORDER BY c0, b LIMIT 2",
        "SELECT * FROM (SELECT a < b OR 1 = 1 AS c0, b FROM t) AS o ORDER BY c0, b LIMIT 2",
        "SELECT c0, COUNT(*) AS n FROM (SELECT CAST(2 AS INT) AS c0, b FROM t) AS o GROUP BY c0",
        "SELECT MAX(b) AS m FROM (SELECT CAST(2 AS INT) AS c0, b FROM t) AS o GROUP BY c0",
        # DuckDB's `/` of decimals is a DOUBLE, which rounds 4.5 to even
        "SELECT CAST(b - 1.5 / -0.2 AS INT) AS x FROM t",
        # table functions of unknown columns keep their names
        "SELECT * FROM range(3)",
        "SELECT * FROM generate_series(1, 3) WHERE generate_series > 1",
        "SELECT * EXCLUDE (range), range + 1 AS x FROM range(3)",
        "SELECT * FROM range(3) AS a JOIN range(3) AS b ON a.range = b.range",
        "SELECT a FROM t JOIN t AS u USING (id, a) ORDER BY a",
    ],
)
def test_optimize(con, sql):
    want, got = con.sql(sql), con.sql(optimized(sql))
    assert (got.columns, sorted(map(repr, got.fetchall()))) == (want.columns, sorted(map(repr, want.fetchall())))


def test_star_over_a_table_function_of_a_table_is_kept():
    tree = ferrosql.parse_one("SELECT * FROM f(TABLE (SELECT a FROM x) AS s)", "snowflake")
    out = optimize(tree, schema={"x": {"a": "int"}}, dialect="snowflake").sql("snowflake")
    assert out.startswith("SELECT * FROM F(TABLE")


@pytest.mark.parametrize("kind", ["int", "decimal(4, 2)"])
def test_constants_move_for_exact_types(kind):
    assert optimized("SELECT d + 0.2 = 0.3 AS x FROM t", {"t": {"d": kind}}).startswith('SELECT "t"."d" = 0.1 ')


@pytest.mark.parametrize("read", ["duckdb", "postgres", "presto"])
def test_one_based_index_of_an_unknown_column(read):
    sql = "SELECT x[1], x[3], s.y[1], x[1][2], x[-1], x[i], m['k'] FROM t"
    assert ferrosql.transpile(sql, read, "databricks")[0] == "SELECT x[0], x[2], s.y[0], x[0][1], x[-1], x[i], m['k'] FROM t"
    # pinned by sqlglot's tests
    assert ferrosql.transpile("SELECT x[1] FROM t", read, "bigquery")[0] == "SELECT x[1] FROM t"


@pytest.mark.parametrize(
    "source",
    ["(SELECT MAP {1: 'a'} AS m)", "(SELECT MAP {a: b} AS m FROM u)", "(SELECT 'abc' AS m)"],
)
def test_index_of_a_known_map_or_string_stays(source):
    assert "m[1]" in ferrosql.transpile(f"SELECT m[1] FROM {source} AS s", "duckdb", "databricks")[0]


@pytest.mark.parametrize("kind", ["MAP<INT, VARCHAR>", "VARCHAR", "JSON"])
def test_index_of_a_typed_column_stays(kind):
    tree = optimize(ferrosql.parse_one("SELECT x[1] AS a FROM t", "duckdb"), schema={"t": {"x": kind}}, dialect="duckdb")
    assert "`x`[1]" in tree.sql("databricks")


def test_long_using_chain():
    """Merging one CTE per joined table collected the whole query again each time: minutes."""
    n = 300
    sql = "SELECT id FROM t0" + "".join(f" JOIN t{i} USING (id)" for i in range(1, n + 1))
    start = time.process_time()
    out = optimized(sql, {f"t{i}": {"id": "int"} for i in range(n + 1)})
    assert "WITH" not in out
    assert time.process_time() - start < 12
