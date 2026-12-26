"""Input that sqlglot rewrites into something else without an error, see docs/fixes.md."""

import ferrosql
import pytest


def transpiled(sql, read, write=None):
    return ferrosql.transpile(sql, read=read, write=write or read)[0]


@pytest.mark.parametrize("dialect", ["", "duckdb", "databricks", "clickhouse", "snowflake"])
def test_joins_without_condition_take_linear_time(dialect):
    joins = "".join(f" LEFT JOIN t AS a{i}" for i in range(200))
    tree = ferrosql.parse_one("SELECT * FROM t" + joins, read=dialect)
    assert [join.alias_or_name for join in tree.args["joins"]] == [f"a{i}" for i in range(200)]
    assert all(join.side == "LEFT" for join in tree.args["joins"])


def test_too_many_joins_without_condition_are_an_error():
    with pytest.raises(ferrosql.ParseError, match="recursion"):
        ferrosql.parse_one("SELECT * FROM t" + " LEFT JOIN t" * 5000)


def test_later_conditions_close_earlier_joins():
    sql = "SELECT * FROM t CROSS JOIN a CROSS JOIN b JOIN c JOIN d ON x ON y CROSS JOIN e"
    assert transpiled(sql.replace("CROSS JOIN", "JOIN"), "postgres") == sql


@pytest.mark.parametrize("dialect", ["duckdb", "snowflake", ""])
@pytest.mark.parametrize("name", ["b", "a.b", "a.b.c", "a.b.c.d"])
def test_schema_names_keep_every_part(name, dialect):
    for sql in (f"CREATE SCHEMA IF NOT EXISTS {name}", f"DROP SCHEMA {name} CASCADE"):
        assert transpiled(sql, dialect) == sql
