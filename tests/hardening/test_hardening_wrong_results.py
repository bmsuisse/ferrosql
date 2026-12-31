"""Silent wrong results, most of them shared with sqlglot (`docs/fixes.md`). DuckDB decides."""

import logging
import re
import sqlite3
import time

import duckdb
import pytest
from ferrosql.errors import UnsupportedError

import ferrosql
from ferrosql.errors import OptimizeError
from ferrosql.lineage import lineage
from ferrosql.optimizer import optimize
from ferrosql.optimizer.simplify import simplify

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


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT * FROM json_each('[7]') WHERE id IN (SELECT id FROM t)",
        "SELECT * FROM json_each('{\\\"k\\\":1}') AS a JOIN json_each('{\\\"k\\\":2}') AS b USING (key)",
        "SELECT s.value FROM (SELECT * FROM json_each('[7]')) AS s",
        "SELECT * FROM range(3) AS r WHERE range IN (SELECT id FROM t)",
        "SELECT s.range FROM (SELECT * FROM range(3) AS r) AS s",
    ],
)
def test_star_of_unknown_columns_raises(sql):
    with pytest.raises(OptimizeError):
        optimized(sql)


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


N = {"n": {"dc": "DECIMAL(6, 2)", "ti": "TINYINT"}}


@pytest.mark.parametrize(
    "sql, schema",
    [
        # DuckDB's `/` of a decimal is a DOUBLE
        ("SELECT dc / 3 + 0.2 = 0.3 AS x FROM n", N),
        ("SELECT dc FROM n WHERE dc / 3 + 0.2 = 0.3", N),
        ("SELECT q + 0.2 = 0.3 AS x FROM (SELECT dc / 3 AS q FROM n LIMIT 5) AS s", N),
        ("SELECT dc, ti FROM n ORDER BY CAST(1 AS INT), ti", N),
        ("SELECT COUNT(*) AS c FROM n GROUP BY CAST(2 AS INT)", N),
        ("SELECT CAST((0.3) AS DOUBLE) + 0 AS x FROM n", N),
        ("SELECT n.ti + CAST(3 AS INT) > 0.3 AS x FROM n", None),
    ],
)
def test_optimize_exactness(sql, schema):
    con = duckdb.connect()
    con.execute("CREATE TABLE n (dc DECIMAL(6, 2), ti TINYINT)")
    con.execute("INSERT INTO n VALUES (0.30, 1), (-1.00, 127)")
    want, got = con.sql(sql), con.sql(optimized(sql, schema))
    assert (got.types, got.fetchall()) == (want.types, want.fetchall())


def transpiled(sql, read="duckdb", write="databricks"):
    return ferrosql.transpile(sql, read, write)[0]


@pytest.mark.parametrize(
    "sql, index",
    [
        # a type seen through a CTE or a subquery decides
        ("WITH s AS (SELECT MAP {1: 'a'} AS m) SELECT m[1] FROM s", "m[1]"),
        ("WITH s AS (SELECT MAP {a: b} AS m FROM u) SELECT m[1] FROM s", "m[1]"),
        ("SELECT m[1] FROM (SELECT MAP {1: 'a'} AS m) AS s JOIN u ON TRUE", "m[1]"),
        ("WITH a AS (SELECT MAP {1: 'a'} AS m), b AS (SELECT m AS k FROM a) SELECT k[1] FROM b", "k[1]"),
        ("WITH s AS (SELECT CAST(x AS MAP(INT, TEXT)) FROM u) SELECT x[1] FROM s", "x[1]"),
        ("WITH s AS (SELECT CAST(x AS INT[]) AS l FROM u) SELECT l[1] FROM s", "l[0]"),
        ("WITH s AS (SELECT * FROM u) SELECT l[1] FROM s", "l[0]"),
        ("SELECT f(x) AS m, m[1] FROM u", "m[1]"),
        ("SELECT m[1] FROM (VALUES (MAP {1: 'a'})) AS v(m)", "m[1]"),
        ("SELECT m[1] FROM UNNEST([MAP {1: 'a'}]) AS v(m)", "m[1]"),
        ("SELECT l[1] FROM u, UNNEST(u.a) AS v(l)", "l[0]"),
        ("SELECT l[1] FROM UNNEST([[1]]) AS v(l)", "l[0]"),
        ("SELECT l[1] FROM UNNEST([MAP {1: 'a'}]) AS v(l)", "l[1]"),
        ("WITH s AS (SELECT STRUCT_PACK(k := CAST(x AS MAP(INT, INT))) AS s FROM u) SELECT s.k[1] FROM s", "s.k[1]"),
        ("WITH s AS (SELECT STRUCT_PACK(k := [a]) AS s FROM u) SELECT s.k[1] FROM s", "s.k[0]"),
        ("WITH s AS (SELECT MAP {1: 2} AS m) UPDATE t SET y = m[1] FROM s", "m[1]"),
        # every level by its own type
        ("SELECT CAST(x AS MAP(INT, INT[]))[1][2] FROM u", "[1][1]"),
        ("SELECT CAST(x AS MAP(INT, MAP(INT, TEXT)))[1][2] FROM u", "[1][2]"),
        ("SELECT CAST(x AS INT[][])[1][2] FROM u", "[0][1]"),
        # untyped: every level or none
        ("SELECT x[1][2] FROM u", "x[0][1]"),
        ("SELECT x[i][1] FROM u", "x[i][1]"),
        ("SELECT x[1][i] FROM u", "x[1][i]"),
        ("SELECT x[-1][1] FROM u", "x[-1][1]"),
        ("SELECT x['k'][1] FROM u", "x['k'][0]"),
        ("SELECT s.y[1] FROM u", "s.y[0]"),
        ("SELECT f(x)[1][2] FROM u", "F(x)[1][2]"),
    ],
)
def test_index_follows_the_type(sql, index):
    assert index in transpiled(sql)


