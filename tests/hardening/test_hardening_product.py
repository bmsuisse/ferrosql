"""What a new user meets: the messages of `check`, `format` and the executor."""

import subprocess
import sys

import pytest

import ferrosql

USERS = {"users": ["id"]}


@pytest.mark.parametrize(
    "sql,names",
    [
        ("SELECT id FROM users u, users v", ["u", "v"]),
        ("SELECT id FROM users u JOIN users v ON 1 = 1", ["u", "v"]),
        ("SELECT id FROM users, users v", ["users", "v"]),
        # different tables keep their names
        ("SELECT id FROM users u, orders o", ["users", "orders"]),
    ],
)
def test_ambiguous_column_names_the_relations_apart(sql, names):
    (found,) = ferrosql.check(sql, USERS | {"orders": ["id"]})
    assert found.message == f"column 'id' is ambiguous between {', '.join(names)}"
    assert found.suggestions == names


@pytest.mark.parametrize(
    "sql,line,message",
    [
        ("SELECT a FORM t", 1, "col 15: Invalid expression / Unexpected token"),
        # the error's line, not the first of its statement
        ("SELECT 1;\n\nSELECT\n  a,\n  b FORM t", 5, "col 10: Invalid expression / Unexpected token"),
        ("SELECT 1;\r\nSELECT 'ü';\r\nSELECT\r\n 'abc", 4, "col 5: Error tokenizing"),
    ],
)
def test_format_says_where_a_statement_does_not_parse(sql, line, message):
    (found,) = ferrosql.format_sql(sql, "databricks").unchanged
    assert found.line == line
    assert found.reason.startswith(f"it does not parse, {message}"), found.reason
    assert "\n" not in found.reason and "\r" not in found.reason


ROWS = {"t": [{"n": 1}]}


@pytest.mark.parametrize(
    "sql,table",
    [
        ("SELECT * FROM nope", "nope"),
        ("SELECT * FROM t JOIN nope ON 1 = 1", "nope"),
        ("SELECT * FROM db.nope", "db.nope"),
        ("WITH x AS (SELECT * FROM t) SELECT * FROM x, Nope", "nope"),
        ("SELECT * FROM t WHERE n IN (SELECT * FROM nope)", "nope"),
        ("SELECT n FROM nope", "nope"),
    ],
)
def test_execute_names_the_table_which_tables_lacks(sql, table):
    with pytest.raises(ferrosql.OptimizeError, match=f"^table '{table}' is not in `tables`$"):
        ferrosql.executor.execute(sql, tables=ROWS)


def test_execute_names_a_table_which_only_the_schema_has():
    with pytest.raises(ferrosql.ExecuteError, match="table 'nope' is not in `tables`"):
        ferrosql.executor.execute("SELECT * FROM nope", schema={"nope": {"a": "int"}}, tables=ROWS)


def test_execute_keeps_other_errors():
    with pytest.raises(ferrosql.OptimizeError, match="Column 'm' could not be resolved"):
        ferrosql.executor.execute("WITH x AS (SELECT n FROM t) SELECT m FROM x", tables=ROWS)
    assert ferrosql.executor.execute("WITH x AS (SELECT * FROM t) SELECT * FROM x", tables=ROWS).rows == [(1,)]


@pytest.mark.parametrize("call", [ferrosql.parse_one, ferrosql.parse, ferrosql.transpile, ferrosql.tokenize])
def test_token_error_says_where(call):
    sql = "select 1,\n 'ab"
    with pytest.raises(ferrosql.TokenError) as raised:
        call(sql)
    # as sqlglot: the offsets of the quoted context
    start, end = raised.value.start, raised.value.end
    assert str(raised.value) == f"Error tokenizing '{sql[start:end]}'"


def cli(*arguments, stdin=b"", cwd=None):
    command = [sys.executable, "-m", "ferrosql", *map(str, arguments)]
    done = subprocess.run(command, input=stdin, capture_output=True, cwd=cwd, timeout=60)
    return done.returncode, done.stdout.decode(), done.stderr.decode()


def test_format_stdin():
    assert cli("format", "-", stdin=b"select  '\xc3\xbc'\r\n") == (0, "select '\u00fc'\r\n", "")
    assert cli("format", "-", "--check", stdin=b"select 1\n") == (0, "", "")
    assert cli("format", "-", "--check", stdin=b"select  1\n") == (1, "", "would format <stdin>\n")
    # what stays as it was is written out, so that a filter loses nothing, but is an error
    status, out, err = cli("format", "-", stdin=b"select  1;\nselect  (\n")
    assert (status, out) == (1, "select 1;\nselect  (\n")
    assert err.startswith("<stdin>:2: not formatted: it does not parse, col ")
    status, out, err = cli("format", "-", stdin=b"\xff")
    assert (status, out) == (2, "") and err.startswith("<stdin>: ")


def test_check(tmp_path):
    models = tmp_path / "models"
    (models / "sub").mkdir(parents=True)
    (models / "items.sql").write_text("CREATE TABLE items AS SELECT 1 AS id, 2 AS price")
    script = models / "sub" / "q.sql"
    script.write_bytes(
        "\ufeffSET x = 1;\r\nSELECT id,\r\n  '\u00fc', prise FROM items;\r\n"
        "CREATE TEMPORARY VIEW v AS SELECT id FROM items;\r\nSELECT id FROM v;\r\n"
        "SELECT * FROM nope;\r\n".encode()
    )
    broken = models / "sub" / "r.sql"
    broken.write_bytes(b"SELECT nope FROM items;\r\nSELECT 'ab")
    findings = (
        f"{script}:3:8: unknown column 'prise'\n"
        f"{script}:6:15: unknown table 'nope'\n"
    )
    status, out, err = cli("check", "--names", models)
    assert status == 1 and err.startswith("hint: no --dialect")
    # one line each, though the tokenizer quotes SQL which has a line break
    assert len(out.splitlines()) == 3 and out.startswith(findings)
    # and no name of a file which cannot be read is reported
    assert out.splitlines()[2].startswith(f"{broken}:2:10: ferrosql cannot read this: Error tokenizing ")

    # a file is checked against the current folder, or against `--schema`
    query = tmp_path / "query.sql"
    query.write_text("SELECT prise FROM items\n")
    finding = (1, "query.sql:1:8: unknown column 'prise'\n")
    assert cli("check", "--names", "query.sql", cwd=tmp_path)[:2] == finding
    assert cli("check", "--names", query, "--schema", models)[0] == 1
    query.write_text("SELECT price FROM items\n")
    assert cli("check", "--names", query, "--schema", models) == (0, "", "")
    assert cli("check", "--names", query, "--schema", models, "--dialect", "duckdb") == (0, "", "")

    for arguments in (["nope.sql"], [query, "--schema", "nothing"], [query, "--dialect", "nope"]):
        status, out, err = cli("check", "--names", *arguments, cwd=tmp_path)
        assert (status, out) == (2, "") and "error: " in err, arguments
