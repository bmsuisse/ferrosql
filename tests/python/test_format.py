"""`ferrosql.format_sql` over sqlglot's fixtures: nothing but the layout changes, and only once."""

import ast
import os
import pathlib
import re
import subprocess
import sys

import pytest

import ferrosql

TESTS = pathlib.Path(os.environ["SQLGLOT_DIR"]) / "tests"
STATEMENT = re.compile(r"\s*(--|/\*|\(|(SELECT|WITH|FROM|INSERT|CREATE|MERGE|UPDATE|DELETE|ALTER|COPY|PIVOT)\b)", re.I)
OPTIONS = [
    {},
    {"width": 30, "comma": "leading", "keyword_case": "upper"},
    {"width": 1, "indent": 4, "keyword_case": "lower"},
]


def fixtures():
    """Dialect and SQL of each statement of the fixture files, as sqlglot's own tests read them."""
    for path in sorted((TESTS / "fixtures").rglob("*.sql")):
        text = path.read_text()
        if path.name == "identity.sql":
            yield from (("", line) for line in text.splitlines() if line.strip())
            continue
        inherited = ""
        for block in text.split(";"):
            meta = re.findall(r"^\s*#\s*(\w+)\s*:\s*(.*)$", block, re.M)
            block = re.sub(r"^\s*#.*\n?", "", block, flags=re.M).strip()
            # The expected SQL after a query is in its dialect
            dialect = dict(meta).get("dialect", inherited).split(",")[0]
            inherited = dialect if meta else ""
            # Athena cannot be read statement by statement
            if block and dialect != "athena":
                yield dialect, block


def dialect_tests(dialect):
    """The SQL in the strings of one dialect's tests."""
    tree = ast.parse((TESTS / f"dialects/test_{dialect}.py").read_text())
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str) and STATEMENT.match(node.value):
            yield dialect, node.value


def words(sql, dialect):
    """Literals and names in order, and the comments."""
    tokens = ferrosql.tokenize(sql, dialect)
    kept = ("STRING", "NUMBER", "IDENTIFIER", "VAR")
    return (
        [(token.token_type.name, token.text) for token in tokens if token.token_type.name in kept],
        sorted(comment for token in tokens for comment in token.comments),
    )


@pytest.mark.parametrize(
    "corpus, least",
    [("fixtures", 0.98), ("databricks", 0.93), ("duckdb", 0.93), ("spark", 0.93), ("snowflake", 0.93)],
)
def test_only_the_layout_changes(corpus, least):
    cases = list(dict.fromkeys(fixtures() if corpus == "fixtures" else dialect_tests(corpus)))
    assert len(cases) > 100
    for options in OPTIONS:
        statements = left = refused = 0
        for dialect, sql in cases:
            found = ferrosql.format_sql(sql, dialect, **options)
            statements += found.statements
            left += len(found.unchanged)
            refused += sum("changed" in one.reason for one in found.unchanged)
            assert ferrosql.format_sql(found.sql, dialect, **options).sql == found.sql, sql
            if found.sql == sql:
                continue
            before, after = words(sql, dialect), words(found.sql, dialect)
            assert before[1] == after[1], sql
            if "keyword_case" not in options:
                assert before[0] == after[0], sql
                assert "".join(found.sql.split()) == "".join(sql.split()) or before[1], sql
            if not found.unchanged and "keyword_case" not in options:
                trees = [[repr(tree) for tree in ferrosql.parse(text, dialect)] for text in (sql, found.sql)]
                assert bare(trees[0]) == bare(trees[1]), sql
        print(f"{corpus} {options}: {statements - left} of {statements} formatted")
        # MySQL reads the last two dashes of `-----` as a comment, the others as signs
        assert refused <= 1
        assert (statements - left) / statements >= least


def bare(trees):
    """Without the comments, which may belong to another node on another line."""
    return [re.sub(r",?\s*_comments=\[.*?\]", "", tree, flags=re.S) for tree in trees]


def test_unchanged_and_errors():
    found = ferrosql.format_sql("select  1;\nselect  (", "duckdb")
    assert str(found) == found.sql == "select 1;\nselect  ("
    assert (found.statements, found.unchanged[0].line) == (2, 2)
    assert re.fullmatch(r'\[Unchanged\(line=2, reason="it does not parse, col 9: .+"\)\]', repr(found.unchanged))
    for options in ({"comma": "x"}, {"keyword_case": "x"}, {"dialect": "x"}):
        with pytest.raises(ValueError):
            ferrosql.format_sql("select 1", **options)


def run(*arguments):
    return subprocess.run([sys.executable, "-m", "ferrosql", "format", *arguments], capture_output=True, text=True)


def test_command(tmp_path):
    good, bad, windows = (tmp_path / name for name in ("good.sql", "bad.sql", "windows.sql"))
    good.write_bytes("select  'ü' -- é\n".encode())
    bad.write_bytes(b"select 1;\nselect  (\n")
    windows.write_bytes(b"select  1\r\n")
    files = [good, bad, windows]
    before = [path.read_bytes() for path in files]

    done = run("--check", "--dialect", "databricks", *files)
    assert done.returncode == 1
    assert done.stdout == f"would format {good}\nwould format {windows}\n"
    assert done.stderr.startswith(f"{bad}:2: not formatted: it does not parse, col 9: ") and done.stderr.count("\n") == 1
    assert [path.read_bytes() for path in files] == before

    assert run("--dialect", "databricks", *files).returncode == 0
    assert [path.read_bytes() for path in files] == ["select 'ü' -- é\n".encode(), before[1], b"select 1\r\n"]
    done = run("--check", *files)
    assert (done.returncode, done.stdout) == (0, "")

    good.write_bytes(b"\xff")
    assert run(good, windows, tmp_path / "missing.sql").returncode == 2
    assert good.read_bytes() == b"\xff"
    for wrong in (["--dialect", "x"], ["--indent", "-1"]):
        done = run(*wrong, windows)
        assert done.returncode == 2
        assert "Traceback" not in done.stderr