@pytest.mark.parametrize("sql", ["SELECT x[1] FROM u", "SELECT f(x)[1] FROM u"])
def test_guessed_or_kept_index_warns(caplog, sql):
    with caplog.at_level(logging.WARNING, "sqlglot"):
        transpiled(sql)
    assert "list" in caplog.text


@pytest.mark.parametrize("read", ["databricks", "spark"])
def test_zero_based_index_of_an_unknown_column(read):
    sql = "SELECT x[0], x[0][1], s.y[2], x[i], m['k'], f(x)[0] FROM t"
    assert transpiled(sql, read, "duckdb") == "SELECT x[1], x[1][2], s.y[3], x[i], m['k'], F(x)[0] FROM t"
    assert "m[0]" in transpiled("WITH s AS (SELECT MAP(0, 'a') AS m) SELECT m[0] FROM s", read, "duckdb")


@pytest.mark.parametrize("sql", ["SELECT x[1] FROM t", "SELECT x[1][2] FROM t"])
def test_index_round_trip(sql):
    assert transpiled(transpiled(sql), "databricks", "duckdb") == sql


def test_bigquery_index_is_not_guessed():
    # sqlglot's test_duckdb.py::test_array_index pins it
    assert transpiled("SELECT x[1] FROM t", "bigquery", "duckdb") == "SELECT x[1] FROM t"


JOINED = {"a": {"id": "INT"}, "b": {"k": "VARCHAR", "n": "INT"}, "c": {"id": "INT"}}


@pytest.fixture(scope="module")
def joined():
    con = duckdb.connect()
    con.execute("CREATE TABLE a (id INT); CREATE TABLE b (k VARCHAR, n INT); CREATE TABLE c (id INT)")
    con.execute("INSERT INTO a VALUES (1), (2); INSERT INTO c VALUES (2), (20)")
    con.execute("INSERT INTO b VALUES ('1', 2), ('01', 3)")
    return con


@pytest.mark.parametrize(
    "sql",
    [
        # a subquery declaring the name again must not capture the pushed predicate (sqlglot #9712)
        "SELECT y.id FROM (SELECT a.id + 1 AS id FROM a) AS y WHERE EXISTS (SELECT 1 FROM c AS y WHERE y.id = 2)",
        "SELECT y.id FROM (SELECT a.id AS id FROM a) AS y WHERE EXISTS (WITH y AS (SELECT 1 AS id) SELECT 1 FROM y WHERE y.id = 1)",
        "WITH q AS (SELECT a.id AS id FROM a) SELECT q.id FROM q WHERE EXISTS (SELECT 1 FROM a AS q WHERE q.id > 1)",
        # a comma binds looser than the RIGHT or FULL join after it (sqlglot #9006)
        "SELECT * FROM a, b RIGHT JOIN c ON b.n = c.id",
        "SELECT * FROM a, b FULL JOIN c ON b.n = c.id",
        "SELECT * FROM a, b JOIN c ON b.n = c.id RIGHT JOIN a AS d ON d.id = b.n",
        "SELECT s.x, s.z FROM (SELECT a.id AS x, c.id AS z FROM a, b RIGHT JOIN c ON b.n = c.id) AS s RIGHT JOIN a AS d ON d.id = s.z",
        "SELECT s.x, d.id FROM (SELECT a.id AS x, c.id AS z FROM a, b RIGHT JOIN c ON b.n = c.id) AS s FULL JOIN a AS d ON d.id = s.x",
        # '1' and '01' are distinct keys which both equal 1 (sqlglot #8910)
        "SELECT a.id FROM a LEFT JOIN (SELECT DISTINCT k FROM b) AS q ON a.id = q.k",
        "SELECT a.id FROM a LEFT JOIN (SELECT k FROM b GROUP BY k) AS q ON q.k = a.id",
    ],
)
def test_optimized_joins_and_predicates(joined, sql):
    out = optimized(sql, JOINED)
    assert sorted(joined.execute(out).fetchall(), key=repr) == sorted(joined.execute(sql).fetchall(), key=repr), out


def test_unused_join_on_matching_types_still_goes():
    sql = "SELECT a.id FROM a LEFT JOIN (SELECT DISTINCT n FROM b) AS q ON a.id = q.n"
    assert "JOIN" not in optimized(sql, JOINED)


EMULATED_ROWS = [(7, 2), (-7, 2), (7, -2), (None, 3), (0, 0), (5, None), (-1, 3), (3, 3)]


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT DISTINCT ON (j) i, j FROM t WHERE i > -5 ORDER BY j, i LIMIT 2",
        "SELECT DISTINCT ON (j) i, j FROM t ORDER BY j DESC, i LIMIT 2 OFFSET 1",
        "SELECT DISTINCT ON (j) i AS x FROM t ORDER BY j, x DESC LIMIT 2",
        "SELECT DISTINCT ON (1) j, i FROM t ORDER BY 1, 2",
        "SELECT DISTINCT ON (k) j + 1 AS k, i FROM t ORDER BY k, i LIMIT 3",
        "SELECT DISTINCT ON (t.j) t.i, t.j FROM t ORDER BY t.j, t.i LIMIT 3",
        "SELECT DISTINCT ON (j) i, j FROM t ORDER BY abs(j), i LIMIT 3",
        "SELECT DISTINCT ON (j) * FROM t ORDER BY t.j, abs(t.i) LIMIT 4",
        "SELECT DISTINCT j FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY i) <= 2 ORDER BY j LIMIT 2",
        "SELECT i FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY i) = 1 ORDER BY j DESC LIMIT 2",
        "SELECT i AS x, j FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY i) = 1 ORDER BY x + j, x LIMIT 3",
        "SELECT * FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY i) = 1 ORDER BY t.j, i LIMIT 3",
        "SELECT j, count(*) AS n FROM t GROUP BY j QUALIFY row_number() OVER (ORDER BY j) > 1 ORDER BY count(*) DESC, j LIMIT 2",
    ],
)
@pytest.mark.parametrize("write", ["databricks", "postgres", "sqlite", "trino"])
def test_emulated_filter_runs_before_order_and_limit(sql, write):
    """The emulation of `DISTINCT ON` and `QUALIFY` orders and limits outside (sqlglot #9129)."""
    source, lite = duckdb.connect(), sqlite3.connect(":memory:")
    for con in (source, lite):
        con.execute("CREATE TABLE t (i INT, j INT)")
        con.executemany("INSERT INTO t VALUES (?, ?)", EMULATED_ROWS)
    out = ferrosql.transpile(sql, "duckdb", write)[0]
    want = source.execute(sql).fetchall()
    got = (lite if write == "sqlite" else source).execute(out).fetchall()
    # A `*` also returns the row number of the emulation, as in sqlglot
    assert [tuple(row[: len(want[0])]) for row in got] == want, out


