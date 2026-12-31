"""Writing twice gives the same text as writing once, comments included (#24)."""

from __future__ import annotations

import ast
import collections
import functools
import os
import pathlib
import re
import time

import pytest

import ferrosql
from ferrosql.errors import ErrorLevel, SqlglotError

DIALECTS = ["databricks", "duckdb", "postgres", "tsql", "snowflake"]
HERE = pathlib.Path(__file__).parent

# What still differs on the second pass, by a piece of the input.
KNOWN = {
    "sum(sb.hep_amount) as he": "a comment before `AS alias` moves behind it; sqlglot's tests pin the first pass",
    "inner join z": "a comment before chained joins moves behind `USING`; sqlglot's tests pin the first pass",
    "a NVARCHAR(100))": "no comment: DuckDB's `TEXT(100)` is written as `TEXT` the second time",
    "v ARRAY)": "no comment: DuckDB gets `[]` for a bare `ARRAY`, which cannot be read",
    "ARRAY(/* why */ SELECT 1)": "no comment: Snowflake gets `[SELECT 1]`, which cannot be read",
}


@functools.cache
def texts() -> list[str]:
    """Every SQL with a comment in our tests and check scripts, and in sqlglot's fixtures."""
    sqlglot = pathlib.Path(os.environ["SQLGLOT_CHECKOUT"]) / "tests"
    found: list[str] = []
    for path in [*sorted(HERE.glob("*.py")), sqlglot / "test_transpile.py"]:
        if path.name != pathlib.Path(__file__).name:
            nodes = ast.walk(ast.parse(path.read_text()))
            found += [node.value for node in nodes if isinstance(node, ast.Constant) and isinstance(node.value, str)]
    for path in sorted(HERE.glob("check_scripts/*.sql")):
        found += re.split(r";[ \t]*\n", path.read_text())
    found += (sqlglot / "fixtures/identity.sql").read_text().split("\n")
    found += re.split(r";[ \t]*\n", (sqlglot / "fixtures/pretty.sql").read_text())
    return list(dict.fromkeys(text.strip() for text in found if re.search(r"/\*|--", text)))


def comments(sql: str, dialect: str) -> collections.Counter:
    return collections.Counter(c.strip() for token in ferrosql.tokenize(sql, read=dialect) for c in token.comments)


def write(sql: str, dialect: str, pretty: bool = False) -> str:
    return ";\n".join(
        ferrosql.transpile(sql, read=dialect, write=dialect, pretty=pretty, unsupported_level=ErrorLevel.IGNORE)
    )


@pytest.mark.parametrize("dialect", DIALECTS)
def test_the_second_pass_writes_what_the_first_did(dialect: str) -> None:
    different = []
    for sql in texts():
        for pretty in (False, True):
            try:
                once = write(sql, dialect, pretty)
            except SqlglotError:
                continue
            try:
                twice = write(once, dialect, pretty)
            except SqlglotError as error:
                twice = str(error)
            if once == twice:
                continue
            reason = next((KNOWN[piece] for piece in KNOWN if piece in sql), "")
            if not reason:
                different.append((sql, once, twice))
            elif not reason.startswith("no comment"):
                assert not comments(once, dialect) - comments(twice, dialect), sql
    assert not different


@pytest.mark.parametrize("dialect", DIALECTS)
def test_format_sql_is_stable(dialect: str) -> None:
    for sql in texts():
        try:
            once = ferrosql.format_sql(sql, dialect=dialect).sql
        except SqlglotError:
            continue
        assert ferrosql.format_sql(once, dialect=dialect).sql == once, sql


@pytest.mark.parametrize("dialect", DIALECTS)
@pytest.mark.parametrize(
    ("sql", "out"),
    [
        (
            "SELECT x FROM (\n-- why\nSELECT 1 AS x UNION ALL SELECT 2)",
            "SELECT x FROM (/* why */ SELECT 1 AS x UNION ALL SELECT 2)",
        ),
        ("WITH a AS (SELECT 1 AS x)\n-- why\nSELECT x FROM a", "WITH a AS (SELECT 1 AS x) /* why */ SELECT x FROM a"),
    ],
)
def test_the_cases_of_the_issue(sql: str, out: str, dialect: str) -> None:
    assert write(sql, dialect) == out
    assert write(out, dialect) == out


@pytest.mark.parametrize(
    ("dialect", "sql"),
    [
        ("postgres", "SELECT ARRAY[1] /* y */, 2"),
        ("duckdb", "SELECT ARRAY /* b */ [1] /* y */"),
        ("duckdb", "SELECT {'a': 1} /* y */"),
        ("duckdb", "SELECT MAP {1: 2} /* y */"),
        ("snowflake", "SELECT {'a': 1} /* y */"),
        ("duckdb", "SELECT * FROM a\n/* c */\n, b"),
        ("databricks", "SELECT * FROM a\n/* c */\n, b"),
        ("duckdb", "SELECT * FROM a LEFT /* c1 */ OUTER /* c2 */ JOIN b"),
    ],
)
def test_no_comment_gets_lost(dialect: str, sql: str) -> None:
    once = write(sql, dialect)
    assert comments(once, dialect) == comments(sql, dialect)
    assert write(once, dialect) == once
    assert comments(write(sql, dialect, pretty=True), dialect) == comments(sql, dialect)


@pytest.mark.parametrize("dialect", DIALECTS)
@pytest.mark.parametrize("query", ["(SELECT * FROM a UNION SELECT 2)", "FROM a"])
def test_a_comment_after_the_ctes_stays_where_no_node_takes_it(dialect: str, query: str) -> None:
    if query.startswith("FROM") and dialect not in ("databricks", "duckdb"):
        pytest.skip("no FROM-first syntax")
    sql = f"WITH a AS (SELECT 1) /* c */ {query}"
    once = write(sql, dialect)
    assert comments(once, dialect) == comments(sql, dialect)
    assert write(once, dialect) == once


# Looking into every `(` anew took half a second for 16,000 open ones, 23 ms is enough
def test_open_parentheses_with_comments_are_read_in_linear_time() -> None:
    def best(opening: str) -> float:
        times = []
        for _ in range(3):
            start = time.perf_counter()
            with pytest.raises(SqlglotError):
                ferrosql.transpile("SELECT (" + opening * 16000, read="postgres", write="postgres")
            times.append(time.perf_counter() - start)
        return min(times)

    assert best("/* c */ SELECT (") < 4 * best("SELECT (") + 0.05


@pytest.mark.parametrize(
    ("dialect", "sql"),
    [
        ("tsql", "SELECT a FROM t ORDER BY a /* c */ NULLS LAST"),
        ("tsql", "WITH x /* a */ AS (SELECT 1 AS a) SELECT a FROM x"),
        ("tsql", "ALTER /* c */ TABLE dbo.t SWITCH TO dbo.u"),
        ("databricks", "CREATE TABLE t (a STRING MASK -- c\n f)"),
    ],
)
def test_wave1_comment_fixes_are_stable(dialect: str, sql: str) -> None:
    for pretty in (False, True):
        once = write(sql, dialect, pretty)
        assert comments(once, dialect) == comments(sql, dialect), (dialect, pretty, sql, once)
        assert write(once, dialect, pretty) == once, (dialect, pretty, sql, once)
