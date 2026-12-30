"""Issues #11 to #14: where sqlglot drops comments or writes SQL the target cannot read (docs/fixes.md)."""

from __future__ import annotations

import logging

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


def _pg(sql: str, read: str = "postgres") -> str:
    return ferrosql.transpile(sql, read=read, write="postgres", unsupported_level=ferrosql.ErrorLevel.RAISE)[0]


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT SUM(b) FROM t GROUP BY ALL a",
        "SELECT SUM(b) FROM t GROUP BY ALL a, c",
        "SELECT SUM(b) FROM t GROUP BY ALL ROLLUP (a)",
        "SELECT SUM(b) FROM t GROUP BY ALL CUBE (a)",
        "SELECT SUM(b) FROM t GROUP BY ALL GROUPING SETS (a)",
        "SELECT * FROM current_date",
        "SELECT * FROM current_user",
        "SELECT * FROM current_timestamp AS d(x)",
        "SELECT * FROM user",
        "GRANT SELECT ON t TO CURRENT_USER",
        "GRANT SELECT ON t TO SESSION_USER",
        "REVOKE SELECT ON t FROM CURRENT_ROLE",
        "SELECT user FROM t WHERE user = 'x'",
        "CREATE FUNCTION f(INOUT a INT) RETURN a + 1",
        "CREATE FUNCTION f(a INT, OUT b INT) RETURN a",
    ],
)
def test_valid_postgresql_stays_as_written(sql: str) -> None:
    assert _pg(sql) == sql


@pytest.mark.parametrize("read", ["sqlite", "snowflake", "tsql", "mysql"])
def test_limit_all_is_not_a_column(read: str) -> None:
    assert _pg("SELECT a FROM t LIMIT ALL", read).endswith(" LIMIT ALL")


@pytest.mark.parametrize("read", ["spark", "databricks"])
@pytest.mark.parametrize(
    ("sql", "written"),
    [
        ("SELECT user FROM t", 'SELECT "user" FROM t'),
        ("SELECT USER, t.user FROM t WHERE user = 'x'", 'SELECT "user", t.user FROM t WHERE "user" = \'x\''),
        ("UPDATE t SET user = 'y'", 'UPDATE t SET "user" = \'y\''),
        ("INSERT INTO s (user) SELECT user FROM t", 'INSERT INTO s ("user") SELECT "user" FROM t'),
        (
            "CREATE FUNCTION f(user STRING) RETURNS STRING RETURN user",
            'CREATE FUNCTION f("user" TEXT) RETURNS TEXT RETURN user',
        ),
        ("SELECT user.user FROM t AS user", 'SELECT "user".user FROM t AS "user"'),
        ("SELECT * FROM current_date", 'SELECT * FROM "current_date"'),
    ],
)
def test_user_is_a_column_in_spark(read: str, sql: str, written: str) -> None:
    assert _pg(sql, read) == written


@pytest.mark.parametrize(
    ("sql", "read", "write"),
    [
        ("SELECT user FROM t", "hive", "postgres"),
        ("SELECT localtime FROM t", "oracle", "postgres"),
        ("SELECT a FROM t ORDER BY ALL", "databricks", "postgres"),
        ("CREATE FUNCTION IF NOT EXISTS f() RETURNS INT RETURN 1", "databricks", "postgres"),
        ("CREATE FUNCTION f(a INT, b INT DEFAULT a) RETURNS INT RETURN b", "databricks", "postgres"),
        ("CREATE FUNCTION f(a INT, b INT DEFAULT a + 1) RETURNS INT RETURN b", "databricks", "duckdb"),
        ("SELECT EXPLODE_OUTER(a) AS e FROM t", "databricks", "duckdb"),
        ("SELECT EXPLODE_OUTER(a) FROM t", "databricks", "duckdb"),
        ("SELECT EXPLODE(MAP(1, 2)) FROM t", "databricks", "duckdb"),
        ("SELECT INLINE_OUTER(xs) FROM t", "databricks", "duckdb"),
        ("SELECT x FROM t LATERAL VIEW INLINE_OUTER(xs) i AS x", "databricks", "duckdb"),
        ("SELECT POSEXPLODE_OUTER(a) FROM t", "databricks", "duckdb"),
    ],
)
def test_what_cannot_be_written_is_reported(sql: str, read: str, write: str) -> None:
    with pytest.raises(UnsupportedError):
        ferrosql.transpile(sql, read=read, write=write, unsupported_level=ferrosql.ErrorLevel.RAISE)


