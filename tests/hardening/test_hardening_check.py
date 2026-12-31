"""`ferrosql check` reports only what is certain: nothing on valid SQL."""

import pathlib
import re
import subprocess
import sys

import pytest

import ferrosql

DIALECTS = ["", "databricks", "duckdb", "postgres", "snowflake", "bigquery", "tsql"]
# Valid scripts after the vendors' documentation, one file per dialect
SCRIPTS = [
    pytest.param(path.stem, script, id=f"{path.stem}{number}")
    for path in sorted(pathlib.Path(__file__).with_name("check_scripts").glob("*.sql"))
    for number, script in enumerate(path.read_text().split("-- ###\n"))
]


def check(folder, files, dialect="databricks", schema=None):
    """The messages for `files`, written into `folder` and checked as a folder."""
    for name, sql in files.items():
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(sql)
    found = ferrosql._check_paths([folder], dialect, schema, names=True)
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


def names(messages):
    return [message for message in messages if not message.startswith("ferrosql cannot read this: ")]


@pytest.mark.parametrize(("dialect", "script"), SCRIPTS)
def test_valid_scripts(tmp_path, dialect, script):
    assert names(check(tmp_path / "own", {"q.sql": script}, dialect)) == []
    # and with nothing but what the script says itself
    (tmp_path / "none").mkdir()
    assert names(check(tmp_path / "apart", {"q.sql": script}, dialect, tmp_path / "none")) == []


@pytest.mark.parametrize(("dialect", "script"), [p for p in SCRIPTS if p.values[0] == "duckdb"])
def test_duckdb_runs_the_scripts(dialect, script):
    duckdb = pytest.importorskip("duckdb")
    duckdb.connect().execute(script)


@pytest.mark.parametrize(
    ("dialect", "script", "found"),
    [
        # a table of the script is not the one of another qualifier
        ("databricks", "CREATE TABLE orders (id INT); INSERT INTO orders SELECT order_no FROM staging.orders", []),
        ("databricks", "CREATE TABLE s.t (a INT); SELECT b FROM t", []),
        ("databricks", "CREATE TABLE s.t (a INT); SELECT b FROM s.t", ["unknown column 'b'"]),
        ("databricks", "USE a; CREATE TABLE t (x INT); USE b; SELECT y FROM t", []),
        # what cannot be read may have made anything
        ("databricks", "SELECT a FROM src; SELECT a FROM src WHERE (((", []),
        ("databricks", "CREATE TABLE t (a INT); SELECT b FROM t; SELECT (((", []),
        # read before the script declares it: another table of that name
        ("databricks", "SELECT old FROM t; CREATE OR REPLACE TABLE t (new INT)", []),
        ("databricks", "DROP TABLE IF EXISTS t; CREATE TABLE t (a INT); SELECT b FROM t", ["unknown column 'b'"]),
        # only the kinds of statement which are proven
        ("databricks", "CREATE TABLE t (a INT); SELECT zz; DELETE FROM t WHERE zz = 1", []),
        ("duckdb", "CREATE TABLE t (a INT); CREATE MACRO g(x) AS (SELECT max(a) + x FROM t)", []),
        ('databricks', 'CALL make(); SELECT x FROM made', []),
        ('databricks', 'EXECUTE IMMEDIATE stmt; SELECT x FROM made', []),
        ('databricks', 'CREATE SCHEMA s; ALTER SCHEMA s RENAME TO r; SELECT x FROM r.t', []),
        ('databricks', 'CREATE CATALOG c USING SHARE p.s; SELECT x FROM c.s.t', []),
        ('databricks', "-- MAGIC %python\n-- MAGIC df.createOrReplaceTempView('made')\nSELECT x FROM made", []),
        ('databricks', '-- MAGIC %run ./setup\nSELECT x FROM made', []),
        ('duckdb', "ATTACH 'x.db' AS other; SELECT x FROM other.t", []),
        ('postgres', "SELECT set_config('search_path', 's', false); SELECT x FROM made", []),
        ('snowflake', "ALTER SESSION SET search_path = 's'; SELECT x FROM made", []),
        ('snowflake', 'CREATE DATABASE d CLONE src; SELECT x FROM d.s.t', []),
        ('snowflake', 'CREATE SCHEMA s; SELECT x FROM t', []),
        ('snowflake', 'EXECUTE IMMEDIATE FROM @stage/setup.sql; SELECT x FROM made', []),
        ('snowflake', 'CREATE TABLE u (a INT); SELECT a, METADATA$ROW_ID FROM u', []),
        ('tsql', 'EXEC dbo.build; SELECT x FROM made', []),
        ('tsql', 'EXEC sp_executesql @sql; SELECT x FROM made', []),
        ('postgres', 'BEGIN; CREATE TABLE t (a INT); SELECT b FROM t; COMMIT', ["unknown column 'b'"]),
        ('databricks', 'CREATE SCHEMA IF NOT EXISTS s; CREATE TABLE s.t (a INT); SELECT b FROM s.t', ["unknown column 'b'"]),
        ('snowflake', "ALTER SESSION SET TIMEZONE = 'UTC'; CREATE TABLE t (a INT); SELECT b FROM t", ["unknown column 'b'"]),
        ('databricks', '-- MAGIC %md # title\nCREATE TABLE t (a INT); SELECT b FROM t', ["unknown column 'b'"]),
    ],
)
def test_names_are_reported_where_certain(tmp_path, dialect, script, found):
    (tmp_path / "none").mkdir()
    assert names(check(tmp_path / "q", {"q.sql": script}, dialect, tmp_path / "none")) == found


