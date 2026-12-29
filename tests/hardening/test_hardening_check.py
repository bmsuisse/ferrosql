"""`ferrosql check` reports only what is certain: nothing on valid SQL."""

import re
import subprocess
import sys

import pytest

import ferrosql

DIALECTS = ["", "databricks", "duckdb", "postgres", "snowflake", "bigquery", "tsql"]


def check(folder, files, dialect="databricks", schema=None):
    """The messages for `files`, written into `folder` and checked as a folder."""
    for name, sql in files.items():
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(sql)
    found = ferrosql._check_paths([folder], dialect, schema)
    return [re.split(r":\d+:\d+: ", line, maxsplit=1)[1].lower() for line in found]


@pytest.mark.parametrize("dialect", DIALECTS)
def test_a_load_does_not_define_the_columns(tmp_path, dialect):
    one = "CREATE TABLE t (a INT); INSERT INTO t SELECT x FROM s; SELECT a FROM t"
    assert check(tmp_path / "one", {"q.sql": one}, dialect) == []
    apart = {"ddl.sql": "CREATE TABLE t (a INT)", "t.sql": "INSERT INTO t SELECT x FROM s", "r.sql": "SELECT a FROM t"}
    assert check(tmp_path / "apart", apart, dialect) == []
    # without a CREATE TABLE the columns are not known
    loaded = {"t.sql": "INSERT INTO t SELECT x FROM s", "r.sql": "SELECT a FROM t"}
    assert check(tmp_path / "loaded", loaded, dialect) == []


@pytest.mark.parametrize("dialect", DIALECTS)
def test_declared_columns_are_checked(tmp_path, dialect):
    ddl = "CREATE TABLE s.t (a INT, b INT); CREATE TABLE u (c INT, PRIMARY KEY (c))"
    check(tmp_path / "ddl", {"ddl.sql": ddl}, dialect)
    queries = {"q.sql": "SELECT a, b FROM s.t; SELECT zz FROM s.t; SELECT c, yy FROM u"}
    found = check(tmp_path / "queries", queries, dialect, tmp_path / "ddl")
    assert [message.split("'")[1] for message in found] == ["zz", "yy"]
    assert check(tmp_path / "script", {"q.sql": "CREATE TABLE t (a INT); SELECT zz FROM t"}, dialect) != []


@pytest.mark.parametrize("ddl", ["CREATE TABLE t", "CREATE TABLE t LIKE u", "CREATE TABLE t (LIKE u, b INT)"])
def test_a_table_without_a_column_list_is_unknown(tmp_path, ddl):
    assert check(tmp_path, {"ddl.sql": ddl, "q.sql": "SELECT a FROM t"}, "postgres") == []


@pytest.mark.parametrize(
    "change",
    [
        "INSERT INTO t (id) VALUES (1) RETURNING id",
        "UPDATE t SET id = 1 RETURNING id",
        "DELETE FROM t RETURNING id",
        "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN DELETE RETURNING t.id",
    ],
)
def test_writing_cte(tmp_path, change):
    sql = f"WITH d AS ({change}) SELECT count(*), max(id) FROM d"
    files = {"ddl.sql": "CREATE TABLE t (id INT); CREATE TABLE s (id INT); CREATE TABLE d (z INT)", "q.sql": sql}
    assert check(tmp_path, files, "postgres") == []
    assert ferrosql.check(sql, {"t": ["id"], "s": ["id"]}, dialect="postgres") == []