def test_assumed_list_warns_once_and_not_when_ignored(caplog, monkeypatch):
    # the parity tests of the same process turn logging off
    monkeypatch.setattr(logging.root.manager, "disable", 0)
    monkeypatch.setattr(logging.getLogger("sqlglot"), "disabled", False)
    caplog.set_level(logging.WARNING, logger="sqlglot")
    sql = "SELECT x[1], x[2], x[3] FROM t"

    def warnings(**options):
        caplog.clear()
        ferrosql.transpile(sql, "duckdb", "databricks", **options)
        return [record.message for record in caplog.records if record.levelname == "WARNING"]

    assert warnings() == ["Assumed a list and shifted its index"]
    assert warnings(unsupported_level=ferrosql.ErrorLevel.IGNORE) == []


@pytest.mark.parametrize(
    ("read", "sql", "written"),
    [
        (
            "databricks",
            "INSERT INTO ev (localtime) SELECT localtime FROM src",
            'INSERT INTO ev ("localtime") SELECT "localtime" FROM src',
        ),
        (
            "databricks",
            "CREATE FUNCTION f(localtime STRING) RETURNS STRING RETURN localtime",
            'CREATE FUNCTION f("localtime" TEXT) RETURNS TEXT RETURN localtime',
        ),
        ("tsql", "SELECT localtime, current_schema FROM t", 'SELECT "localtime", "current_schema" FROM t'),
        ("snowflake", "SELECT session_user FROM t", 'SELECT "session_user" FROM t'),
        ("mysql", "SELECT user", 'SELECT "user"'),
        ("duckdb", "SELECT user FROM t", 'SELECT "user" FROM t'),
        ("trino", "SELECT user FROM t", 'SELECT "user" FROM t'),
        # read as a value by the source, when no column can have the name
        ("databricks", "SELECT user", "SELECT user"),
        ("databricks", "INSERT INTO l VALUES (user)", "INSERT INTO l VALUES (user)"),
        ("databricks", "SELECT * FROM (SELECT user) AS d", "SELECT * FROM (SELECT user) AS d"),
        ("databricks", "WITH c AS (SELECT user) SELECT * FROM c", "WITH c AS (SELECT user) SELECT * FROM c"),
        (
            "databricks",
            "CREATE FUNCTION f(a STRING) RETURNS STRING RETURN user",
            "CREATE FUNCTION f(a TEXT) RETURNS TEXT RETURN user",
        ),
        ("duckdb", "SELECT user", "SELECT user"),
        # reserved in the source, so never a column there
        ("tsql", "SELECT user FROM t", "SELECT user FROM t"),
        # and where one can
        ("databricks", "SELECT (SELECT user) FROM t", 'SELECT (SELECT "user") FROM t'),
        ("databricks", "DELETE FROM t WHERE user = 'x'", 'DELETE FROM t WHERE "user" = \'x\''),
        (
            "databricks",
            "SELECT 1 FROM a JOIN b ON user = b.u",
            'SELECT 1 FROM a JOIN b ON "user" = b.u',
        ),
        (
            "databricks",
            "SELECT user FROM t UNION ALL SELECT user FROM u ORDER BY user",
            'SELECT "user" FROM t UNION ALL SELECT "user" FROM u ORDER BY "user" NULLS FIRST',
        ),
        ("databricks", "SELECT * FROM t CROSS JOIN f(user)", 'SELECT * FROM t CROSS JOIN F("user")'),
        (
            "databricks",
            "SELECT * FROM t CROSS JOIN (SELECT user) AS d",
            "SELECT * FROM t CROSS JOIN (SELECT user) AS d",
        ),
        ("databricks", "SELECT 1 AS user ORDER BY user", 'SELECT 1 AS "user" ORDER BY "user" NULLS FIRST'),
        (
            "databricks",
            "ALTER TABLE t ADD CONSTRAINT c CHECK (user <> 'x')",
            "ALTER TABLE t ADD CONSTRAINT c CHECK (\"user\" <> 'x')",
        ),
        ("databricks", "ALTER TABLE t ALTER COLUMN a SET DEFAULT user", "ALTER TABLE t ALTER COLUMN a SET DEFAULT user"),
        ("duckdb", "CREATE INDEX i ON t(user)", 'CREATE INDEX i ON t("user")'),
        ("databricks", "SELECT default FROM t", 'SELECT "default" FROM t'),
        ("trino", "INSERT INTO t VALUES (1, default)", "INSERT INTO t VALUES (1, default)"),
        ("trino", "UPDATE t SET a = default", "UPDATE t SET a = default"),
        ("postgres", "CREATE FUNCTION f(a TEXT DEFAULT user) RETURNS TEXT RETURN a", None),
        ("postgres", "CREATE FUNCTION f(a TEXT DEFAULT current_role) RETURNS TEXT RETURN a", None),
        ("databricks", "CREATE FUNCTION f(a STRING DEFAULT user) RETURNS STRING RETURN a", None),
    ],
)
def test_value_words_by_source(read: str, sql: str, written: str | None) -> None:
    out = _pg(sql, read)
    if written is None:
        assert "default user" in out.lower() or "default current_role" in out.lower()
    else:
        assert out == written