@pytest.mark.parametrize(
    "expression",
    [
        "i + j || ' USD'",
        "i * j || ' USD'",
        "'n' || i + j",
        "i || j * 2",
        "i & j || 'x'",
        "(i || j) < i || j + 1",
        "i = (j = 0)",
        "concat(i + 1, 'x')",
        "concat_ws('-', i * 2, j - 1)",
    ],
)
@pytest.mark.parametrize("read", ["duckdb", "postgres"])
def test_sqlite_operators_keep_their_grouping(read, expression):
    """SQLite binds `||` tighter than arithmetic (sqlglot #9717)."""
    source, lite = duckdb.connect(), sqlite3.connect(":memory:")
    for con in (source, lite):
        con.execute("CREATE TABLE t (i INT, j INT)")
        con.executemany("INSERT INTO t VALUES (?, ?)", [(7, 2), (-7, 3), (12, 0)])
    sql = f"SELECT {expression} AS v FROM t"
    out = ferrosql.transpile(sql, read, "sqlite")[0]

    def rows(con, query):
        return [str(int(v) if isinstance(v, bool) else v) for (v,) in con.execute(query).fetchall()]

    assert rows(lite, out) == rows(source, sql), out


@pytest.mark.parametrize(
    "expression", ["a + NOT b IN (1) + 1", "b & NOT a IN (1) | 2", "s || NOT b IN (1) || 'x'", "a - NOT b * 2"]
)
def test_sqlite_text_with_a_bare_not_stays_as_written(expression):
    con = sqlite3.connect(":memory:")
    con.executescript("CREATE TABLE l (a INT, b INT, s TEXT); INSERT INTO l VALUES (7, 2, '7'), (1, 1, 'a')")
    sql = f"SELECT {expression} AS v FROM l"
    out = ferrosql.transpile(sql, "sqlite", "sqlite")[0]

    assert con.execute(out).fetchall() == con.execute(sql).fetchall(), out


@pytest.mark.parametrize(
    "sql",
    [
        # regrouping `a * (b * c)` overflows `a * b`, or changes the last digit of a float
        "SELECT t.i * (CAST(2147483647 AS INT) * 0.000001) AS r FROM t",
        "SELECT t.i * (CAST(100000 AS INT) * CAST(1 AS BIGINT)) AS r FROM t",
        "SELECT t.i * (t.i * 0.000001) AS r FROM t",
        "SELECT t.d + (CAST(0.2 AS DOUBLE) + 0.3) AS r FROM t",
        "SELECT t.d * (t.d * CAST(3 AS DOUBLE)) AS r FROM t",
    ],
)
def test_right_operand_keeps_its_parentheses(sql):
    con = duckdb.connect()
    con.execute("CREATE TABLE t (i INT, d DOUBLE); INSERT INTO t VALUES (100000, 0.1), (3, 0.7)")
    for schema in ({"t": {"i": "INT", "d": "DOUBLE"}}, None):
        out = optimized(sql, schema)
        assert con.execute(out).fetchall() == con.execute(sql).fetchall(), out


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT s.id FROM (SELECT 1 AS p, t.id FROM t) AS s ORDER BY -s.p, s.id",
        "WITH s AS (SELECT 1 AS p, t.id FROM t) SELECT s.id FROM s ORDER BY -s.p, s.id",
        "SELECT s.id FROM (SELECT 'a' AS p, t.id FROM t) AS s ORDER BY s.p COLLATE nocase, s.id",
    ],
)
def test_negated_constant_sort_key_is_no_position(con, sql):
    out = optimized(sql)
    assert con.execute(out).fetchall() == con.execute(sql).fetchall(), out


@pytest.mark.parametrize(
    "joins",
    [
        "JOIN w USING (a) JOIN z USING (a, b)",
        "JOIN w ON y.a = w.a JOIN z ON w.a = z.a AND y.b = z.b",
        "JOIN w ON y.a = w.a JOIN z ON w.a = z.a AND y.b = w.d",
    ],
)
def test_joins_after_a_comma_do_not_become_a_cycle(joins):
    con = duckdb.connect()
    schema = {table: {"a": "INT", "d" if table == "w" else "b": "INT"} for table in "xywz"}
    for table, columns in schema.items():
        con.execute(f"CREATE TABLE {table} ({', '.join(f'{name} INT' for name in columns)})")
        con.execute(f"INSERT INTO {table} VALUES (1, 1), (2, 1), (3, 2)")
    sql = f"SELECT x.a, y.b, z.a FROM x, y {joins} ORDER BY ALL"
    out = optimized(sql, schema)

    assert con.execute(out).fetchall() == con.execute(sql).fetchall(), out


