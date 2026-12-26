"""T-SQL statements a destructive-statement check must see, and related parse gaps."""

import pytest

import ferrosql
from ferrosql import exp
from ferrosql.errors import ParseError

DESTRUCTIVE = (exp.Delete, exp.Drop, exp.TruncateTable)


def trees(sql, dialect="tsql"):
    return [tree for tree in ferrosql.parse(sql, dialect) if tree]


def destructive(sql):
    return sorted(type(node).__name__ for tree in trees(sql) for node in tree.find_all(*DESTRUCTIVE))


def round_trips(sql, dialect="tsql"):
    once = ";".join(tree.sql(dialect) for tree in trees(sql, dialect))
    assert ";".join(tree.sql(dialect) for tree in trees(once, dialect)) == once


@pytest.mark.parametrize(
    "sql, found",
    [
        ("BEGIN TRY\n DELETE FROM t WHERE a = 1;\nEND TRY\nBEGIN CATCH\n THROW;\nEND CATCH", ["Delete"]),
        ("BEGIN TRY DELETE FROM t; DROP TABLE x END TRY BEGIN CATCH END CATCH", ["Delete", "Drop"]),
        ("BEGIN TRY\n DELETE FROM t; -- d\nEND TRY -- e\nBEGIN CATCH\n THROW;\nEND CATCH", ["Delete"]),
        ("BEGIN\nBEGIN\n DELETE FROM t;\nEND\nDROP TABLE x;\nEND", ["Delete", "Drop"]),
        ("BEGIN IF @a = 1 DELETE FROM t; ELSE DROP TABLE x; WHILE 1 = 1 BEGIN TRUNCATE TABLE y END END",
         ["Delete", "Drop", "TruncateTable"]),
        ("IF EXISTS (SELECT 1 FROM t) DELETE FROM t ELSE DROP TABLE u", ["Delete", "Drop"]),
        ("SELECT 1\nGO\nDELETE FROM t\nGO 2\nDROP TABLE x", ["Delete", "Drop"]),
        ("DECLARE @a INT;\nSELECT f(x) DELETE FROM t", ["Delete"]),
        ("CREATE PROCEDURE p AS BEGIN SET NOCOUNT ON BEGIN TRY DELETE FROM t END TRY BEGIN CATCH THROW END CATCH END",
         ["Delete"]),
        ("SET NOCOUNT ON DELETE FROM t", ["Delete"]),
        ("SET XACT_ABORT ON\nDROP TABLE x", ["Drop"]),
        ("WITH c AS (SELECT 1 AS a) DELETE FROM c", ["Delete"]),
    ],
)
def test_statements_are_nodes(sql, found):
    assert destructive(sql) == found
    assert not any(tree.find(exp.Command) and not tree.sql("tsql").startswith("GO") for tree in trees(sql))
    round_trips(sql)


@pytest.mark.parametrize(
    "sql",
    [
        "PRINT 'a'\nDELETE FROM t",
        "BEGIN PRINT 'x' END",
        "CREATE TRIGGER tr ON t AFTER INSERT AS BEGIN DELETE FROM u END",
        "BEGIN TRY DELETE FROM t",
        "BEGIN DELETE FROM t",
    ],
)
def test_unparsed_statements_are_errors(sql):
    with pytest.raises(ParseError):
        ferrosql.parse(sql, "tsql")


@pytest.mark.parametrize(
    "sql",
    ["DENY SELECT ON t TO app", "DENY SELECT ON SCHEMA::dbo TO app", "DENY DELETE TO app",
     "GRANT DELETE TO app", "REVOKE DELETE ON t TO app"],
)
def test_permissions_are_not_deletes(sql):
    [tree] = trees(sql)
    assert isinstance(tree, (exp.Command, exp.Grant, exp.Revoke)) and not destructive(sql)
    assert tree.sql("tsql") == sql


@pytest.mark.parametrize("kind", ["CLUSTERED", "NONCLUSTERED"])
def test_inline_primary_key(kind):
    sql = f"CREATE TABLE t (id INTEGER IDENTITY(1, 1) PRIMARY KEY {kind}, b INTEGER)"
    assert trees(sql)[0].sql("tsql") == sql


@pytest.mark.parametrize(
    "sql, expected",
    [
        ("COMMENT ON TABLE t IS 'first '\n  'second'", "COMMENT ON TABLE t IS 'first second'"),
        ("SELECT E'a\n'\n'b'", "SELECT e'a\\nb'"),
        ("SELECT 'a' -- c\n'b'", "SELECT 'ab' /* c */"),
    ],
)
def test_postgres_continued_strings(sql, expected):
    assert trees(sql, "postgres")[0].sql("postgres") == expected
    round_trips(sql, "postgres")