def test_a_part_of_a_query_reads_user_as_a_column() -> None:
    query = ferrosql.select("a").from_("t").where("user = 'x'", dialect="databricks")
    assert query.sql("postgres") == "SELECT a FROM t WHERE \"user\" = 'x'"


SET_OPERATIONS = [
    "UNION", "UNION ALL", "UNION DISTINCT", "EXCEPT", "EXCEPT ALL", "EXCEPT DISTINCT",
    "INTERSECT", "INTERSECT ALL", "MINUS", "UNION BY NAME", "UNION ALL BY NAME",
]
SET_QUERIES = [
    "SELECT 1 {} SELECT 2",
    "SELECT 1 {} (SELECT 2)",
    "(SELECT 1) {} (SELECT 2)",
    "WITH a AS (SELECT 1 {} SELECT 2) SELECT * FROM a",
    "SELECT * FROM (SELECT 1 {} SELECT 2) AS t",
]


@pytest.mark.parametrize("dialect", ["", "databricks", "spark", "duckdb", "postgres", "snowflake", "bigquery", "tsql"])
def test_a_comment_next_to_a_set_operator_stays(dialect):
    sqlglot = ferrosql
    failed = []
    for operation in SET_OPERATIONS:
        words = operation.split()
        for query in SET_QUERIES:
            left, right = query.split("{}")
            try:
                statements = sqlglot.transpile(left + operation + right, read=dialect, write=dialect)
            except (sqlglot.errors.ParseError, sqlglot.errors.TokenError):
                continue
            if len(statements) > 1:  # no set operator there: T-SQL reads `SELECT 1 AS MINUS; SELECT 2`
                continue
            # a comment before the operator, after each of its words
            pieces = [left.rstrip(), *words, right.lstrip()]
            for gap in range(1, len(pieces)):
                for comment in (" /* c */ ", "\n-- c\n"):
                    sql = " ".join(pieces[:gap]) + comment + " ".join(pieces[gap:])
                    for pretty in (False, True):
                        once = sqlglot.transpile(sql, read=dialect, write=dialect, pretty=pretty)[0]
                        twice = sqlglot.transpile(once, read=dialect, write=dialect, pretty=pretty)[0]
                        if once.count("/* c */") != 1 or twice != once:
                            failed.append((sql, pretty, once, twice))
    assert not failed, f"{len(failed)} of them, first: {failed[:3]}"


ROUTINE = "CREATE FUNCTION f(a INT) RETURNS INT {}RETURN a"


@pytest.mark.parametrize(
    "clauses, written",
    [
        ("READS SQL DATA ", ""),
        ("MODIFIES SQL DATA ", ""),
        ("CONTAINS SQL ", ""),
        ("NO SQL ", ""),
        ("SQL SECURITY DEFINER ", "SECURITY DEFINER "),
        ("SQL SECURITY INVOKER ", "SECURITY INVOKER "),
        ("LANGUAGE SQL CONTAINS SQL ", "LANGUAGE SQL "),
        ("DETERMINISTIC ", "IMMUTABLE "),
        ("NOT DETERMINISTIC ", "VOLATILE "),
        ("READS SQL DATA DETERMINISTIC ", "STABLE "),
    ],
)
def test_routine_characteristics_for_postgres(clauses, written):
    assert _to(ROUTINE.format(clauses), "postgres") == ROUTINE.format(written)


