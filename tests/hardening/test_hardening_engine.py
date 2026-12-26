"""DuckDB decides: transpile, optimize and the executor return the rows of the original query.

The optimizer and the executor leave out the constructs that the `xfail` tests below show to be broken.
"""

import math

import duckdb
import pytest
from querygen import SCHEMA, Engine, Query, bag

import ferrosql
from ferrosql.executor import execute
from ferrosql.optimizer import optimize

SEEDS = range(3000)
NO_OPTIMIZE = ["SEMI JOIN", "ANTI JOIN"]
NO_EXECUTOR = ["window", "quantified"]


def transpiled(sql):
    return ferrosql.transpile(sql, "duckdb", "duckdb")[0]


def optimized(sql):
    return optimize(ferrosql.parse_one(sql, "duckdb"), schema=SCHEMA, dialect="duckdb").sql("duckdb")


@pytest.fixture(scope="module")
def engine():
    return Engine()


def differences(engine, seeds, omit, answer):
    checked, wrong = 0, []
    for seed in seeds:
        number = seed % len(engine.data)
        sql = Query(seed, omit).query()
        try:
            want = bag(engine.rows(number, sql))
        except duckdb.Error:
            continue
        checked += 1
        try:
            if bag(answer(engine, number, sql)) != want:
                wrong.append(f"seed {seed}: other rows for {sql}")
        except Exception as error:
            wrong.append(f"seed {seed}: {type(error).__name__} {str(error)[:200]} for {sql}")
    assert checked > 0.9 * len(seeds), "the generator writes too much SQL that DuckDB refuses"
    return wrong


def test_transpile(engine):
    wrong = differences(engine, SEEDS, (), lambda e, n, sql: e.rows(n, transpiled(sql)))
    assert not wrong, "\n".join(wrong[:5])


def test_optimize(engine):
    wrong = differences(engine, SEEDS, NO_OPTIMIZE, lambda e, n, sql: e.rows(n, optimized(sql)))
    assert not wrong, "\n".join(wrong[:5])


def executed(engine, number, sql):
    return execute(sql, schema=SCHEMA, tables=engine.data[number], dialect="duckdb").rows


def test_executor(engine):
    wrong = differences(engine, SEEDS, NO_EXECUTOR, executed)
    assert not wrong, "\n".join(wrong[:5])


T = [(1, 1, "x"), (1, 2, None), (2, None, "y"), (None, 3, "xy"), (None, 4, "")]
U = [(1, 1, "x"), (1, 2, None), (3, 2, "y"), (None, 3, None)]
TABLES = {
    "t": [dict(zip("abs", row)) for row in T],
    "u": [dict(zip("acs", row)) for row in U],
    "v": [{"b": 1, "c": 1}, {"b": 2, "c": None}, {"b": None, "c": 2}],
}

QUERIES = [
    "SELECT * FROM t FULL JOIN u USING (a, s)",
    "SELECT * FROM t NATURAL LEFT JOIN v",
    "SELECT * FROM t JOIN u USING (a) JOIN v USING (c)",
    "SELECT a AS b, b AS a FROM t",
    "SELECT a % 2 AS k, SUM(b) FROM t GROUP BY k HAVING k > 0",
    "WITH t AS (SELECT a + 1 AS a FROM t) SELECT * FROM t",
    "WITH w AS (SELECT a FROM t), z AS (WITH w AS (SELECT c AS a FROM u) SELECT * FROM w) "
    "SELECT * FROM w UNION ALL SELECT * FROM z",
    "SELECT * FROM (SELECT a, ROW_NUMBER() OVER (ORDER BY a, b, s) AS r FROM t) AS q WHERE a > 0",
    "SELECT * FROM (SELECT COUNT(*) AS n FROM t) AS q WHERE 1 = 0",
    "SELECT * FROM t FULL JOIN (SELECT a, 1 AS one FROM u WHERE c > 0) AS q ON t.a = q.a",
    "SELECT * FROM t LEFT JOIN LATERAL (SELECT SUM(c) AS z FROM u WHERE u.a = t.a) AS l ON TRUE",
    "SELECT a FROM t WHERE (a, b) IN (SELECT a, c FROM u)",
    "SELECT a FROM t WHERE 0 = (SELECT COUNT(*) FROM u WHERE u.a = t.a)",
    "SELECT a FROM t WHERE b IS NULL OR a IN (SELECT a FROM u)",
    "SELECT a - b - 1, a / 2, a // 2, a % -2, -a % 2, 2 - (a - 3) FROM t",
    "SELECT a FROM t EXCEPT SELECT a FROM u UNION SELECT b FROM v",
    "SELECT a, s, SUM(b) FROM t GROUP BY GROUPING SETS ((a), (s), ())",
    "SELECT * FROM (VALUES (1, 'a'), (NULL, 'b')) AS q(x, y) LEFT JOIN t ON t.a = q.x",
    "SELECT DISTINCT ON (a) a, b FROM t ORDER BY a, b, s",
    "SELECT t.b FROM v CROSS JOIN t SEMI JOIN u ON t.a = u.a AND v.c > 0",
]