@pytest.mark.parametrize(
    ("dialect", "script"),
    [
        ("databricks", "DECLARE d INT; SELECT d"),
        ("databricks", "DECLARE OR REPLACE VARIABLE d INT DEFAULT 1; SELECT d + id FROM t"),
        ("databricks", "SET VAR d = 1; SELECT d FROM t"),
        ("databricks", "SET VARIABLE (d, e) = (1, 2); SELECT d, e FROM t"),
        ("databricks", "SELECT session.d, IDENTIFIER(colname) FROM t"),
        ("bigquery", "DECLARE d, e INT64; SELECT d, e FROM t"),
        ("databricks", "CREATE TABLE v AS SELECT id FROM t; ALTER TABLE v ADD COLUMN b INT; SELECT id, b FROM v"),
        ("databricks", "ALTER TABLE t ADD COLUMNS (b INT, c INT); SELECT id, b, c FROM t"),
        ("databricks", "ALTER TABLE t RENAME COLUMN id TO b; SELECT b FROM t"),
        ("databricks", "ALTER TABLE t DROP COLUMN id; ALTER TABLE t ADD COLUMN b INT; SELECT b FROM t"),
        ("databricks", "ALTER TABLE t RENAME TO w; SELECT id FROM w"),
        ("databricks", "DROP TABLE t; CREATE TABLE t (b INT); SELECT b FROM t"),
        ("databricks", "DROP TABLE t; CREATE TABLE t AS SELECT 1 AS b; SELECT b FROM t"),
        ("databricks", "CREATE TEMP VIEW t AS SELECT 1 AS b; SELECT b FROM t"),
        ("postgres", "CREATE TEMP TABLE t (b INT); SELECT b FROM t"),
        ("databricks", "USE CATALOG c; SELECT b FROM t; SELECT b FROM s.u"),
        ("postgres", "SET search_path TO s; SELECT b FROM t"),
        ("databricks", "MERGE WITH SCHEMA EVOLUTION INTO t USING n ON t.id = n.id WHEN MATCHED THEN UPDATE SET *; SELECT b FROM t"),
        ("tsql", "EXEC sp_rename 't.id', 'b', 'COLUMN'; SELECT b FROM t"),
        ("tsql", "IF 1 = 1 BEGIN SELECT b FROM t END"),
        ("databricks", "BEGIN DECLARE b INT DEFAULT 1; SELECT b FROM t; END"),
        ("databricks", "SELECT __is_current FROM t"),
    ],
)
def test_script_state(tmp_path, dialect, script):
    ddl = "CREATE TABLE t (id INT); CREATE TABLE s.u (id INT)"
    check(tmp_path / "ddl", {"ddl.sql": ddl}, dialect)
    # alone against the definitions, and as part of the folder
    assert check(tmp_path / "apart", {"q.sql": script}, dialect, tmp_path / "ddl") == []
    assert check(tmp_path / "ddl", {"q.sql": script}, dialect) == []


@pytest.mark.parametrize(
    "files",
    [
        # hooks define nothing, but what they read exists
        {"m.sql": "SELECT 1 AS a", "m.post_run.sql": "SELECT a FROM only_here", "m.pre_run.sql": "DELETE FROM there"},
        # reads another `customers` than the model it makes
        {"customers.sql": "SELECT name AS n FROM customers"},
        {"customers.sql": "SELECT name AS n FROM customers", "r.sql": "SELECT name FROM customers"},
        {"v.sql": "CREATE VIEW v AS SELECT explode(m) FROM s", "r.sql": "SELECT key, value FROM v"},
        {"v.sql": "CREATE VIEW v AS SELECT count(*) FROM s", "r.sql": "SELECT `count(1)` FROM v"},
        {"v.sql": "CREATE VIEW v (x, y) AS SELECT 1, 2", "r.sql": "SELECT x, y FROM v"},
        {"v.sql": "CREATE MATERIALIZED VIEW v (CONSTRAINT c EXPECT (a > 0)) AS SELECT a FROM s", "r.sql": "SELECT a FROM v"},
        {"q.sql": "CREATE TABLE t (a INT); SELECT b FROM t", "more.sql": "ALTER TABLE t ADD COLUMN b INT"},
        {"q.sql": 'SELECT "A".x FROM "A"'},
        {"q.sql": "SELECT b FROM VALUES (1) AS v; SELECT col1 FROM (VALUES (1))"},
        {"q.sql": "FROM t AS a |> WHERE a.x > 0"},
        {"q.sql": "SELECT x FROM s MATCH_RECOGNIZE (ORDER BY x MEASURES count(*) AS n PATTERN (a) DEFINE a AS x > 0)"},
    ],
)
def test_no_false_finding(tmp_path, files):
    assert check(tmp_path, files) == []


def test_bigquery_unnested_struct(tmp_path):
    sql = "SELECT name, person.age FROM UNNEST([STRUCT('a' AS name, 4 AS age)]) AS person"
    assert check(tmp_path, {"q.sql": sql}, "bigquery") == []


def test_a_file_which_is_not_utf8_hides_nothing(tmp_path):
    (tmp_path / "a.sql").write_bytes(b"SELECT '\xe4'")
    found = check(tmp_path, {"m.sql": "CREATE TABLE t (a INT)", "q.sql": "SELECT b FROM t"})
    assert "utf-8" in found[0] and found[1] == "unknown column 'b'"


def cli(*arguments, cwd):
    run = subprocess.run([sys.executable, "-m", "ferrosql", "check", *arguments], capture_output=True, cwd=cwd)
    return run.returncode, run.stdout.decode(), run.stderr.decode()


def test_cli_says_that_a_dialect_can_be_given(tmp_path):
    (tmp_path / "q.sql").write_text("SELECT FROM WHERE")
    status, out, err = cli("q.sql", cwd=tmp_path)
    assert (status, "--dialect" in err, "--dialect" in out) == (1, True, False)
    assert cli("q.sql", "--dialect", "duckdb", cwd=tmp_path)[2] == ""
    (tmp_path / "q.sql").write_text("SELECT 1")
    assert cli("q.sql", cwd=tmp_path) == (0, "", "")
    assert "CREATE TABLE" in cli("--help", cwd=tmp_path)[1]