def test_filtered_comma_source_before_a_right_join_stays_a_subquery():
    con = duckdb.connect()
    con.execute("CREATE TABLE a(x INT); INSERT INTO a VALUES (1), (2)")
    con.execute("CREATE TABLE b(y INT); INSERT INTO b VALUES (10), (20)")
    con.execute("CREATE TABLE c(z INT); INSERT INTO c VALUES (10), (20), (30)")
    sql = "SELECT a.x, s.y, c.z FROM a, (SELECT b.y AS y FROM b WHERE b.y > 10) AS s RIGHT JOIN c ON s.y = c.z"
    out = optimized(sql)
    assert sorted(con.execute(out).fetchall(), key=repr) == sorted(con.execute(sql).fetchall(), key=repr), out


SORTED_OUTSIDE = [
    "SELECT j FROM t GROUP BY j QUALIFY row_number() OVER (ORDER BY j) <= 2 ORDER BY count(*) DESC, j",
    "SELECT j FROM t GROUP BY j QUALIFY row_number() OVER (ORDER BY j) <= 2 ORDER BY count(*) DESC, j LIMIT 2",
    "SELECT DISTINCT ON (j) j, i FROM t GROUP BY j, i ORDER BY j, count(*) DESC, i",
    "SELECT DISTINCT ON (j) j, i FROM t GROUP BY j, i ORDER BY j, count(*) DESC, i LIMIT 2",
    "SELECT id FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) = 1 ORDER BY row_number() OVER (ORDER BY i)",
    "SELECT id FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) = 1 ORDER BY row_number() OVER (ORDER BY i) LIMIT 2",
    "SELECT id, -i AS i FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) = 1 ORDER BY i + 0",
    "SELECT id, -i AS i FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) = 1 ORDER BY i + 0 LIMIT 2",
    "SELECT id AS k FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) = 1 ORDER BY k + 0 DESC LIMIT 2",
    "SELECT * FROM t JOIN u ON t.j = u.j QUALIFY row_number() OVER (PARTITION BY t.j ORDER BY t.id) = 1 ORDER BY u.id LIMIT 9",
    "SELECT t.id FROM t JOIN u ON t.j = u.j QUALIFY row_number() OVER (PARTITION BY t.j ORDER BY t.id) = 1 ORDER BY u.id LIMIT 9",
    "SELECT DISTINCT ON (j) id, j FROM t QUALIFY row_number() OVER (ORDER BY i) > 1 ORDER BY j, id",
    "SELECT DISTINCT ON (abs(j)) id, i FROM t QUALIFY row_number() OVER (ORDER BY i) > 1 ORDER BY abs(j), id DESC LIMIT 2",
    "SELECT DISTINCT ON (j) * FROM t QUALIFY row_number() OVER (ORDER BY i) > 1 ORDER BY j, id",
]


@pytest.mark.parametrize("write", ["postgres", "sqlite", "databricks", "mysql"])
@pytest.mark.parametrize("sql", SORTED_OUTSIDE)
def test_sort_keys_keep_their_meaning_outside_the_emulation(sql, write):
    rows = (
        "CREATE TABLE t (id INT, i INT, j INT)",
        "INSERT INTO t VALUES (1, 7, 2), (2, -7, 2), (3, 3, 1), (4, 5, 3)",
        "CREATE TABLE u (id INT, j INT)",
        "INSERT INTO u VALUES (30, 1), (10, 3), (20, 2)",
    )
    duck = duckdb.connect()
    lite = sqlite3.connect(":memory:")
    for statement in rows:
        duck.execute(statement)
        lite.execute(statement)
    want = duck.execute(sql).fetchall()
    out = ferrosql.transpile(sql, "duckdb", write)[0]
    con = lite if write == "sqlite" else duck
    got = con.execute(out.replace("`", '"')).fetchall()
    if "*" in sql:  # the helper columns show under `*`
        got = [row[: len(want[0])] for row in got]
    assert got == want, out


def test_column_aliases_keep_the_sort_key_on_its_column() -> None:
    sql = "SELECT q.c0 FROM (SELECT DISTINCT ON (i) -i AS i, j FROM g ORDER BY i) AS q(c0, c1)"
    [out] = ferrosql.transpile(sql, read="duckdb", write="sqlite")

    assert "ORDER BY c0" in out


SQLITE_GROUPING = [
    "a < b LIKE c",
    "a < b GLOB c",
    "a < b IS c",
    "a < b IS NULL",
    "a < b IN (0, 3)",
    "a < b BETWEEN c AND d",
    "a < b MATCH c",
    "a < b REGEXP c",
    "a = b LIKE c",
    "a = b NOT LIKE c",
    "a = b BETWEEN c AND d",
    "a LIKE b < c",
    "a LIKE b ESCAPE '!' < b",
    "- a < b LIKE 3",
    "NOT a < b GLOB 3",
    "a NOT IN (1) = 0",
    "a IS b LIKE c",
    "NOT c IN (1, 3) & a",
    "a BETWEEN b AND c < d",
    "a || b * c",
]


@pytest.mark.parametrize("expression", SQLITE_GROUPING)
def test_sqlite_output_keeps_the_grouping_sqlite_reads(expression: str) -> None:
    db = sqlite3.connect(":memory:")
    db.create_function("regexp", 2, lambda p, s: int(str(p) in str(s)))
    db.create_function("match", 2, lambda p, s: int(str(p)[:1] == str(s)[:1]))
    db.execute("CREATE TABLE t(a, b, c, d)")
    rows = [(5, 3, 0, 1), (1, 1, 1, 2), (7, -7, 2, 8), (0, 2, 3, 1), (None, 1, 0, 1)]
    db.executemany("INSERT INTO t VALUES (?, ?, ?, ?)", rows)
    sql = f"SELECT {expression} FROM t"
    [out] = ferrosql.transpile(sql, read="sqlite", write="sqlite")

    assert db.execute(out).fetchall() == db.execute(sql).fetchall()