def test_another_qualifier_in_the_schema_folder(tmp_path):
    check(tmp_path / "ddl", {"ddl.sql": "CREATE TABLE orders (id INT); CREATE TABLE s.t (a INT)"})
    check(tmp_path / "ddl", {"alter.sql": "ALTER TABLE t ADD COLUMN b INT"})
    sql = "SELECT order_no FROM staging.orders; SELECT b FROM s.t; SELECT zz FROM orders; SELECT zz FROM nope"
    found = check(tmp_path / "q", {"q.sql": sql}, schema=tmp_path / "ddl")
    assert found == ["unknown column 'zz'", "unknown table 'nope'"]


def test_tsql_with_go_checks_no_names(tmp_path):
    sql = "CREATE TABLE t (a INT)\nGO\nSELECT a FROM t\nGO 2\nSELECT zz FROM t\nGO\nSELECT (((\n"
    (found,) = check(tmp_path, {"q.sql": sql}, "tsql")
    assert found.startswith("ferrosql cannot read this: ")


def test_api_says_nothing_of_what_it_does_not_follow():
    tables = {"t": ["id", "a"], "z": ["a"]}
    for dialect, sql in [
        ("postgres", "WITH d AS (INSERT INTO t SELECT a FROM z RETURNING id) SELECT id FROM d"),
        ("snowflake", "SELECT sq.NEXTVAL, a FROM t"),
        ("duckdb", "WITH p AS (PIVOT t ON id USING sum(a)) SELECT c FROM p"),
        ("duckdb", "CREATE MACRO g(x) AS (SELECT max(a) + x FROM t)"),
        ("postgres", "SELECT cmin, cmax FROM t"),
        ("tsql", "SELECT $IDENTITY, $ROWGUID FROM t"),
    ]:
        assert [d.message for d in ferrosql.check(sql, tables, dialect=dialect) if d.is_error] == [], sql


def test_a_large_file_is_skipped(tmp_path):
    (tmp_path / "big.sql").write_text("SELECT zz FROM t;\n" * 600_000)
    (tmp_path / "q.sql").write_text("SELECT zz FROM t")
    (tmp_path / "ddl.sql").write_text("CREATE TABLE t (a INT)")
    status, out, err = cli(".", "--names", "--dialect", "duckdb", cwd=tmp_path)
    assert (status, out.count("\n")) == (1, 1) and out.startswith("./q.sql:1:8: ")
    assert "over 10 MiB" in err and "big.sql" in err


def test_names_need_the_option(tmp_path):
    (tmp_path / "ddl").mkdir()
    (tmp_path / "ddl" / "t.sql").write_text("CREATE TABLE t (a INT)")
    (tmp_path / "q.sql").write_text("SELECT zz FROM t;\nSELECT (((")
    (tmp_path / "ok.sql").write_text("SELECT zz FROM nope")
    status, out, _ = cli("q.sql", "ok.sql", cwd=tmp_path)
    assert (status, out.count("\n")) == (1, 1) and out.startswith("q.sql:2:")
    assert "ferrosql cannot read this: " in out
    assert cli("ok.sql", cwd=tmp_path)[0] == 0
    assert "unknown table 'nope'" in cli("ok.sql", "--names", "--schema", "ddl", cwd=tmp_path)[1]
    status, out, err = cli("ok.sql", "--schema", ".", cwd=tmp_path)
    assert (status, out) == (2, "") and "--names" in err


