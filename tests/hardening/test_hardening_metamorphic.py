"""Deterministic metamorphic property tests: round-trip, comments, optimizer oracle, hostile mutations."""

from __future__ import annotations

import random
import re
from typing import Literal

import duckdb
import pytest

import ferrosql
from ferrosql.errors import SqlglotError
from ferrosql.optimizer import optimize

DIALECTS: tuple[str, ...] = (
    "duckdb",
    "databricks",
    "postgres",
    "sqlite",
    "snowflake",
    "bigquery",
    "tsql",
    "mysql",
)

SEED_QUERIES: tuple[str, ...] = (
    "SELECT a, b FROM t WHERE a > 1 AND b IS NOT NULL ORDER BY a DESC",
    "SELECT a, COUNT(*) AS cnt FROM t GROUP BY a HAVING COUNT(*) > 1",
    "WITH c AS (SELECT a, b FROM t WHERE a <> 0) SELECT c.a, SUM(c.b) AS s FROM c GROUP BY c.a",
    "SELECT CASE WHEN a > 0 THEN 'pos' WHEN a < 0 THEN 'neg' ELSE 'zero' END AS s FROM t",
    "SELECT COALESCE(a, 0) + b AS total FROM t",
    "SELECT a FROM t1 INNER JOIN t2 ON t1.id = t2.id WHERE t1.v > 0",
    "SELECT a FROM t1 LEFT JOIN t2 ON t1.id = t2.id",
    "SELECT a, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v DESC) AS rn FROM t",
    "SELECT a FROM t1 UNION ALL SELECT a FROM t2",
    "SELECT DISTINCT a, b FROM t WHERE a IN (1, 2, 3)",
)

OPTIMIZER_SCHEMA: dict[str, dict[str, str]] = {
    "a": {"id": "INT", "grp": "INT", "val": "INT", "label": "VARCHAR"},
    "b": {"id": "INT", "a_id": "INT", "score": "DOUBLE", "flag": "BOOLEAN"},
}


def _gen_random_select(rng: random.Random) -> str:
    cols = ["t.id", "t.grp", "t.val", "COALESCE(t.val, 0)", "CASE WHEN t.val > 0 THEN 1 ELSE 0 END"]
    n_proj = rng.randint(1, 3)
    projs = [f"{rng.choice(cols)} AS c{i}" for i in range(n_proj)]
    preds = [
        "t.id > 0",
        "t.grp = 1",
        "t.val IS NOT NULL",
        "t.val IS NULL",
        "t.id IN (1, 2, 3)",
        "t.val BETWEEN 0 AND 10",
    ]
    n_preds = rng.randint(1, 3)
    where = f" {rng.choice(['AND', 'OR'])} ".join(rng.sample(preds, n_preds))
    sql = f"SELECT {', '.join(projs)} FROM tbl AS t WHERE {where}"
    if rng.random() < 0.35:
        sql = f"WITH src AS (SELECT id, grp, val FROM tbl) SELECT s.id, s.val FROM src AS s WHERE s.id > {rng.randint(0, 2)}"
    return sql


def _build_random_queries(count: int = 80, seed: int = 2027) -> list[str]:
    rng = random.Random(seed)
    return [_gen_random_select(rng) for _ in range(count)]


@pytest.mark.parametrize("dialect", DIALECTS)
def test_parse_generate_idempotence(dialect: str) -> None:
    queries = list(SEED_QUERIES) + _build_random_queries(count=10, seed=101)
    for sql in queries:
        first = ferrosql.parse_one(sql, read=dialect).sql(dialect)
        second = ferrosql.parse_one(first, read=dialect).sql(dialect)
        assert second == first, f"[{dialect}] not idempotent:\n  0: {sql}\n  1: {first}\n  2: {second}"


COMMENT_CASES: tuple[str, ...] = (
    """
    -- top comment
    SELECT
        a, -- col a comment
        /* inline block */ b
    FROM t
    WHERE a > 0 -- filter comment
    """,
    """
    WITH c AS (
        -- cte comment
        SELECT id, val FROM t
    )
    SELECT /* keep me */ id, val
    FROM c
    ORDER BY id -- order comment
    """,
    """
    SELECT a FROM t1 -- first branch
    UNION ALL
    SELECT a FROM t2 /* second branch */
    """,
)


def _comment_tokens(sql: str) -> list[str]:
    tokens = re.findall(r"--[^\n]*|/\*.*?\*/", sql, flags=re.S)
    return [re.sub(r"\s+", " ", t).strip() for t in tokens]


@pytest.mark.parametrize("style", ["default", "sqlfmt"])
@pytest.mark.parametrize("sql", COMMENT_CASES)
def test_formatter_comment_preservation_and_idempotence(sql: str, style: Literal["default", "sqlfmt"]) -> None:
    expected = sorted(_comment_tokens(sql))
    once = ferrosql.format_sql(sql, dialect="duckdb", style=style).sql
    twice = ferrosql.format_sql(once, dialect="duckdb", style=style).sql
    assert sorted(_comment_tokens(once)) == expected, f"[{style}] comments changed:\n{once}"
    assert twice == once, f"[{style}] format not idempotent:\n1:\n{once}\n2:\n{twice}"


