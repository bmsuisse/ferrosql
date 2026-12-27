"""`ferrosql.sql(t"...")`, a ferrosql extra. `t()` evaluates the source of a t-string, so this file
parses on every Python and skips below 3.14."""

import datetime as dt
import enum
import sys
from decimal import Decimal

import pytest

import ferrosql
from ferrosql import exp

pytestmark = pytest.mark.skipif(sys.version_info < (3, 14), reason="t-strings need Python 3.14")

DIALECTS = ["databricks", "duckdb"]
HOSTILE = [
    "' OR '1'='1",
    "'; DROP TABLE t; --",
    "\\",
    "\\'",
    "\\\\' OR 1=1 --",
    "a\\' UNION SELECT 1 --",
    '"; DROP TABLE t; --',
    "`; DROP TABLE t; --",
    "*/ DROP TABLE t /*",
    "line\nbreak\r\t\x00end",
    "{x} ${x} :x @x ?",
    "__ferrosql0_name__",
    "$$ ; $$",
    "é ☃ ʼ ＇",
    "",
]


def t(source, **names):
    return eval("t" + repr(source), {}, names)


def literals(sql, dialect):
    """The string literals of the SQL, which must be a single statement."""
    (tree,) = ferrosql.parse(sql, dialect=dialect)
    return [node.this for node in tree.find_all(exp.Literal) if node.is_string]


@pytest.mark.parametrize("dialect", DIALECTS)
@pytest.mark.parametrize("value", HOSTILE)
def test_str_is_always_one_literal(value, dialect):
    query = ferrosql.sql(t("SELECT * FROM users WHERE name = {v} AND 1 = 1", v=value), dialect=dialect)
    written = query.sql(dialect)
    assert literals(written, dialect) == [value]
    assert ferrosql.parse_one(written, dialect=dialect).sql(dialect) == written


@pytest.mark.parametrize("value", HOSTILE)
def test_round_trip_in_every_dialect(value):
    for dialect in sorted(name for name, _ in ferrosql._dialects()):
        if dialect in ("prql", "dax"):
            continue
        written = ferrosql.sql(t("SELECT {v}", v=value), dialect=dialect).sql(dialect)
        assert literals(written, dialect) == [value], (dialect, written)


def test_database_reads_back_the_value():
    duckdb = pytest.importorskip("duckdb")
    for value in (v for v in HOSTILE if "\x00" not in v):
        query = ferrosql.sql(t("SELECT {v} AS v", v=value), dialect="duckdb")
        assert duckdb.sql(query.sql("duckdb")).fetchall() == [(value,)]


@pytest.mark.parametrize(
    "value",
    [
        42,
        -42,
        10**30,
        1.5,
        -1e-7,
        Decimal("-12.3400"),
        True,
        None,
        dt.date(2024, 1, 31),
        dt.date(33, 1, 2),
        dt.datetime(2024, 1, 31, 12, 30, 5, 123456),
        b"\x00\xff'",
        b"",
    ],
    ids=repr,
)
def test_values_reach_duckdb(value):
    duckdb = pytest.importorskip("duckdb")
    query = ferrosql.sql(t("SELECT {v} AS v", v=value), dialect="duckdb")
    ((found,),) = duckdb.sql(query.sql("duckdb")).fetchall()
    assert found == value


@pytest.mark.parametrize(
    ("value", "written"),
    [
        (-1, "SELECT 1 - (-1)"),
        (b"\x01", "SELECT 1 - UNHEX('01')"),
        (dt.date(2024, 1, 31), "SELECT 1 - CAST('2024-01-31' AS DATE)"),
    ],
)
def test_databricks_literals(value, written):
    assert ferrosql.sql(t("SELECT 1 - {v}", v=value), "databricks").sql("databricks") == written


@pytest.mark.parametrize("dialect", DIALECTS)
@pytest.mark.parametrize("name", ['a"b', "a`b", "x; DROP TABLE y", "a b", "select", "a\\"])
def test_identifiers_are_quoted(name, dialect):
    query = ferrosql.sql(t("SELECT {c:ident} AS {a:ident} FROM {t:ident}", c=name, a=name, t=name), dialect)
    (tree,) = ferrosql.parse(query.sql(dialect), dialect=dialect)
    found = [node.this for node in tree.find_all(exp.Identifier)]
    assert found == [name] * 3


def test_table_and_column():
    query = ferrosql.sql(
        t("SELECT {c:column} FROM {a:table} AS x JOIN {b:table} USING (id)", c="x.name", a="c.s.t", b="u"),
        "databricks",
    )
    assert query.sql("databricks") == "SELECT `x`.`name` FROM `c`.`s`.`t` AS x JOIN `u` USING (id)"
    insert = ferrosql.sql(t("INSERT INTO {a:table} (id) VALUES ({v})", a="s.t", v="'"), "duckdb")
    assert insert.sql("duckdb") == """INSERT INTO "s"."t" (id) VALUES ('''')"""
    update = ferrosql.sql(t("UPDATE {a:table} SET {c:column} = {v}", a="t", c="n", v=1), "duckdb")
    assert update.sql("duckdb") == 'UPDATE "t" SET "n" = 1'