@pytest.mark.parametrize(
    ("dialect", "sql"),
    [
        ("databricks", "SELECT session_window.start FROM s GROUP BY session_window(ts, '5 minutes')"),
        ("databricks", "SELECT window FROM (SELECT window FROM s GROUP BY id, window(ts, '1 hour'))"),
        ("duckdb", "SELECT column_name FROM (DESCRIBE t)"),
        ("duckdb", "SELECT column_name FROM (SUMMARIZE t)"),
        ("duckdb", "SELECT name FROM (UNPIVOT t ON y, v)"),
        ("duckdb", "SELECT name FROM (SHOW TABLES)"),
        ("duckdb", "SELECT q.y FROM (PIVOT t ON v USING sum(v)) q"),
        ("duckdb", "WITH c AS (SELECT * FROM (DESCRIBE t)) SELECT column_name FROM c"),
        ("duckdb", "SELECT id FROM a ANTI JOIN b USING (id), b"),
        ("duckdb", "SELECT id FROM b, a SEMI JOIN b USING (id)"),
    ],
)
def test_third_review(tmp_path, dialect, sql):
    tables = {"s": ["id", "ts"], "t": ["y", "v"], "a": ["id", "x"], "b": ["id", "z"]}
    assert [d.message for d in ferrosql.check(sql, tables, dialect=dialect) if d.is_error] == []
    ddl = "".join(f"CREATE TABLE {t} ({', '.join(f'{c} INT' for c in columns)});\n" for t, columns in tables.items())
    assert check(tmp_path, {"ddl.sql": ddl, "q.sql": sql}, dialect) == []


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT name FROM msdb.dbo.sysjobs",
        "SELECT name FROM master.dbo.sysdatabases",
        "SELECT name FROM master..spt_values",
        # moved by another file
        "SELECT id FROM b.orders",
    ],
)
def test_tsql_names_from_elsewhere(tmp_path, sql):
    ddl = {"a.sql": "CREATE TABLE a.orders (id INT)", "b.sql": "CREATE TABLE b.orders (z INT)"}
    check(tmp_path / "ddl", ddl | {"move.sql": "ALTER SCHEMA b TRANSFER a.orders"}, "tsql")
    assert check(tmp_path / "q", {"q.sql": sql}, "tsql", tmp_path / "ddl") == []


def test_cli_says_that_a_dialect_can_be_given(tmp_path):
    (tmp_path / "q.sql").write_text("SELECT FROM WHERE")
    status, out, err = cli("q.sql", cwd=tmp_path)
    assert (status, "--dialect" in err, "--dialect" in out) == (1, True, False)
    assert cli("q.sql", "--dialect", "duckdb", cwd=tmp_path)[2] == ""
    (tmp_path / "q.sql").write_text("SELECT 1")
    assert cli("q.sql", cwd=tmp_path) == (0, "", "")
    assert "CREATE TABLE" in cli("--help", cwd=tmp_path)[1]


def test_cli_version_and_check_stdin(tmp_path):
    for flag in ("--version", "-V"):
        run = subprocess.run([sys.executable, "-m", "ferrosql", flag], capture_output=True, text=True, cwd=tmp_path)
        assert run.returncode == 0
        assert run.stdout.strip() == f"ferrosql {ferrosql.__version__}"

    ok = subprocess.run(
        [sys.executable, "-m", "ferrosql", "check", "--dialect", "databricks", "-"],
        input="SELECT 1",
        capture_output=True,
        text=True,
        cwd=tmp_path,
    )
    assert (ok.returncode, ok.stdout) == (0, "")

    bad = subprocess.run(
        [sys.executable, "-m", "ferrosql", "check", "--dialect", "databricks", "-"],
        input="SELECT ((( FROM t",
        capture_output=True,
        text=True,
        cwd=tmp_path,
    )
    assert bad.returncode == 1
    assert bad.stdout.startswith("<stdin>:1:")

    (tmp_path / "ddl.sql").write_text("CREATE TABLE t (a INT);")
    unknown = subprocess.run(
        [sys.executable, "-m", "ferrosql", "check", "--dialect", "databricks", "--names", "--schema", str(tmp_path), "-"],
        input="SELECT missing_col FROM t",
        capture_output=True,
        text=True,
        cwd=tmp_path,
    )
    assert unknown.returncode == 1
    assert unknown.stdout.startswith("<stdin>:1:") and "missing_col" in unknown.stdout
