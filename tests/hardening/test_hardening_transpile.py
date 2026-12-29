"""Issues #11 to #14: where sqlglot drops comments or writes SQL the target cannot read (docs/fixes.md)."""

from __future__ import annotations

import duckdb
import pytest

import ferrosql
from ferrosql.errors import UnsupportedError


def _to(sql: str, write: str) -> str:
    return ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ferrosql.ErrorLevel.RAISE)[0]


def _rows(*statements: str) -> list[tuple]:
    con = duckdb.connect(":memory:")
    for statement in statements:
        rows = con.execute(statement).fetchall()
    return sorted(rows, key=repr)


@pytest.mark.parametrize(
    "sql",
    [
        "WITH a AS (/* why */ SELECT 1 AS x) SELECT x FROM a",
        "SELECT 1 WHERE 1 IN (/* why */ SELECT 1)",
        "SELECT x FROM (/* why */ SELECT 1 AS x) AS t",
        "SELECT 1 WHERE EXISTS(/* why */ SELECT 1)",
        "SELECT (/* why */ SELECT 1) AS y",
        "SELECT 1 WHERE 1 > ALL (/* why */ SELECT 1)",
        "SELECT ARRAY(/* why */ SELECT 1)",
        "INSERT INTO t (/* why */ SELECT 1)",
        "CREATE TABLE t AS (/* why */ SELECT 1 AS x)",
        "SELECT * FROM u CROSS JOIN LATERAL (/* why */ SELECT u.x) AS l",
        "(/* why */ SELECT 1) UNION (/* why */ SELECT 2)",
        "WITH a AS (\n-- why\nWITH b AS (SELECT 1 AS x) SELECT x FROM b) SELECT x FROM a",
    ],
)
@pytest.mark.parametrize("dialect", ["duckdb", "databricks"])
def test_comment_after_the_parenthesis_of_a_query_stays(dialect: str, sql: str) -> None:
    once = ferrosql.transpile(sql, read=dialect, write=dialect)[0]
    assert once.count("why") == sql.count("why")
    assert ferrosql.transpile(once, read=dialect, write=dialect) == [once]


JOINED = (
    "CREATE TABLE a AS SELECT * FROM (VALUES (1, 1), (2, 2), (NULL, 3)) AS v(id, x)",
    "CREATE TABLE b AS SELECT * FROM (VALUES (1, 10), (3, 30), (NULL, 40)) AS v(id, y)",
)


@pytest.mark.parametrize(
    ("condition", "rows"),
    [("ON a.id = b.id", [(1, 1, 1, 10)]), ("USING (id)", [(1, 1, 10)])],
)
def test_cross_join_with_a_condition_is_an_inner_join(condition: str, rows: list[tuple]) -> None:
    sql = f"SELECT * FROM a CROSS JOIN b {condition}"
    assert _rows(*JOINED, _to(sql, "duckdb")) == rows
    assert _to(sql, "postgres") == f"SELECT * FROM a JOIN b {condition}"
    assert _to(sql, "databricks") == sql


def test_function_parameter_default() -> None:
    sql = "CREATE FUNCTION f(a STRING, b STRING DEFAULT '_') RETURNS STRING RETURN a || b"
    assert _rows(_to(sql, "duckdb"), "SELECT f('x'), f('x', 'y')") == [("x_", "xy")]


def test_function_returning_a_query() -> None:
    sql = "CREATE FUNCTION f() RETURNS INT RETURN SELECT 1"
    assert _rows(_to(sql, "duckdb"), "SELECT f()") == [(1,)]


MAPS = (
    "CREATE TABLE t(i INT, m MAP(VARCHAR, INT), xs STRUCT(a VARCHAR, b INT)[])",
    "INSERT INTO t VALUES (1, MAP {'a': 1, 'b': NULL}, [{'a': 'p', 'b': 1}, NULL]), (2, MAP {}, []), (3, NULL, NULL)",
)
PAIRS = [(1, "a", 1), (1, "b", None)]
EMPTY = [(2, None, None), (3, None, None)]
STRUCTS = [(1, None, None), (1, "p", 1)]


