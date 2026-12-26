"""LATERAL forms: DuckDB returns the rows Spark gives for the Databricks original."""

import duckdb
import pytest

import ferrosql
from ferrosql.optimizer import optimize

TABLES = """
create table t(id int, arr int[]); insert into t values (1, [1, 2]), (2, []), (3, null);
create table u(k int, v int); insert into u values (1, 10), (2, 20), (5, null);
"""


@pytest.fixture(scope="module")
def engine():
    connection = duckdb.connect()
    connection.execute(TABLES)
    return connection


def rows(engine, sql):
    return sorted(engine.execute(sql).fetchall(), key=repr)


PAIRS = [(1, 1), (1, 2), (1, 10), (1, 10), (2, 2), (2, 20), (2, 20)]


@pytest.mark.parametrize(
    "sql, want",
    [
        ("SELECT k, x FROM u, LATERAL explode(array(k, k * 10)) AS z(x)", [(1, 1), (1, 10), (2, 2), (2, 20), (5, 5), (5, 50)]),
        ("SELECT k, x FROM u JOIN LATERAL explode(array(k)) AS z(x) ON x > 1", [(2, 2), (5, 5)]),
        ("SELECT k, x FROM u LEFT JOIN LATERAL explode(array()) AS z(x) ON TRUE", [(1, None), (2, None), (5, None)]),
        ("SELECT id, x.p, x.v FROM t LATERAL VIEW posexplode(arr) x AS p, v", [(1, 0, 1), (1, 1, 2)]),
        (
            "SELECT id, x.p, x.v FROM t LATERAL VIEW OUTER posexplode(arr) x AS p, v",
            [(1, 0, 1), (1, 1, 2), (2, None, None), (3, None, None)],
        ),
        ("SELECT * FROM u, LATERAL posexplode(array(k)) WHERE k = 1", [(1, 10, 0, 1)]),
        ("SELECT p.pos, p.col FROM posexplode(array(7, 8)) AS p", [(0, 7), (1, 8)]),
        (
            "SELECT a.col, b.col FROM posexplode(array(1, 2)) AS a, posexplode(array(3)) AS b",
            [(1, 3), (2, 3)],
        ),
        (
            "SELECT a.col, b.pos, b.col FROM posexplode(array(1, 2)) AS a, LATERAL posexplode(array(3 * a.col)) AS b",
            [(1, 0, 3), (2, 0, 6)],
        ),
    ],
)
def test_databricks_to_duckdb(engine, sql, want):
    assert rows(engine, ferrosql.transpile(sql, "databricks", "duckdb")[0]) == sorted(want, key=repr)


@pytest.mark.parametrize(
    "sql, want",
    [
        ("SELECT i FROM range(3) t(i)", "SELECT i FROM EXPLODE(IF(FALSE, ARRAY(), SEQUENCE(0, 2))) AS t(i)"),
        ("SELECT r.i FROM generate_series(1, 3) r(i)", "SELECT r.i FROM EXPLODE(SEQUENCE(1, 3)) AS r(i)"),
    ],
)
def test_series_column_name(sql, want):
    assert ferrosql.transpile(sql, "duckdb", "databricks")[0] == want


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT k, (SELECT k * 2 WHERE EXISTS (SELECT 1 FROM t WHERE t.id = u.k)) AS w FROM u",
        "SELECT u.k, s.w FROM u, LATERAL (SELECT k * 100 AS w WHERE EXISTS (SELECT 1 FROM t WHERE t.id = u.k)) s",
    ],
)
def test_optimize_correlated_select_without_from(engine, sql):
    schema = {"t": {"id": "int"}, "u": {"k": "int", "v": "int"}}
    optimized = optimize(ferrosql.parse_one(sql, "duckdb"), schema=schema, dialect="duckdb").sql("duckdb")
    assert rows(engine, optimized) == rows(engine, sql)


@pytest.mark.parametrize("write, alias", [("databricks", "_u(g)"), ("trino", "_u(g)"), ("bigquery", "g")])
@pytest.mark.parametrize("select", ["g", "sum(g), count(g)"])
def test_series_whole_row_keeps_table_name(select, write, alias):
    sql = f"SELECT {select} FROM generate_series(1, 3) AS g(i)"
    assert ferrosql.transpile(sql, "postgres", write)[0].endswith(f"AS {alias}")
    optimized = optimize(ferrosql.parse_one(sql, "postgres"), dialect="postgres").sql(write)
    assert optimized.replace("`", "").replace(chr(34), "").endswith(f"AS {alias}")