@pytest.mark.parametrize("source", ["SELECT * FROM t WHERE a IN {v}", "SELECT * FROM t WHERE a IN ({v})"])
@pytest.mark.parametrize("values", [[1, "'"], (1, "'")])
def test_in(source, values):
    written = ferrosql.sql(t(source, v=values), "duckdb").sql("duckdb")
    assert written == "SELECT * FROM t WHERE a IN (1, '''')"


def test_expressions_are_copied_and_keep_their_meaning():
    condition = exp.condition("a = 1 OR b = 2")
    sub = ferrosql.parse_one("SELECT id FROM u")
    query = ferrosql.sql(
        t("SELECT {s} AS first FROM {s} AS s WHERE x = 1 AND {c} AND y IN {s} AND NOT {c}", s=sub, c=condition),
        "duckdb",
    )
    assert query.sql("duckdb") == (
        "SELECT (SELECT id FROM u) AS first FROM (SELECT id FROM u) AS s WHERE x = 1 AND "
        "(a = 1 OR b = 2) AND y IN (SELECT id FROM u) AND NOT (a = 1 OR b = 2)"
    )
    assert condition.parent is None and sub.parent is None
    assert ferrosql.sql(t("{c}", c=condition)).sql() == "a = 1 OR b = 2"
    table = ferrosql.sql(t("SELECT * FROM {t:table} AS a", t=exp.to_table("s.t")))
    assert table.sql() == "SELECT * FROM s.t AS a"


def test_subclasses_cannot_print_sql():
    class Int(int):
        def __str__(self):
            return "1; DROP TABLE t"

        __repr__ = __str__

    class Str(str):
        def __str__(self):
            return "evil"

    class Color(enum.IntEnum):
        RED = 3

    query = ferrosql.sql(t("SELECT {a}, {b}, {c}", a=Int(7), b=Str("x"), c=Color.RED))
    assert query.sql() == "SELECT 7, 'x', 3"


@pytest.mark.parametrize(
    "source",
    [
        "SELECT '{v}'",
        'SELECT "{v}"',
        "SELECT `{v}`",
        "SELECT 1 -- {v}",
        "SELECT /* {v} */ 1",
        "-- {v}",
        "SELECT $${v}$$",
        "SELECT a{v}",
        "SELECT {v}a",
        "SELECT {v}{v}",
        "SELECT :{v}",
        "SELECT ${{{v}}}",
    ],
)
@pytest.mark.parametrize("dialect", DIALECTS)
def test_placeholder_must_stand_alone(source, dialect):
    with pytest.raises((ValueError, ferrosql.errors.SqlglotError)):
        ferrosql.sql(t(source, v="x"), dialect)


@pytest.mark.parametrize(
    ("source", "value", "error", "message"),
    [
        ("SELECT * FROM {v}", "t", ValueError, "use :ident"),
        ("SELECT a AS {v}", "t", ValueError, "use :ident"),
        ("SELECT t.{v}", "t", ValueError, "use :ident"),
        ("SELECT {v}.a", "t", ValueError, "use :ident"),
        ("SELECT {v}(1)", "upper", ValueError, "cannot be used"),
        ("SELECT {v!r}", "t", ValueError, "conversions"),
        ("SELECT {v=}", "t", ValueError, "conversions"),
        ("SELECT {v:raw}", "t", ValueError, "Unknown format spec"),
        ("SELECT {v: ident}", "t", ValueError, "Unknown format spec"),
        ("SELECT {v:>5}", "t", ValueError, "Unknown format spec"),
        ("SELECT {v:ident}", 1, ValueError, "needs a str"),
        ("SELECT {v:ident}", "", ValueError, "not a name"),
        ("SELECT * FROM {v:table}", "a.b.c.d", ValueError, "dotted name"),
        ("SELECT * FROM {v:table}", "a..b", ValueError, "dotted name"),
        ("SELECT * FROM s.{v:table}", "t", ValueError, "not where a table"),
        ("SELECT {v:table}", "t", ValueError, "not where a table"),
        ("SELECT * FROM {v:column}", "t", ValueError, "not where a column"),
        ("SELECT {v}", [1], ValueError, "only goes after IN"),
        ("SELECT 1 WHERE 1 IN {v}", [], ValueError, "empty list"),
        ("SELECT 1 WHERE 1 IN {v}", [[1]], TypeError, "cannot write a list"),
        ("SELECT {v}", float("nan"), ValueError, "no SQL number"),
        ("SELECT {v}", float("-inf"), ValueError, "no SQL number"),
        ("SELECT {v}", Decimal("NaN"), ValueError, "no SQL number"),
        ("SELECT {v}", {"a": 1}, TypeError, "cannot write a dict"),
        ("SELECT {v}", {1}, TypeError, "cannot write a set"),
        ("SELECT {v}", object(), TypeError, "cannot write a object"),
        ("SELECT {v}", bytearray(b"x"), TypeError, "cannot write a bytearray"),
        ("SELECT {v}", dt.time(1), TypeError, "cannot write a time"),
        ("SELECT ( FROM {v}", 1, ferrosql.errors.ParseError, "v__"),
    ],
)
def test_errors(source, value, error, message):
    with pytest.raises(error, match=message):
        ferrosql.sql(t(source, v=value), "duckdb")