def run(sql):
    connection = duckdb.connect()
    for table, rows in TABLES.items():
        connection.execute(f"CREATE TABLE {table} ({', '.join(f'{k} {v}' for k, v in SCHEMA[table].items())})")
        connection.executemany(
            f"INSERT INTO {table} VALUES ({', '.join('?' * len(rows[0]))})", [list(r.values()) for r in rows]
        )
    return plain(connection.execute(sql).fetchall())


def plain(rows):
    return bag([["nan" if isinstance(v, float) and math.isnan(v) else v for v in row] for row in rows])


@pytest.mark.parametrize("sql", QUERIES)
def test_fixed_queries(sql):
    want = run(sql)
    assert run(transpiled(sql)) == want
    assert run(optimized(sql)) == want


def known(sql, reason):
    return pytest.param(sql, marks=pytest.mark.xfail(reason=reason, strict=True), id=reason)


@pytest.mark.parametrize(
    "sql",
    [
        known(
            "SELECT t.b FROM v CROSS JOIN t JOIN u ON v.b = t.a JOIN v AS w ON t.b <> u.a AND u.a = w.c",
            "optimize_joins raises a bare ValueError Cycle error",
        ),
    ],
)
def test_optimize_known(sql):
    assert run(optimized(sql)) == run(sql)


EXECUTOR_QUERIES = [
    "SELECT t.a FROM t SEMI JOIN u ON t.a = u.a",
    "SELECT t.a FROM t ANTI JOIN u ON t.a = u.a",
    "SELECT t.a FROM t SEMI JOIN u ON t.a < u.a",
    "SELECT t.a FROM v CROSS JOIN t SEMI JOIN u ON t.a = u.a AND v.c > 0",
    "SELECT t.a, v.b FROM v CROSS JOIN t SEMI JOIN (SELECT a, c FROM u) AS q ON t.a = q.a AND v.c = q.c",
    "SELECT t.a, v.b FROM v CROSS JOIN t ANTI JOIN (SELECT a, c FROM u) AS q ON t.a = q.a AND v.c = q.c",
    "SELECT a, b FROM t UNION ALL BY NAME SELECT b, a FROM t",
    "SELECT a FROM t UNION ALL SELECT b FROM t",
    "SELECT a FROM t EXCEPT SELECT b FROM t",
    "SELECT DISTINCT t.a, u.a FROM t JOIN u ON t.a <= u.a",
    "SELECT DISTINCT t.a, u.a FROM t JOIN u ON t.a <= u.a ORDER BY 1, 2",
    "SELECT t.a, v.c FROM t ANTI JOIN u ON t.a < u.a JOIN v ON v.b = t.b",
    "SELECT * FROM t ANTI JOIN (SELECT a FROM u WHERE a > 9) AS q ON t.a = q.a",
    "SELECT t.a, COUNT(*) FROM t LEFT JOIN u ON t.a = u.a GROUP BY t.a",
    "SELECT COUNT(*), SUM(c0) FROM (SELECT x.b AS c0 FROM v AS x FULL JOIN v AS y ON x.c = y.b) AS q WHERE c0 = 2",
    "SELECT -a % 2, a % -2 FROM t WHERE a IS NOT NULL",
    "SELECT a, b FROM t UNION BY NAME SELECT c AS b, a FROM u",
    "SELECT a, b FROM t UNION ALL BY NAME SELECT c, a FROM u",
    "SELECT s || 'z', CONCAT(s, NULL, 'z'), CONCAT(a, s) FROM t",
    "SELECT -b, ~b, -(a + b) FROM t",
    "SELECT NULLIF(a, 1), NULLIF(s, b::VARCHAR) FROM t",
    "SELECT a FROM t WHERE a IS DISTINCT FROM b",
    "SELECT a, a IS NOT DISTINCT FROM b FROM t",
]


@pytest.mark.parametrize("sql", EXECUTOR_QUERIES)
def test_executor_query(sql):
    assert plain(execute(sql, schema=SCHEMA, tables=TABLES, dialect="duckdb").rows) == run(sql)


@pytest.mark.parametrize("dialect, concat", [("duckdb", "z"), ("postgres", "z"), ("redshift", None), ("spark", None), ("databricks", None)])
def test_executor_concat_null(dialect, concat):
    assert execute("SELECT CONCAT(NULL, 'z') FROM v LIMIT 1", tables=TABLES, dialect=dialect).rows == [(concat,)]


@pytest.mark.parametrize(
    "sql",
    [
        known(
            "SELECT t.a FROM t LEFT JOIN u ON t.a = u.a AND u.a = ANY (SELECT c FROM u AS w)",
            "executor: ANY/ALL in a join condition fails",
        ),
        known("SELECT a, MAX(b) OVER (PARTITION BY a) FROM t", "executor: window functions fail"),
    ],
)
def test_executor_known(sql):
    assert plain(execute(sql, schema=SCHEMA, tables=TABLES, dialect="duckdb").rows) == run(sql)
