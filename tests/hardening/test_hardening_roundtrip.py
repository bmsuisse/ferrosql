"""`generate(parse(sql))` is stable on the second pass, and the formatter keeps meaning and comments."""

import random

import pytest
from lineagegen import Lineage
from querygen import Query
from test_hardening_engine import QUERIES

import ferrosql

CORPUS = (
    [Query(seed).query() for seed in range(400)]
    + [Lineage(seed).query()[0] for seed in range(150)]
    + [sql for sql in QUERIES if "//" not in sql]
)
DIALECTS = [
    "duckdb", "databricks", "spark", "bigquery", "snowflake", "postgres", "tsql", "mysql", "clickhouse",
    "trino", "oracle", "redshift", "hive", "sqlite", None,
]  # fmt: skip


@pytest.mark.parametrize("dialect", DIALECTS)
def test_generate_is_stable(dialect):
    refused = 0
    for sql in CORPUS:
        # Both have their own xfail test below.
        if dialect is None and ("lambda" in sql or "//" in sql):
            continue
        try:
            first = ferrosql.transpile(sql, "duckdb", dialect)[0]
        except (ferrosql.SqlglotError, ValueError):
            refused += 1
            continue
        second = ferrosql.parse_one(first, dialect).sql(dialect)
        assert ferrosql.parse_one(second, dialect).sql(dialect) == second, sql
    assert refused < len(CORPUS) / 20


def with_comments(seed, sql):
    r = random.Random(seed)
    marks = []
    tokens = ferrosql.tokenize(sql, "duckdb")
    for token in sorted(r.sample(tokens, min(4, len(tokens))), key=lambda token: -token.start):
        mark = f"mark{len(marks)}x"
        marks.append(mark)
        comment = r.choice([f"/* {mark} */ ", f"-- {mark}\n"])
        sql = sql[: token.start] + comment + sql[token.start :]
    return sql, marks


def meaning(sql):
    return ferrosql.parse_one(sql, "duckdb").sql("duckdb", comments=False)


@pytest.mark.parametrize(
    "options", [{}, {"width": 20, "indent": 4, "comma": "leading", "keyword_case": "upper"}], ids=["default", "narrow"]
)
def test_format(options):
    checked = refused = 0
    for seed, sql in enumerate(CORPUS):
        sql, marks = with_comments(seed, sql)
        try:
            want = meaning(sql)
        except ferrosql.SqlglotError:
            continue
        checked += 1
        out = ferrosql.format_sql(sql, "duckdb", **options)
        if out.unchanged:
            refused += 1
            assert out.sql == sql
            continue
        assert meaning(out.sql) == want, sql
        assert [out.sql.count(mark) for mark in marks] == [1] * len(marks), sql
        assert ferrosql.format_sql(out.sql, "duckdb", **options).sql == out.sql, sql
    assert checked > len(CORPUS) / 2 and refused < checked / 50


@pytest.mark.xfail(reason="`//` written to the default dialect cannot be parsed back", strict=True)
def test_integer_division_to_default_dialect():
    ferrosql.parse_one(ferrosql.transpile("SELECT a // 2 FROM t", "duckdb", None)[0])


@pytest.mark.xfail(reason="DuckDB lambda written to the default dialect cannot be parsed back", strict=True)
def test_lambda_to_default_dialect():
    ferrosql.parse_one(ferrosql.transpile("SELECT list_transform(x, lambda z: z + 1) FROM t", "duckdb", None)[0])


@pytest.mark.xfail(reason="generator drops a comment written between `a.` and `*`", strict=True)
def test_comment_before_a_qualified_star():
    assert "mark" in ferrosql.parse_one("SELECT a./* mark */* FROM t AS a", "duckdb").sql("duckdb")


@pytest.mark.xfail(reason="formatter refuses a commented query it would have changed", strict=True)
def test_format_commented_join_condition():
    sql = (
        'SELECT (ABS(t1.a) + t1.a) AS c0, -(t2.b) AS c1, RANK() OVER (PARTITION BY t2.b ORDER BY t2.b DESC) '
        'AS c2 FROM t AS t1 RIGHT JOIN t AS t2 /* c3x */ ON (t1.b = t2.b AND t2.b IS DISTINCT FROM t2.a) OR '
        '(t1.b = t2.b) WHERE NOT EXISTS (SELECT 1 FROM u AS u5 WHERE u5.c = t1.b AND u5.c NOT BETWEEN -2 AND '
        'u5.c)'
    )
    assert not ferrosql.format_sql(sql, "duckdb").unchanged