def test_series_ordinality_alias():
    sql = "SELECT * FROM generate_series(1, 3) WITH ORDINALITY AS g(i, n)"
    assert ferrosql.transpile(sql, "postgres", "databricks")[0] == "SELECT * FROM EXPLODE(SEQUENCE(1, 3)) AS _u(g)"


OUTER = [(1, 1), (1, 2), (2, None), (3, None)]


@pytest.mark.parametrize(
    "join",
    [
        "t, LATERAL explode_outer(arr) AS z(x)",
        "t CROSS JOIN LATERAL explode_outer(arr) AS z(x)",
        "t JOIN LATERAL explode_outer(arr) AS z(x) ON TRUE",
        "t, LATERAL posexplode_outer(arr) AS z(p, x)",
        "t, LATERAL posexplode_outer(arr) AS z",
    ],
)
def test_outer_generator_keeps_rows(engine, join):
    column = "col" if join.endswith("AS z") else "x"
    sql = ferrosql.transpile(f"SELECT id, {column} FROM {join}", "databricks", "duckdb")[0]
    assert rows(engine, sql) == sorted(OUTER, key=repr)


@pytest.mark.parametrize(
    "sql, want",
    [
        ("SELECT * FROM LATERAL posexplode(array(7)) AS p", [(0, 7)]),
        ("SELECT * FROM LATERAL explode(array(7)) AS p(c)", [(7,)]),
        ("SELECT * FROM LATERAL inline(array(struct(1 AS a, 2 AS b))) AS s(f, g)", [(1, 2)]),
        ("SELECT f FROM u, LATERAL inline(array(struct(k AS a))) AS s(f) WHERE k = 1", [(1,)]),
        ("SELECT X.p FROM t LATERAL VIEW posexplode(arr) x AS p, v", [(0,), (1,)]),
    ],
)
def test_lateral_as_source(engine, sql, want):
    assert rows(engine, ferrosql.transpile(sql, "databricks", "duckdb")[0]) == sorted(want, key=repr)


@pytest.mark.parametrize(
    "sql, want",
    [
        ("SELECT id, x FROM t, LATERAL explode_outer(arr) AS z(x) WHERE x IS NULL", [(2, None), (3, None)]),
        ("SELECT id FROM t, LATERAL explode_outer(arr) AS z(x) WHERE coalesce(x, 0) < 2", [(1,), (2,), (3,)]),
        ("SELECT id FROM t, LATERAL explode_outer(arr) AS z(x) WHERE id + coalesce(x, 0) > 1", [(1,), (1,), (2,), (3,)]),
        ("SELECT id, x FROM t JOIN LATERAL explode_outer(arr) AS z(x) ON id > 1", [(2, None), (3, None)]),
    ],
)
def test_outer_generator_filter_after_optimize(engine, sql, want):
    schema = {"t": {"id": "int", "arr": "array<int>"}}
    tree = optimize(ferrosql.parse_one(sql, "databricks"), schema=schema, dialect="databricks")
    for written in (tree.sql("duckdb"), ferrosql.transpile(sql, "databricks", "duckdb")[0]):
        assert rows(engine, written) == sorted(want, key=repr), written


def test_outer_generator_before_a_right_join():
    sql = "SELECT * FROM t JOIN LATERAL explode_outer(arr) AS z(x) ON id > 1 RIGHT JOIN u ON id = k"
    with pytest.raises(ferrosql.UnsupportedError):
        ferrosql.transpile(sql, "databricks", "duckdb")


@pytest.mark.parametrize(
    "sql, source",
    [
        ("SELECT * FROM generate_series(1, 3) AS a(i), generate_series(1, 2) AS b(i)", ["AS a", "AS b"]),
        ("SELECT * FROM s AS i, generate_series(1, 2) AS g(i)", ["AS i", "AS g"]),
        ("SELECT * FROM i, generate_series(1, 2) AS g(i)", ["FROM i", "AS g"]),
    ],
)
def test_bigquery_series_name_taken(sql, source):
    written = ferrosql.transpile(sql, "postgres", "bigquery")[0]
    assert all(part in written for part in source) and written.count("AS i") <= 1, written