def _setup_duckdb_fixture() -> duckdb.DuckDBPyConnection:
    con = duckdb.connect(":memory:")
    con.execute("CREATE TABLE a (id INT, grp INT, val INT, label VARCHAR)")
    con.execute("CREATE TABLE b (id INT, a_id INT, score DOUBLE, flag BOOLEAN)")
    con.execute(
        "INSERT INTO a VALUES (1, 1, 10, 'x'), (2, 1, NULL, 'y'), (3, 2, -5, 'z'), (4, 2, 0, NULL), (5, 3, 20, 'x')"
    )
    con.execute(
        "INSERT INTO b VALUES (10, 1, 1.5, TRUE), (11, 1, NULL, FALSE), (12, 2, 3.0, TRUE), (13, 3, -1.0, NULL)"
    )
    return con


def _optimizer_queries() -> list[str]:
    rng = random.Random(42)
    base = [
        "SELECT a.id, a.val FROM a WHERE (a.grp = 1 AND TRUE) OR FALSE ORDER BY a.id",
        "SELECT a.id FROM a WHERE a.val IS NULL OR a.val > 0 ORDER BY a.id",
        "SELECT a.id FROM a WHERE NOT (a.grp = 2 AND a.val < 0) ORDER BY a.id",
        "SELECT a.id, b.score FROM a INNER JOIN b ON a.id = b.a_id WHERE b.flag = TRUE ORDER BY a.id, b.score",
        "SELECT a.id, b.score FROM a LEFT JOIN b ON a.id = b.a_id ORDER BY a.id, b.id",
        "WITH c1 AS (SELECT id, grp, val FROM a WHERE id >= 2), c2 AS (SELECT id, val FROM c1 WHERE grp <= 2) SELECT id, val FROM c2 ORDER BY id",
        "SELECT sub.id, sub.v FROM (SELECT id, COALESCE(val, -1) AS v FROM a) AS sub WHERE sub.v >= 0 ORDER BY sub.id",
        "SELECT a.grp, COUNT(*) AS cnt, SUM(COALESCE(a.val, 0)) AS s FROM a GROUP BY a.grp HAVING COUNT(*) >= 1 ORDER BY a.grp",
        "SELECT DISTINCT a.label FROM a ORDER BY a.label NULLS LAST",
        "SELECT id FROM a WHERE grp = 1 UNION ALL SELECT id FROM a WHERE grp = 2 ORDER BY id",
        "SELECT a.id, CASE WHEN a.val > 0 THEN 'p' WHEN a.val < 0 THEN 'n' ELSE 'z' END AS k FROM a ORDER BY a.id",
        "SELECT a.id FROM a WHERE a.id IN (SELECT b.a_id FROM b WHERE b.score > 0) ORDER BY a.id",
    ]
    preds = [
        "a.grp = 1",
        "a.grp = 2",
        "a.val > 0",
        "a.val IS NULL",
        "a.val IS NOT NULL",
        "a.id IN (1, 3, 5)",
        "a.id BETWEEN 2 AND 4",
        "a.label = 'x'",
    ]
    for _ in range(30):
        chosen = rng.sample(preds, rng.randint(1, 3))
        op = f" {rng.choice(['AND', 'OR'])} "
        expr = op.join(chosen)
        if rng.random() < 0.3:
            expr = f"NOT ({expr})"
        base.append(f"SELECT a.id, a.val FROM a WHERE {expr} ORDER BY a.id")
    return base


def test_optimizer_row_equivalence_duckdb() -> None:
    con = _setup_duckdb_fixture()
    try:
        for sql in _optimizer_queries():
            orig = con.execute(sql).fetchall()
            opt_sql = optimize(ferrosql.parse_one(sql, read="duckdb"), schema=OPTIMIZER_SCHEMA, dialect="duckdb").sql(
                "duckdb"
            )
            got = con.execute(opt_sql).fetchall()
            assert got == orig, f"optimizer changed rows:\n  orig: {sql}\n  opt:  {opt_sql}\n  {orig} != {got}"
    finally:
        con.close()


def test_hostile_mutations_never_panic() -> None:
    rng = random.Random(99)
    fragments = ["SELECT", "FROM", "WHERE", "CASE", "WHEN", "END", "(", ")", "'a'", "/*c*/", "--d\n", ".", ",", "::", "INT"]
    for _ in range(100):
        sql = " ".join(rng.choices(fragments, k=rng.randint(1, 12)))
        dialect = rng.choice(DIALECTS)
        for fn in (
            lambda s=sql, d=dialect: ferrosql.parse(s, read=d),
            lambda s=sql, d=dialect: ferrosql.transpile(s, read=d, write="duckdb"),
            lambda s=sql, d=dialect: ferrosql.format_sql(s, dialect=d),
            lambda s=sql, d=dialect: ferrosql.partial_lineage(s, dialect=d),
        ):
            try:
                fn()
            except (SqlglotError, ValueError, RecursionError):
                pass