def test_sqlite_grouping_is_kept_for_other_dialects() -> None:
    [out] = ferrosql.transpile("SELECT 5 < 3 LIKE 0", read="sqlite", write="postgres")

    assert out == "SELECT (5 < 3) LIKE 0"


FLOAT_CHAINS = [
    "3 * (t.d * t.k) * 0.1",
    "3 + (t.d + t.k) + 0.1",
    "3 * (t.k * t.d) * 7",
    "t.m * ((1e0 * 2) * t.i)",
    "(t.m * 1e0) * ((t.d // 0.1) * (1e-3 - 2.50))",
    "1e-3 * 1e-3 * 0.1 * t.d",
]


@pytest.mark.parametrize("expression", [*FLOAT_CHAINS, "3 * x * 7 FROM (SELECT d * k AS x FROM t) AS t"])
def test_constants_are_not_regrouped_around_a_float(expression: str) -> None:
    schema = {"t": {"d": "DOUBLE", "k": "DECIMAL(9,4)", "i": "INT", "m": "BIGINT"}}
    sql = f"SELECT {expression}" + ("" if "FROM" in expression else " FROM t")
    db = duckdb.connect()
    db.execute("CREATE TABLE t(d DOUBLE, k DECIMAL(9,4), i INT, m BIGINT)")
    db.executemany(
        "INSERT INTO t VALUES (?, ?, ?, ?)",
        [(0.1, "0.1250", 2_000_000_000, 3), (0.7, "1.1000", 7, 4_000_000_000)],
    )
    out = optimize(sql, schema=schema, dialect="duckdb").sql("duckdb")

    assert db.execute(out).fetchall() == db.execute(sql).fetchall()


COMMA_USING = [
    "SELECT count(*) FROM x AS t0, x AS t1 RIGHT JOIN x AS t2 USING (a)",
    "SELECT t0.a, a, t2.b FROM x AS t0, y AS t1 FULL JOIN x AS t2 USING (a) ORDER BY ALL",
    "SELECT t0.a, t2.b FROM y AS t0, y AS t1 JOIN x AS t2 USING (a) ORDER BY ALL",
    "SELECT t0.a, t2.b FROM x AS t0 JOIN y AS t1 USING (a), y AS t3 RIGHT JOIN x AS t2 USING (a) ORDER BY ALL",
    "SELECT t4.a, t4.b FROM y AS t0 JOIN y AS t1 USING (a, b), x AS t2 SEMI JOIN x AS t3 ON t2.a = t3.a "
    "NATURAL LEFT JOIN y AS t4 ORDER BY ALL",
    "SELECT t0.a, t4.b FROM x AS t0 SEMI JOIN y AS t3 ON t0.a = t3.a LEFT JOIN y AS t4 USING (b) ORDER BY ALL",
]


@pytest.mark.parametrize("sql", COMMA_USING)
def test_using_after_a_comma_reads_the_tables_after_it(sql: str) -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE x(a INT, b INT); INSERT INTO x VALUES (1,2), (3,4), (5,6), (7,8)")
    db.execute("CREATE TABLE y(a INT, b INT); INSERT INTO y VALUES (1,2), (3,9), (9,6)")
    schema = {"x": {"a": "INT", "b": "INT"}, "y": {"a": "INT", "b": "INT"}}
    out = optimize(sql, schema=schema, dialect="duckdb").sql("duckdb")

    assert db.execute(out).fetchall() == db.execute(sql).fetchall()


def test_swapped_sqlite_comparisons_stay_grouped() -> None:
    db = sqlite3.connect(":memory:")
    db.execute("CREATE TABLE t(a INT, b INT, c INT)")
    db.executemany("INSERT INTO t VALUES (?, ?, ?)", [(1, 1, 0), (2, 3, 0), (1, 1, 1)])
    sql = "SELECT a = b <> c FROM t"
    out = optimize(sql, schema={"t": {"a": "INT", "b": "INT", "c": "INT"}}, dialect="sqlite").sql("sqlite")

    assert db.execute(out).fetchall() == db.execute(sql).fetchall()


@pytest.mark.parametrize(
    "condition",
    ["t.d * (5 * 1e-2) >= 0.4505", "t.i * (4 * 1e-1) > 0", "t.d * (5 * (1e-2 * 1)) >= 0.4505"],
)
def test_a_float_literal_keeps_its_group_where_nothing_is_typed(condition: str) -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE t(id INT, d DOUBLE, i INT); INSERT INTO t VALUES (1, 9.01, 2000000000)")
    sql = f"SELECT t.id FROM t WHERE {condition}"
    out = optimize(sql, schema={"t": {"id": "INT", "d": "DOUBLE", "i": "INT"}}, dialect="duckdb").sql("duckdb")

    assert db.execute(out).fetchall() == db.execute(sql).fetchall()