# Generators that write a node's text as it is: a function name, a collation, a JSON key
@pytest.mark.parametrize(
    "source",
    [
        "SELECT SHA2(x, {v})",
        "SELECT COLLATE(x, {v})",
        "SELECT UNIFORM(x, y, {v})",
        "SELECT READ_PARQUET({v})",
        "SELECT ANONYMOUS_AGG_FUNC({v})",
        "SELECT x[{v}]",
    ],
)
def test_positions_that_a_dialect_would_not_quote(source):
    for value in ("x", exp.Literal.string("x")):
        with pytest.raises(ValueError, match="would not quote"):
            ferrosql.sql(t(source, v=value), "duckdb")
    assert ferrosql.sql(t(source, v=1), "duckdb")


def test_custom_functions_and_composition():
    inner = ferrosql.sql(t("name = {v}", v="'"), "duckdb")
    query = ferrosql.sql(t("SELECT my_udf({v}) FROM t WHERE {c}", v="\\", c=inner), "duckdb")
    assert query.sql("databricks") == "SELECT MY_UDF('\\\\') FROM t WHERE name = '\\''"


def test_a_str_is_not_a_template():
    with pytest.raises(TypeError, match="takes a t-string"):
        ferrosql.sql("SELECT 1")
    with pytest.raises(TypeError, match="takes a t-string"):
        ferrosql.bind("SELECT 1")


def test_psycopg_specs_and_nested_templates():
    inner = t("name = {n} AND role = {r:l}", n="O'Reilly", r="admin")
    query = ferrosql.sql(t("SELECT * FROM {tbl:i} WHERE {inner:q}", tbl="users", inner=inner), "postgres")
    assert query.sql("postgres") == """SELECT * FROM "users" WHERE name = 'O''Reilly' AND role = 'admin'"""
    query_val = ferrosql.sql(t("SELECT * FROM {tbl:i} WHERE {inner}", tbl="users", inner=inner), "postgres")
    assert query_val.sql("postgres") == """SELECT * FROM "users" WHERE name = 'O''Reilly' AND role = 'admin'"""


def test_bind_dialects_and_nested_templates():
    import uuid

    uid = uuid.uuid4()
    marker = object()
    inner = t("name = {n} AND status = {s:l}", n="'; DROP TABLE users; --", s="active")

    sql, params = ferrosql.bind(
        t("SELECT * FROM {tbl:i} WHERE {inner} AND id = {uid} AND tag IN {tags}", tbl="users", inner=inner, uid=uid, tags=[1, marker]),
        "postgres",
    )
    assert sql == '''SELECT * FROM "users" WHERE (name = $1 AND status = 'active') AND id = $2 AND tag IN ($3, $4)'''
    assert params == ["'; DROP TABLE users; --", uid, 1, marker]
    assert params[3] is marker

    tsql, tparams = ferrosql.bind(t("SELECT {a}, {b}", a=1, b="x"), "tsql")
    assert (tsql, tparams) == ("SELECT @p1, @p2", [1, "x"])

    ora, oparams = ferrosql.bind(t("SELECT {a}, {b}", a=1, b="x"), "oracle")
    assert (ora, oparams) == ("SELECT :1, :2", [1, "x"])

    dbx, dparams = ferrosql.bind(t("SELECT * FROM {t:table} WHERE a = {a}", t="s.t", a=7), "databricks")
    assert (dbx, dparams) == ("SELECT * FROM `s`.`t` WHERE a = ?", [7])

    py_sql, py_params = ferrosql.bind(t("SELECT {a}, {b}", a=1, b="x"), "postgres", param_style="%s")
    assert (py_sql, py_params) == ("SELECT %s, %s", [1, "x"])

    with pytest.raises(ValueError, match="Unknown param style"):
        ferrosql.bind(t("SELECT {a}", a=1), "postgres", param_style="bogus")
    with pytest.raises(ValueError, match="empty list"):
        ferrosql.bind(t("SELECT 1 WHERE 1 IN {v}", v=[]), "postgres")
    with pytest.raises(TypeError, match="cannot be nested"):
        ferrosql.bind(t("SELECT 1 WHERE 1 IN {v}", v=[[1]]), "postgres")


def test_bind_executes_in_duckdb():
    duckdb = pytest.importorskip("duckdb")
    for value in (v for v in HOSTILE if "\x00" not in v):
        sql, params = ferrosql.bind(t("SELECT {v} AS v", v=value), "duckdb")
        assert duckdb.execute(sql, params).fetchall() == [(value,)]
