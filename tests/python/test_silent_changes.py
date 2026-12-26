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


@pytest.mark.parametrize(
    "sql, expected",
    [
        ("SELECT TIME '10:30:00'", "SELECT CAST('10:30:00' AS TIME)"),
        ("SELECT a::TIME, CAST(b AS TIME(3))", "SELECT CAST(a AS TIME), CAST(b AS TIME(3))"),
        ("CREATE TABLE t (a TIME, b ARRAY<TIME(6)>)", None),
    ],
)
def test_databricks_time_type(sql, expected):
    assert transpiled(sql, "databricks") == (expected or sql)


def test_time_from_other_dialects_to_databricks():
    assert transpiled("SELECT a::TIME", "duckdb", "databricks") == "SELECT CAST(a AS TIME)"
    # Databricks has at most TIME(6), its default
    assert transpiled("SELECT a::TIME(9)", "snowflake", "databricks") == "SELECT CAST(a AS TIME)"


@pytest.mark.parametrize("option", ["NO CYCLE", "CYCLE", "NO MINVALUE", "NO MAXVALUE NO CYCLE"])
@pytest.mark.parametrize("dialect", ["duckdb", "postgres"])
def test_sequence_options_keep_their_no(option, dialect):
    sql = f"CREATE SEQUENCE s {option}"
    assert transpiled(sql, dialect) == sql


@pytest.mark.parametrize(
    "sql",
    [
        "CREATE SECURE VIEW v AS SELECT 1 AS a",
        "CREATE OR REPLACE TEMPORARY SECURE VIEW v AS SELECT 1 AS a",
        "CREATE TABLE t (a INT) PARTITIONED BY (YEAR(a), b)",
        "CREATE TABLE t (a INT) PARTITIONED BY (BUCKET(8, a), TRUNCATE(4, b))",
        "CREATE TABLE t PARTITIONED BY (a) WITH (x=1) AS SELECT 1 AS a",
        "CREATE TABLE t (a INT) WITH (x=1, 'y.z'='q', \"A b\"=\"C d\")",
        "CREATE TEMPORARY TABLE t (a INT) WITH (x=1) ON COMMIT PRESERVE ROWS",
        "CREATE TEMPORARY TABLE t AS SELECT 1 AS a WITH NO DATA ON COMMIT PRESERVE ROWS",
        "CREATE TABLE t AS SELECT 1 AS a WITH DATA",
        "CREATE SCHEMA s WITH (LOCATION='s3://b/f', FORMAT='parquet')",
        "CREATE TABLE t (a INT) PARTITIONED BY (a) WITH (FORMAT='parquet', x=1)",
    ],
)
def test_duckdb_keeps_its_own_clauses(sql):
    assert transpiled(sql, "duckdb") == sql


def test_duckdb_clauses_from_other_dialects():
    # WITH NO DATA changes the rows of the table; the others are dropped as in sqlglot.
    sql = "CREATE TABLE t AS SELECT 1 AS a WITH NO DATA"
    assert transpiled(sql, "postgres", "duckdb") == sql
    secure = "CREATE SECURE VIEW v AS SELECT 1 AS a"
    assert transpiled(secure, "snowflake", "duckdb") == secure.replace("SECURE ", "")


def test_foreign_clauses_are_not_turned_into_duckdb_options():
    sql = "CREATE TABLE t (a INT) DATA_RETENTION_TIME_IN_DAYS=1"
    assert transpiled(sql, "duckdb") == "CREATE TABLE t (a INT)"


@pytest.mark.parametrize("write", ["databricks", "postgres", "presto", "spark2", "snowflake"])
def test_percentile_with_two_arguments_within_group_is_kept(write):
    sql = "SELECT PERCENTILE_CONT(k, 0.5) WITHIN GROUP (ORDER BY v"
    assert transpiled(f"{sql}) FROM t", "databricks", write).startswith(sql)