@pytest.mark.parametrize("write", ["tsql", "fabric", "trino", "postgres", "mysql"])
@pytest.mark.parametrize(
    "sql",
    [
        "SELECT * FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) = 1 ORDER BY t.id LIMIT 9",
        "SELECT * FROM t AS s QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) = 1 ORDER BY s.i + 0 LIMIT 9",
        "SELECT * FROM t JOIN u ON t.j = u.j QUALIFY row_number() OVER (PARTITION BY t.j ORDER BY t.id) = 1 "
        "ORDER BY u.id LIMIT 9",
        "SELECT * FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) = 1 ORDER BY sum(i) OVER () LIMIT 9",
        "SELECT DISTINCT ON (j) * FROM t ORDER BY j, t.id LIMIT 2",
    ],
)
def test_an_order_stays_with_its_limit(sql: str, write: str) -> None:
    [out] = ferrosql.transpile(sql, read="duckdb", write=write)
    if "DISTINCT ON" in out:  # written as it is
        return
    head, rest = out.split("FROM (", 1)
    inside, tail = rest.rsplit(") AS _t ", 1)
    outside = head + tail
    limited = lambda part: any(word in part for word in (" LIMIT ", " TOP ", " FETCH "))
    ordered = lambda part: " ORDER BY " in re.sub(r"OVER \([^()]*(?:\([^()]*\)[^()]*)*\)", "", part)

    assert ordered(inside) == limited(inside), out
    assert ordered(outside) == limited(outside), out


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT window.start, COUNT(*) FROM s GROUP BY WINDOW(ts, '1 hour')",
        "SELECT COUNT(*) FROM s GROUP BY WINDOW(ts, '1 hour', '30 minutes'), id HAVING COUNT(*) > 1",
        "SELECT window FROM t GROUP BY window",
        "SELECT window FROM t GROUP BY window ORDER BY window LIMIT 5",
        "SELECT a, SUM(b) OVER w FROM t GROUP BY a, b WINDOW w AS (PARTITION BY a)",
        "SELECT a, SUM(b) OVER w FROM t GROUP BY ALL WINDOW w AS (PARTITION BY a)",
    ],
)
def test_window_as_a_group(sql):
    for dialect in ("databricks", "spark"):
        assert ferrosql.transpile(sql, read=dialect, write=dialect) == [sql]


def test_group_by_all_before_a_window_clause_without_parentheses():
    sql = "SELECT SUM(b) OVER v FROM t GROUP BY ALL WINDOW v AS {}, w AS (PARTITION BY a)"
    assert ferrosql.transpile(sql.format("w"), read="bigquery", write="bigquery") == [sql.format("(w)")]


@pytest.mark.parametrize(
    "sql, read, write, parts",
    [
        # `"K"` is not `k` in PostgreSQL, nor `"a"` the name `"A"`
        ('SELECT DISTINCT ON (k) v AS "K" FROM t ORDER BY k LIMIT 1', "postgres", "redshift", ["PARTITION BY k "]),
        (
            'SELECT DISTINCT ON ("a") x AS "A", "a" AS "a" FROM t ORDER BY "a"',
            "postgres",
            "snowflake",
            ['PARTITION BY "a" ORDER BY "a"', 'WHERE _row_number = 1 ORDER BY "a"'],
        ),
        (
            'SELECT "A", "a" FROM t QUALIFY ROW_NUMBER() OVER (ORDER BY "a") = 1 ORDER BY "a"',
            "snowflake",
            "postgres",
            ['WHERE _w = 1 ORDER BY "a"'],
        ),
        ('SELECT * FROM (SELECT "A", "a" FROM t ORDER BY "a") AS s(x, y)', "postgres", "sqlite", ["ORDER BY y"]),
    ],
)
def test_quoted_names_stay_apart(sql: str, read: str, write: str, parts: list[str]) -> None:
    [out] = ferrosql.transpile(sql, read=read, write=write)

    assert all(part in out for part in parts), out


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT a AS x FROM t QUALIFY ROW_NUMBER() OVER (ORDER BY b) = 1 ORDER BY x + 1 LIMIT 5",
        "SELECT DISTINCT ON (a) a, b AS x FROM t ORDER BY a, x + 1 LIMIT 5",
        "SELECT DISTINCT a FROM t QUALIFY ROW_NUMBER() OVER (ORDER BY b) = 1 ORDER BY b LIMIT 2",
        # a column `i` of the table, or the alias
        "SELECT id, j AS i FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) = 1 ORDER BY i + 0 LIMIT 2",
    ],
)
def test_a_limit_stays_with_an_order_which_cannot_move(sql: str) -> None:
    [out] = ferrosql.transpile(sql, read="duckdb", write="tsql", unsupported_level=ferrosql.ErrorLevel.IGNORE)
    inside, outside = out.split("FROM (", 1)[1].rsplit(") AS _t ", 1)

    assert " TOP " in inside and " TOP " not in out.split("FROM (", 1)[0], out
    assert "ORDER BY" not in outside, out
    with pytest.raises(UnsupportedError):
        ferrosql.transpile(sql, read="duckdb", write="tsql", unsupported_level=ferrosql.ErrorLevel.RAISE)


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT DISTINCT ON (a) * FROM t QUALIFY ROW_NUMBER() OVER (PARTITION BY a ORDER BY b) = 1 ORDER BY a, b",
        "SELECT DISTINCT a FROM t QUALIFY ROW_NUMBER() OVER (PARTITION BY a ORDER BY b) <= 2 ORDER BY -a",
        "SELECT DISTINCT a FROM t QUALIFY ROW_NUMBER() OVER (PARTITION BY a ORDER BY b) <= 2 ORDER BY b",
        'SELECT a FROM t QUALIFY ROW_NUMBER() OVER (PARTITION BY a ORDER BY b) = 1 ORDER BY "all" LIMIT 2',
        "SELECT DISTINCT ON (a) b FROM t ORDER BY a DESC, b",
        "SELECT DISTINCT ON (a) b FROM t ORDER BY a DESC",
    ],
)
@pytest.mark.parametrize("write", ["postgres", "sqlite"])
def test_emulation_reads_each_sort_key(sql: str, write: str) -> None:
    rows = (
        'CREATE TABLE t (a INT, b INT, "all" INT)',
        "INSERT INTO t VALUES (1, 5, 3), (1, 6, 1), (2, 7, 2), (3, 4, 0)",
    )
    duck, lite = duckdb.connect(), sqlite3.connect(":memory:")
    for statement in rows:
        duck.execute(statement)
        lite.execute(statement)
    want = duck.execute(sql).fetchall()
    [out] = ferrosql.transpile(sql, read="duckdb", write=write)
    got = (lite if write == "sqlite" else duck).execute(out).fetchall()
    if "ORDER BY b" in sql and "DISTINCT a" in sql:  # `b` is not selected: any order
        got, want = sorted(got), sorted(want)

    assert [tuple(row[: len(want[0])]) for row in got] == want, out


