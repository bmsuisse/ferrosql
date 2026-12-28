"""Newer Databricks and DuckDB syntax; the DuckDB outputs run on DuckDB."""

import duckdb
import pytest

import ferrosql
from ferrosql.errors import SqlglotError


def one(sql: str, read: str, write: str) -> str:
    return ferrosql.transpile(sql, read=read, write=write)[0]


@pytest.mark.parametrize(
    ("sql", "expected"),
    [
        ("SELECT MAP {'a': 1, 'b c': 2}", "SELECT MAP('a', 1, 'b c', 2)"),
        ("SELECT MAP {1: 'x', 2: 'y'}[1]", "SELECT MAP(1, 'x', 2, 'y')[1]"),
        ("SELECT MAP {['p']: [1]}", "SELECT MAP(ARRAY('p'), ARRAY(1))"),
        ("SELECT MAP {}", "SELECT MAP()"),
    ],
)
def test_duckdb_to_databricks(sql: str, expected: str) -> None:
    assert one(sql, "duckdb", "databricks") == expected


@pytest.mark.parametrize(
    ("sql", "rows"),
    [
        ("MERGE INTO t AS a USING s ON a.k = s.k WHEN MATCHED THEN UPDATE SET a.v = s.v "
         "WHEN NOT MATCHED THEN INSERT (a.k, a.v) VALUES (s.k, s.v)", [(1, "b"), (2, "c")]),
        ("UPDATE t AS a SET a.v = 'z' WHERE a.k = 1", [(1, "z")]),
        ("UPDATE t SET t.v = t.v || '!'", [(1, "a!")]),
    ],
)
def test_qualified_set_columns_run_on_duckdb(sql: str, rows: list) -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE t (k INT, v TEXT); CREATE TABLE s (k INT, v TEXT)")
    db.execute("INSERT INTO t VALUES (1, 'a'); INSERT INTO s VALUES (1, 'b'), (2, 'c')")
    db.execute(one(sql, "databricks", "duckdb"))
    assert db.execute("SELECT * FROM t ORDER BY k").fetchall() == rows


def test_variant_string_has_no_json_quotes() -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE t (j JSON); INSERT INTO t VALUES ('{\"a\": \"x\"}')")
    sql = one("SELECT j:a::STRING, CAST(j:a AS STRING), TRY_CAST(j:a AS STRING) FROM t", "databricks", "duckdb")
    assert db.execute(sql).fetchall() == [("x", "x", "x")]
    # Snowflake's colon is left as sqlglot writes it.
    assert "->>" not in one("SELECT CAST(j:a AS TEXT) FROM t", "snowflake", "duckdb")


@pytest.mark.parametrize("dialect", ["spark", "databricks"])
@pytest.mark.parametrize(
    ("sql", "expected"),
    [
        ("TABLE db.t", "SELECT * FROM db.t"),
        ("SELECT * FROM (TABLE t)", "SELECT * FROM (SELECT * FROM t)"),
        ("DROP TABLE IDENTIFIER(:t)", "DROP TABLE IDENTIFIER(:t)"),
        ("DROP TABLE IF EXISTS IDENTIFIER(:s || '.t')", "DROP TABLE IF EXISTS IDENTIFIER(:s || '.t')"),
        ("CREATE TABLE IDENTIFIER('a.b') (id INT)", "CREATE TABLE IDENTIFIER('a.b') (id INT)"),
        ("CREATE TABLE identifier (id INT)", "CREATE TABLE identifier (id INT)"),
        ("SELECT 'a' r'\\n' 'b'", "SELECT CONCAT('a', '\\\\n', 'b')"),
        ("SELECT r'a' 'b'", "SELECT CONCAT('a', 'b')"),
    ],
)
def test_spark_statements(dialect: str, sql: str, expected: str) -> None:
    assert one(sql, dialect, dialect) == expected


def test_table_is_still_a_name_elsewhere() -> None:
    with pytest.raises(SqlglotError):
        one("TABLE a.b", "bigquery", "bigquery")


def test_wildcard_path_stays_json() -> None:
    assert "->>" not in one("SELECT v:l[*]::STRING FROM t", "databricks", "duckdb")


@pytest.mark.parametrize(
    "sql",
    [
        "CREATE TABLE x (table STRING)",
        "CREATE TABLE x (table STRING, b INT)",
        "CREATE TABLE x (table STRING COMMENT 'c')",
        "CREATE VIEW x (table COMMENT 'c') AS SELECT 1",
        "CREATE TABLE x (a INT) PARTITIONED BY (table STRING)",
        "SELECT * FROM t WHERE (table IS NULL)",
        "SELECT * FROM t WHERE (table IN (1))",
        "SELECT * FROM t WHERE (table COLLATE UNICODE) = 'a'",
    ],
)
def test_a_column_named_table_is_no_query(sql: str) -> None:
    out = one(sql, "databricks", "databricks")
    assert "SELECT * FROM" not in out.removeprefix("SELECT * FROM t WHERE"), out


@pytest.mark.parametrize(
    "sql",
    [
        "WITH c AS (TABLE t) SELECT * FROM c",
        "SELECT * FROM (TABLE t ORDER BY a LIMIT 1)",
        "TABLE t UNION SELECT 1",
        "SELECT id FROM pub.a UNION ALL TABLE hr.sal",
        "TABLE pub.a UNION ALL TABLE hr.sal",
        "SELECT id FROM pub.a UNION BY NAME TABLE hr.sal",
        "SELECT id FROM pub.a EXCEPT DISTINCT TABLE hr.sal",
        "SELECT id FROM pub.a UNION ALL TABLE hr.sal UNION ALL TABLE hr.sal2",
    ],
)
def test_table_query_positions(sql: str) -> None:
    out = one(sql, "databricks", "databricks")
    assert "SELECT * FROM " in out, out


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT ALL table t",
        "SELECT DISTINCT table t",
    ],
)
def test_select_all_or_distinct_table_alias_is_not_table_query(sql: str) -> None:
    out = one(sql, "databricks", "databricks")
    assert "SELECT * FROM" not in out, out


@pytest.mark.parametrize("dialect", ["spark", "databricks"])
def test_transform_column_named_table(dialect):
    sql = "SELECT TRANSFORM(b) USING 'cat' AS (table STRING) FROM x"
    assert ferrosql.transpile(sql, read=dialect, write=dialect) == [sql]