@pytest.mark.parametrize(
    ("sql", "rows"),
    [
        ("SELECT i, EXPLODE(m) AS (k, v) FROM t", PAIRS),
        ("SELECT i, EXPLODE_OUTER(m) AS (k, v) FROM t", PAIRS + EMPTY),
        ("SELECT i, INLINE(xs) AS (k, v) FROM t", STRUCTS),
        ("SELECT i, INLINE_OUTER(xs) AS (k, v) FROM t", STRUCTS + EMPTY),
        ("SELECT i, INLINE(xs) FROM t", STRUCTS),
        ("SELECT i, POSEXPLODE(m) AS (p, k, v) FROM t", [(1, 0, "a", 1), (1, 1, "b", None)]),
        ("SELECT i, k, v FROM t LATERAL VIEW EXPLODE(m) x AS k, v", PAIRS),
        ("SELECT i, k, v FROM t LATERAL VIEW OUTER EXPLODE(m) x AS k, v", PAIRS + EMPTY),
        ("SELECT i, k, v FROM t, EXPLODE(t.m) AS x(k, v)", PAIRS),
        ("SELECT i, p, k FROM t LATERAL VIEW POSEXPLODE(m) x AS p, k, v", [(1, 0, "a"), (1, 1, "b")]),
    ],
)
def test_generators_with_several_aliases_run_on_duckdb(sql: str, rows: list[tuple]) -> None:
    assert _rows(*MAPS, _to(sql, "duckdb")) == sorted(rows, key=repr)


@pytest.mark.parametrize(
    ("sql", "written"),
    [
        (
            "CREATE FUNCTION f(a STRING, b STRING DEFAULT '_') RETURNS STRING RETURN a || b",
            "CREATE FUNCTION f(a TEXT, b TEXT DEFAULT '_') RETURNS TEXT RETURN a || b",
        ),
        ("CREATE FUNCTION f() RETURNS INT RETURN SELECT 1", "CREATE FUNCTION f() RETURNS INT RETURN (SELECT 1)"),
    ],
)
def test_postgresql_function_body(sql: str, written: str) -> None:
    assert _to(sql, "postgres") == written


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT EXPLODE(m) AS (k, v) FROM t",
        "SELECT * FROM EXPLODE(m) AS t(k, v)",
        "SELECT INLINE(xs) FROM t",
        "SELECT k FROM t LATERAL VIEW EXPLODE(m) x AS k, v",
        "SELECT CAST(ARRAY() AS ARRAY<STRUCT<a: STRING>>) AS x",
        "SELECT CAST(NULL AS MAP<STRING, INT>)",
        "CREATE TEMPORARY FUNCTION f() RETURNS INT RETURN 1",
        "CREATE FUNCTION f() RETURNS TABLE (x INT) RETURN SELECT 1",
        "SELECT * FROM t GROUP BY ALL",
        "SELECT a FROM t GROUP BY ALL WITH TOTALS",
        "SELECT my_function(a), SUM(b) FROM t GROUP BY ALL",
    ],
)
def test_what_postgresql_has_no_equivalent_for_is_reported(sql: str) -> None:
    with pytest.raises(UnsupportedError):
        _to(sql, "postgres")


@pytest.mark.parametrize(
    ("sql", "written"),
    [
        ("SELECT a, SUM(b) FROM t GROUP BY ALL", "SELECT a, SUM(b) FROM t GROUP BY 1"),
        ("SELECT SUM(b), a, 'x' FROM t GROUP BY ALL", "SELECT SUM(b), a, 'x' FROM t GROUP BY 2, 3"),
        ("SELECT SUM(b) FROM t GROUP BY ALL", "SELECT SUM(b) FROM t"),
        ("SELECT group FROM t", 'SELECT "group" FROM t'),
        ("SELECT t.order, x AS End FROM t", 'SELECT t.order, x AS "end" FROM t'),
        ("SELECT order FROM user", 'SELECT "order" FROM "user"'),
        ("SELECT user, current_user", "SELECT user, CURRENT_USER"),
    ],
)
def test_postgresql_group_by_all_and_reserved_words(sql: str, written: str) -> None:
    assert _to(sql, "postgres") == written
