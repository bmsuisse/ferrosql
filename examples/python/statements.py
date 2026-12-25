"""A large script, one statement at a time."""

import pathlib
import tempfile

import ferrosql

script = """-- setup
CREATE TABLE t (a STRING);
INSERT INTO t VALUES ('a;b'); /* ; */
SELECT (;
SELECT a FROM t"""

# A `str` is SQL text; a path is a file, read as it goes
with tempfile.TemporaryDirectory() as folder:
    path = pathlib.Path(folder, "script.sql")
    path.write_text(script, encoding="utf-8")
    found = []
    # `threads=0` parses on every core
    for statement in ferrosql.iter_statements(path, "databricks", threads=0):
        if statement.error:
            print(f"line {statement.line}: {statement.error}")
        else:
            print(statement.line, [e.sql("databricks") for e in statement.expressions])
        found.append((statement.line, statement.error is None))
        assert path.read_bytes()[statement.start : statement.end].decode() == statement.sql

assert found == [(2, True), (3, True), (4, False), (5, True)]