def test_an_order_left_before_a_moved_distinct_is_reported() -> None:
    sql = "SELECT DISTINCT t.j FROM t QUALIFY row_number() OVER (PARTITION BY j ORDER BY id) <= 2 ORDER BY j, t.id"

    with pytest.raises(UnsupportedError):
        ferrosql.transpile(sql, read="duckdb", write="sqlite", unsupported_level=ferrosql.ErrorLevel.RAISE)


def seconds(run) -> float:
    start = time.process_time()  # a busy machine must not count
    run()
    return time.process_time() - start


def test_typing_the_keys_of_many_joins_is_linear() -> None:
    joins = " ".join(f"LEFT JOIN (SELECT DISTINCT k FROM t{i}) AS s{i} ON a.k = s{i}.k" for i in range(200))
    schema = {"a": {"k": "INT"}, **{f"t{i}": {"k": "INT"} for i in range(200)}}

    def run() -> None:
        assert "JOIN" not in optimized(f"SELECT a.k FROM a {joins}", schema)

    # 30 ms; typed once for each join it took 6 s
    assert seconds(run) < 3


@pytest.mark.parametrize("join", ["JOIN", "LEFT JOIN"])
def test_a_comma_is_not_merged_before_an_outer_join(join: str) -> None:
    con = duckdb.connect()
    for table, values in [("a", "(1), (2)"), ("b", "(2)"), ("c", "(1), (2)"), ("d", "(2), (3)")]:
        con.execute(f"CREATE TABLE {table} (id INT); INSERT INTO {table} VALUES {values}")
    sql = (
        "SELECT s.aid, c.id FROM (SELECT a.id AS aid, d.id AS did FROM a, b RIGHT JOIN d ON b.id = d.id) AS s "
        f"{join} c ON s.aid = c.id"
    )
    out = optimized(sql, {table: {"id": "INT"} for table in "abcd"})

    # DuckDB also reads the merged form, PostgreSQL does not see `a` there
    assert 'AS "s"' in out, out
    assert sorted(con.execute(out).fetchall(), key=repr) == sorted(con.execute(sql).fetchall(), key=repr), out


@pytest.mark.parametrize("name", ["__tmp1", "__TMP2"])
def test_a_generated_pipe_cte_takes_no_name_the_statement_reads(name: str) -> None:
    db = sqlite3.connect(":memory:")
    db.execute("CREATE TABLE t (i INT)")
    db.execute(f"CREATE TABLE {name} (i INT)")
    db.execute("INSERT INTO t VALUES (1)")
    sql = f"FROM t |> LIMIT 1 |> WHERE EXISTS (SELECT 1 FROM {name}) |> LIMIT 1 |> WHERE i > 0"
    [out] = ferrosql.transpile(sql, read="databricks", write="sqlite")

    assert db.execute(out).fetchall() == [], out


def test_lineage_over_union_by_name_is_linear_in_the_columns() -> None:
    left, right = (", ".join(f"{name}{i}" for i in range(8000)) for name in "ac")
    sql = f"SELECT {left} FROM t UNION ALL BY NAME SELECT {right} FROM u"

    # 60 ms; quadratic it took 7 s
    assert seconds(lambda: lineage("a1", sql, {}, dialect="duckdb")) < 2


@pytest.mark.parametrize(
    "sql, want",
    [
        (
            "CAST('2024-01-01' AS DATE) + 1 - CURRENT_DATE",
            "DATEDIFF(DAY, CAST(GETDATE() AS DATE), DATEADD(DAY, 1, CAST('2024-01-01' AS DATE)))",
        ),
        (
            "CURRENT_DATE - (CAST('2024-01-01' AS DATE) - 1)",
            "DATEDIFF(DAY, (DATEADD(DAY, -1, CAST('2024-01-01' AS DATE))), CAST(GETDATE() AS DATE))",
        ),
    ],
)
def test_days_on_either_side_of_a_date_difference_are_added_by_tsql(sql: str, want: str) -> None:
    for write in ("tsql", "fabric"):
        assert ferrosql.transpile(f"SELECT {sql}", read="postgres", write=write) == [f"SELECT {want}"]


@pytest.mark.parametrize(
    "expression", ["(1e0 / 0.5) / 3", "7 / (1e0 / 0.5)", "(6e0 / 2e0) / 2", "(1e0 / 4) / 3", "(3e0 / 2) / 2"]
)
def test_a_folded_float_division_stays_a_float(expression: str) -> None:
    db = sqlite3.connect(":memory:")
    sql = f"SELECT {expression} AS r"
    out = optimize(sql, dialect="sqlite").sql("sqlite")

    assert db.execute(out).fetchall() == db.execute(sql).fetchall(), out


@pytest.mark.parametrize("expression", ["a * (b * c * d)", "a + (b + c + d)", "a * (b * d * c * d)"])
def test_a_wider_type_further_right_keeps_the_parentheses(expression: str) -> None:
    con = duckdb.connect()
    con.execute("CREATE TABLE t (a SMALLINT, b SMALLINT, c BIGINT, d SMALLINT)")
    con.execute("INSERT INTO t VALUES (30000, 30000, -29999, 1), (1000, 1000, 1, 1)")
    sql = f"SELECT {expression} AS r FROM t"
    out = optimized(sql, {"t": {"a": "SMALLINT", "b": "SMALLINT", "c": "BIGINT", "d": "SMALLINT"}})

    assert con.execute(out).fetchall() == con.execute(sql).fetchall(), out