def test_a_deterministic_function_which_reads_a_table_is_stable():
    sql = "CREATE FUNCTION f() RETURNS INT DETERMINISTIC RETURN (SELECT MAX(x) FROM t)"
    assert " STABLE " in _to(sql, "postgres")
    # PostgreSQL's own word stays
    sql = "CREATE FUNCTION f() RETURNS INT IMMUTABLE RETURN (SELECT MAX(x) FROM t)"
    assert ferrosql.transpile(sql, read="postgres", write="postgres") == [sql]


@pytest.mark.parametrize(
    "sql, expected",
    [
        ("SELECT f(a).b FROM t", "SELECT (F(a)).b FROM t"),
        ("SELECT s.f(a).b FROM t", "SELECT (s.f(a)).b FROM t"),
        ("SELECT CAST(a AS ARRAY<INT>)[0] FROM t", "SELECT (CAST(a AS INT[]))[1] FROM t"),
        ("SELECT ARRAY(xs, ys)[0][1] FROM t", "SELECT (ARRAY[xs, ys])[1][2] FROM t"),
        ("SELECT SPLIT(a, ',')[0] FROM t", "SELECT (REGEXP_SPLIT_TO_ARRAY(a, ','))[1] FROM t"),
        ("SELECT SPLIT(a, ',', -1) FROM t", "SELECT REGEXP_SPLIT_TO_ARRAY(a, ',') FROM t"),
        ("SELECT a.b.c, xs[0].y FROM t", "SELECT a.b.c, xs[1].y FROM t"),
        (
            "SELECT COLLECT_LIST(n)[0] FROM t",
            "SELECT (ARRAY_AGG(n) FILTER(WHERE n IS NOT NULL))[1] FROM t",
        ),
    ],
)
def test_a_field_or_index_of_an_expression_is_parenthesized_for_postgres(sql, expected):
    assert _to(sql, "postgres") == expected


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT MAP('a', 1) FROM t",
        "SELECT MAP('a', 1)[b] FROM t",
        "SELECT MAP_KEYS(m) FROM t",
        "SELECT COALESCE(xs, ys)[0] FROM t",
        "SELECT CASE WHEN a THEN xs ELSE ys END[0] FROM t",
        "SELECT f(a)[i] FROM t",
        "SELECT COLLECT_LIST(xs)[0][i] FROM t",
        "SELECT f(a)[0].b FROM t",
        "SELECT (SELECT xs FROM t)[0]",
        "SELECT MAP_VALUES(m) FROM t",
        "SELECT STR_TO_MAP(a) FROM t",
        "SELECT MAP_CONTAINS_KEY(m, 1) FROM t",
        "CREATE FUNCTION f(a INT) RETURNS INT LANGUAGE PYTHON AS $$return a$$",
    ],
)
def test_what_postgres_lacks_is_unsupported(sql):
    with pytest.raises(UnsupportedError):
        _to(sql, "postgres")


@pytest.mark.parametrize(
    "sql, read, write, kept",
    [
        ("SELECT MAP_FROM_ENTRIES(xs) AS x FROM t", "databricks", "postgres", "MAP_FROM_ENTRIES(xs)"),
        ("SELECT MAP_FROM_ENTRIES(xs) AS x FROM t", "databricks", "redshift", "MAP_FROM_ENTRIES(xs)"),
        ("SELECT FILTER('a', 1) AS x FROM t", "athena", "bigquery", "FILTER('a', 1)"),
        ("SELECT b'ab' AS x FROM t", "bigquery", "trino", "BYTE_STRING('ab')"),
        ("SELECT a!b AS x FROM t", "snowflake", "postgres", "a!b"),
        ("SELECT a IN UNNEST(b) AS x FROM t", "bigquery", "redshift", "UNNEST(b)"),
        ("SELECT * FROM t LATERAL VIEW EXPLODE(x) y AS z", "spark", "redshift", "EXPLODE(x)"),
        ("SELECT SPLIT_PART(a, ',', 1) AS x FROM t", "bigquery", "tsql", "SPLIT_PART(a, ',', 1)"),
    ],
)
def test_an_unsupported_expression_leaves_no_gap(sql, read, write, kept):
    out = ferrosql.transpile(sql, read=read, write=write)[0]
    assert kept in out and "SELECT AS" not in " ".join(out.split()), out
    with pytest.raises(UnsupportedError):
        ferrosql.transpile(sql, read=read, write=write, unsupported_level=ferrosql.ErrorLevel.RAISE)