def test_simplifying_many_unrelated_conditions_is_linear() -> None:
    where = " AND ".join(f"a{i} > b{i}" for i in range(4000))
    query = ferrosql.parse_one(f"SELECT * FROM t WHERE {where}")

    # 25 ms; comparing every pair it took 2.5 s
    assert seconds(lambda: simplify(query)) < 1


@pytest.mark.parametrize(
    "sql, order",
    [
        ('SELECT DISTINCT ON (t.a) t.a AS "a", t.b AS "b" FROM t ORDER BY t.a, t.b + 1', '"a", _order'),
        ('SELECT DISTINCT ON ("a") "a", "b" FROM t ORDER BY "a", "b" + 1', '"a", "b" + 1'),
        ("SELECT DISTINCT ON (t.a) t.a, t.b FROM t ORDER BY t.a, t.b + 1", "a, b + 1"),
    ],
)
def test_a_moved_sort_key_is_quoted_like_the_output_it_reads(sql: str, order: str) -> None:
    # Snowflake reads `b` as `"B"`
    assert ferrosql.transpile(sql, read="postgres", write="snowflake")[0].endswith(f" ORDER BY {order}")


@pytest.mark.parametrize(
    "sql",
    [
        # SEMI / ANTI joins must stay correct across CTE merging, subquery elimination, and join reordering
        "WITH c AS (SELECT id FROM t WHERE id IS NOT NULL) SELECT a.id FROM a SEMI JOIN c ON a.id = c.id",
        "WITH c AS (SELECT id FROM t WHERE id IS NOT NULL) SELECT a.id FROM a ANTI JOIN c ON a.id = c.id",
        "SELECT a.id FROM a SEMI JOIN (SELECT id FROM t WHERE id IS NOT NULL) AS q ON a.id = q.id",
        "SELECT a.id FROM a ANTI JOIN (SELECT id FROM t WHERE id IS NOT NULL) AS q ON a.id = q.id",
        # ANY / ALL in join condition must not trigger join elimination or null-propagation drop
        "SELECT a.id FROM a LEFT JOIN (SELECT DISTINCT id FROM c) AS q ON a.id = ANY (SELECT id FROM c)",
        # GROUPING SETS / ROLLUP / CUBE and UDTFs are not guaranteed unique outputs
        "SELECT a.id FROM a LEFT JOIN (SELECT id FROM c GROUP BY GROUPING SETS ((id), ())) AS q ON a.id = q.id",
        "SELECT a.id FROM a LEFT JOIN (SELECT id FROM c GROUP BY ROLLUP (id)) AS q ON a.id = q.id",
        "SELECT a.id FROM a LEFT JOIN (SELECT id FROM c GROUP BY CUBE (id)) AS q ON a.id = q.id",
        "SELECT a.id FROM a LEFT JOIN (SELECT unnest([id, id]) AS id FROM c) AS q ON a.id = q.id",
        # Correlated derived tables / aggregates in HAVING, QUALIFY, and Window must not break
        "SELECT a.id FROM a WHERE EXISTS (SELECT 1 FROM c HAVING count(*) > 0 AND a.id > 0)",
        "SELECT a.id FROM a WHERE a.id IN (SELECT id FROM c QUALIFY row_number() OVER (ORDER BY id) <= 2)",
        "SELECT a.id FROM a WHERE a.id IN (SELECT unnest([id, id]) FROM c)",
        # Nondeterministic CASE must not collapse
        "SELECT CASE WHEN random() >= 0 THEN 1 ELSE 0 END AS r FROM a",
        # ARRAY_ANY on empty array is FALSE (not TRUE)
        "SELECT list_bool_or([]) AS r",
    ],
)
def test_v1_optimizer_and_executor_fixes(sql: str) -> None:
    con = duckdb.connect()
    con.execute("CREATE TABLE a (id INT); INSERT INTO a VALUES (1), (2), (3)")
    con.execute("CREATE TABLE c (id INT); INSERT INTO c VALUES (2), (2), (4)")
    con.execute("CREATE TABLE t (id INT); INSERT INTO t VALUES (2), (NULL)")
    schema = {table: {"id": "INT"} for table in ("a", "c", "t")}
    out = optimized(sql, schema)
    want = sorted(map(repr, con.execute(sql).fetchall()))
    got = sorted(map(repr, con.execute(out).fetchall()))
    assert got == want, f"{sql}\n-> {out}\nwant {want}\ngot  {got}"


def test_array_any_on_empty_array_is_false() -> None:
    con = duckdb.connect()
    out = ferrosql.transpile("SELECT ARRAY_ANY([], x -> x > 0)", read="spark", write="duckdb")[0]
    assert "ARRAY_SIZE" not in out and "len(" not in out, out
    assert con.execute(out).fetchall() == [(False,)]


def test_limit_1_percent_and_with_ties_are_not_eliminated() -> None:
    # A join whose RHS is `LIMIT 1 PERCENT` or `WITH TIES` can return > 1 row and must not be dropped.
    for limit in ["LIMIT 1 PERCENT", "LIMIT 1 WITH TIES"]:
        sql = f"SELECT a.id FROM a LEFT JOIN (SELECT id FROM c ORDER BY id {limit}) AS q ON a.id = q.id"
        out = optimize(ferrosql.parse_one(sql, "duckdb"), schema={"a": {"id": "INT"}, "c": {"id": "INT"}}, dialect="duckdb").sql("duckdb")
        assert "JOIN" in out, f"{limit} -> {out}"


def test_sub_equality_simplification_preserves_float_precision() -> None:
    con = duckdb.connect()
    con.execute("CREATE TABLE f (d DOUBLE); INSERT INTO f VALUES (0.3), (1e16), (NULL)")
    sql = "SELECT d FROM f WHERE d - 0.1 = 0.2"
    out = optimized(sql, {"f": {"d": "DOUBLE"}})
    assert con.execute(out).fetchall() == con.execute(sql).fetchall(), out