@pytest.mark.parametrize(
    "databricks, duck",
    [
        ("t VERSION AS OF 3", "t AT (VERSION => 3)"),
        ("t TIMESTAMP AS OF '2026-01-01'", "t AT (TIMESTAMP => '2026-01-01')"),
        ("t FOR VERSION AS OF 3", "t AT (VERSION => 3)"),
        ("t FOR SYSTEM_VERSION AS OF 3", "t AT (VERSION => 3)"),
        ("t FOR TIMESTAMP AS OF '2026-01-01'", "t AT (TIMESTAMP => '2026-01-01')"),
        ("t FOR SYSTEM_TIME AS OF '2026-01-01'", "t AT (TIMESTAMP => '2026-01-01')"),
        ("t@v3", "t AT (VERSION => 3)"),
        ("db.t@v3 AS x", "db.t AS x AT (VERSION => 3)"),
        ("t@20190102030405006", "t AT (TIMESTAMP => '2019-01-02 03:04:05.006')"),
        ("t VERSION AS OF 3 x", "t AS x AT (VERSION => 3)"),
        ("t@v3 x JOIN u VERSION AS OF 4 AS y USING (a)", "t AS x AT (VERSION => 3) JOIN u AS y AT (VERSION => 4) USING (a)"),
    ],
)
def test_time_travel_between_databricks_and_duckdb(databricks, duck):
    sql = f"SELECT * FROM {databricks}"
    assert _to(sql, "duckdb") == f"SELECT * FROM {duck}"
    # the way back says the same
    back = ferrosql.transpile(f"SELECT * FROM {duck}", read="duckdb", write="databricks")[0]
    assert back == _to(sql, "databricks")
    assert _to(back, "duckdb") == f"SELECT * FROM {duck}"
    assert " AT (" not in back


def test_a_comment_after_time_travel_is_kept():
    for read, write, clause in [("databricks", "duckdb", "@v3"), ("duckdb", "databricks", " AT (VERSION => 3)")]:
        assert "/* why */" in ferrosql.transpile(f"SELECT * FROM t{clause} -- why", read=read, write=write)[0]


def test_postgres_keeps_a_number_and_its_own_index():
    assert ferrosql.transpile("SELECT @1.5", read="duckdb", write="postgres") == ["SELECT ABS(1.5)"]
    sql = "SELECT (F(a))[1], (F(a))[i] FROM t"
    level = ferrosql.ErrorLevel.RAISE
    assert ferrosql.transpile(sql, read="postgres", write="postgres", unsupported_level=level) == [sql]


@pytest.mark.parametrize("call", ["COLLECT_LIST(xs)", "ARRAY(xs, xs)"])
def test_both_indexes_of_a_list_of_lists_are_shifted_for_duckdb(call):
    sql = _to(f"SELECT {call}[0][1] FROM t", "duckdb")
    assert _rows("CREATE TABLE t AS SELECT [5, 6] AS xs", sql) == [(6,)]


def test_an_at_sign_elsewhere_is_no_version():
    for sql in ["SELECT * FROM t @ v3", "SELECT * FROM t@w"]:
        assert "VERSION" not in ferrosql.transpile(sql, read="databricks", write="databricks")[0]


TABLE = "CREATE TABLE t AS SELECT {'x': 1, 'y': {'z': 2}} AS col"


@pytest.mark.parametrize(
    "sql, rows",
    [
        ("SELECT s.col.* FROM t AS s", [(1, {"z": 2})]),
        ("SELECT t.col.* FROM t", [(1, {"z": 2})]),
        ("SELECT s.col.y.* FROM t AS s", [(2,)]),
        ("SELECT col.* FROM t", [(1, {"z": 2})]),
        ("SELECT s.* FROM t AS s", [({"x": 1, "y": {"z": 2}},)]),
        ("SELECT (SELECT COUNT(*) FROM (SELECT s.col.*)) FROM t AS s", [(1,)]),
    ],
)
def test_a_star_over_a_struct_runs_in_duckdb(sql, rows):
    assert _rows(TABLE, _to(sql, "duckdb")) == rows


@pytest.mark.parametrize("sql", ["SELECT col.y.* FROM t", "SELECT a.b.* FROM t AS s", "SELECT s.col.* EXCEPT (x) FROM t AS s"])
def test_a_star_over_a_struct_of_an_unknown_relation_is_unsupported(sql):
    with pytest.raises(UnsupportedError):
        _to(sql, "duckdb")


def test_a_star_of_a_qualified_table_is_not_a_struct():
    assert _to("SELECT db.t.* FROM db.t", "duckdb") == "SELECT db.t.* FROM db.t"
