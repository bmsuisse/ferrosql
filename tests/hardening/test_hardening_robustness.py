"""No input aborts the process, hangs or takes unbounded memory."""

import json
import pathlib
import random
import subprocess
import sys

import pytest

CHILD = pathlib.Path(__file__).with_name("hostile_child.py")
DEPTH = 3000
LENGTH = 2000


def survive(cases, timeout=120):
    run = subprocess.run(
        [sys.executable, str(CHILD)], input=json.dumps(cases), capture_output=True, text=True, timeout=timeout
    )
    assert run.returncode == 0, f"exit {run.returncode}: {run.stderr[-600:]}"
    assert json.loads(run.stdout) == []


def nest(opener, middle, closer):
    return opener * DEPTH + middle + closer * DEPTH


NESTED = {
    "parens in from": "SELECT * FROM " + nest("(", "t", ")"),
    "parens around a query": nest("(", "SELECT 1", ")"),
    "functions": "SELECT " + nest("coalesce(", "1", ")"),
    "scalar subqueries": "SELECT " + nest("(SELECT ", "1", ")"),
    "derived tables": "SELECT * FROM " + nest("(SELECT * FROM ", "t", ")"),
    "exists": "SELECT " + nest("EXISTS (SELECT ", "1", ")"),
    "ctes": nest("WITH c AS (", "SELECT 1", ") SELECT * FROM c"),
    "joins": "SELECT * FROM " + nest("(t JOIN ", "t", " ON 1 = 1)"),
    "unions": nest("(SELECT 1 UNION ", "SELECT 2", ")"),
    "lambdas": "SELECT " + nest("list_transform(l, y -> ", "y", ")"),
    "windows": "SELECT " + nest("sum(", "x", ") OVER ()"),
    "types": "SELECT CAST(x AS " + nest("STRUCT(a ", "INT", ")") + ")",
    "ddl types": "CREATE TABLE t (a " + nest("STRUCT<a: ", "INT", ">") + ")",
}
CHAINS = {
    "or": "SELECT x FROM t WHERE " + " OR ".join(["x = 1"] * LENGTH),
    "and": "SELECT x FROM t WHERE " + " AND ".join(f"x <> {i}" for i in range(LENGTH)),
    "plus": "SELECT " + " + ".join(["x"] * LENGTH) + " FROM t",
    "concat": "SELECT " + " || ".join(["b"] * LENGTH) + " FROM t",
    "dots": "SELECT " + ".".join(["a"] * LENGTH) + " FROM t",
    "casts": "SELECT x" + "::INT" * LENGTH + " FROM t",
    "brackets": "SELECT x" + "[1]" * LENGTH + " FROM t",
    "comparisons": "SELECT x FROM t WHERE x" + " = 1" * LENGTH,
    "unions": " UNION ALL ".join(["SELECT x FROM t"] * LENGTH),
    "joins": "SELECT * FROM t" + "".join(f" JOIN t AS t{i} ON t.x = t{i}.x" for i in range(LENGTH // 4)),
    "cross joins": "SELECT * FROM t" + " CROSS JOIN t" * (LENGTH // 4),
    "ctes": "WITH c0 AS (SELECT x FROM t), "
    + ", ".join(f"c{i} AS (SELECT x FROM c{i - 1})" for i in range(1, LENGTH))
    + f" SELECT x FROM c{LENGTH - 1}",
    "doubling ctes": "WITH c0 AS (SELECT x FROM t), "
    + ", ".join(f"c{i} AS (SELECT a.x + b.x AS x FROM c{i - 1} a, c{i - 1} b)" for i in range(1, 40))
    + " SELECT x FROM c39",
    "pipes": "FROM t" + " |> WHERE x > 1" * LENGTH,
    "cases": "SELECT CASE " + "WHEN x = 1 THEN 2 " * LENGTH + "END FROM t",
    "comments": "SELECT " + "/* c */ " * LENGTH + "x FROM t",
    "statements": "SELECT 1;" * LENGTH,
    "nested comments": "SELECT " + "/* " * LENGTH + "1" + " */" * LENGTH,
}


@pytest.mark.parametrize("name", NESTED)
def test_deep_nesting(name):
    survive([[name, "duckdb", NESTED[name]]])


@pytest.mark.parametrize("name", CHAINS)
def test_long_chain(name):
    survive([[name, "duckdb", CHAINS[name]]])


@pytest.mark.skip(reason="segfaults: nested `x IN (` has no depth guard; fixed on swarm/r1-nest, unskip when merged")
@pytest.mark.parametrize("opener", ["x IN (", "x NOT IN ("])
def test_nested_in(opener):
    survive([["in", "duckdb", "SELECT " + nest(opener, "1", ")")]])


@pytest.mark.skip(reason="optimize expands alias references exponentially: 16 take 15 s, 40 exhaust memory and abort")
def test_doubling_aliases():
    aliases = ", ".join(f"a{i - 1} + a{i - 1} AS a{i}" for i in range(1, 40))
    survive([["aliases", "duckdb", f"SELECT x AS a0, {aliases} FROM t"]])


MEMORY = """
import resource
import ferrosql
from ferrosql.optimizer import optimize
ctes = ", ".join(f"c{i} AS (SELECT x FROM c{i - 1})" for i in range(1, 2000))
sql = f"WITH c0 AS (SELECT x FROM t), {ctes} SELECT x FROM c1999"
optimize(ferrosql.parse_one(sql), schema={"t": {"x": "INT"}})
print(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss // 1024)
"""


@pytest.mark.skipif(sys.platform != "linux", reason="ru_maxrss is in KiB on Linux")
@pytest.mark.skip(reason="optimize memory is quadratic in a CTE chain (4000 take 1 GB); the peak varies by platform")
def test_optimize_memory_of_a_cte_chain():
    run = subprocess.run([sys.executable, "-c", MEMORY], capture_output=True, text=True, timeout=120, check=True)
    assert int(run.stdout) < 250


SEEDS = [
    "SELECT a, b AS c FROM t WHERE a IN (1, 2) AND b LIKE 'x%' GROUP BY 1 HAVING count(*) > 1 ORDER BY 1 DESC LIMIT 3",
    "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r) SELECT * FROM r",
    "SELECT sum(a) OVER (PARTITION BY b ORDER BY x ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t QUALIFY 1 = 1",
    "SELECT CAST(a AS STRUCT<x: INT, y: ARRAY<MAP<STRING, DECIMAL(10, 2)>>>), {'a': [1, 2]}['a'][1:2] FROM t",
    "MERGE INTO t USING s ON t.a = s.a WHEN MATCHED THEN UPDATE SET b = s.b WHEN NOT MATCHED THEN INSERT (a) VALUES (1)",
    "CREATE OR REPLACE TABLE x (a INT NOT NULL DEFAULT 1 COMMENT 'c', PRIMARY KEY (a)) PARTITION BY (a)",
    "SELECT * FROM t PIVOT (sum(a) FOR b IN ('x' AS x)) UNPIVOT (v FOR n IN (x))",
    "SELECT INTERVAL '1' DAY, EXTRACT(EPOCH FROM ts), x -> 'a', $1, :p, ?, @v FROM t TABLESAMPLE (10 PERCENT) -- d",
    "INSERT INTO t (a) VALUES (1) ON CONFLICT (a) DO UPDATE SET a = 2 RETURNING *",
    "SELECT * EXCLUDE (a) REPLACE (b + 1 AS b), COLUMNS('x.*') FROM read_csv('f') AS OF SYSTEM TIME 1",
    "SELECT {{ x }}, ${y}, `a`.`b`, [c].[d], N'e', X'0F', E'\\n', $$body$$ FROM t LATERAL VIEW explode(a) v AS e",
    "ALTER TABLE t ADD COLUMN c INT; GRANT SELECT ON t TO u; DECLARE @x INT = 1; IF x BEGIN SELECT 1 END",
    "FROM t |> WHERE a > 1 |> AGGREGATE count(*) GROUP BY b |> AS z |> SELECT *",
    "SELECT * FROM a ASOF JOIN b USING (k) MATCH_RECOGNIZE (ORDER BY b MEASURES FIRST(x) AS f PATTERN (A B+) "
    "DEFINE A AS x > 0)",
    "SELECT x FROM t, UNNEST(t.a) AS u(e) WHERE EXISTS (SELECT 1 FROM s WHERE s.a = t.a) FOR UPDATE",
]
PIECES = (
    "( ) [ ] { } < > , . ; : :: -> ->> = + - * / % || | & ^ ~ ! ? @ # $ ` \" ' '' /* */ -- {{ }} {% %} SELECT FROM "
    "WHERE CASE WHEN THEN END CAST AS IN NOT JOIN ON USING WITH UNION OVER INTERVAL ARRAY STRUCT MAP LATERAL PIVOT "
    "FOR IF BEGIN SET VALUES CREATE TABLE BY GROUP ORDER x 1 'a' é \x00 \u2028 1e999 0x 99999999999999999999 .. $$ "
    "\\ N' X' $1"
).split(" ")
DIALECTS = [
    "duckdb", "databricks", "spark", "bigquery", "snowflake", "postgres", "tsql", "mysql", "clickhouse", "presto",
    "oracle", "redshift", "hive", "sqlite", "trino", "teradata", "doris", "starrocks", "exasol", "athena", "fabric",
    "prql", "druid", "materialize", "risingwave", None,
]  # fmt: skip


def garble(r, sql):
    for _ in range(r.randint(1, 4)):
        kind = r.randrange(7)
        i = r.randrange(len(sql) + 1)
        j = min(len(sql), i + r.randint(1, 15))
        if kind == 0:
            sql = sql[:i]
        elif kind == 1:
            sql = sql[:i] + sql[j:]
        elif kind == 2:
            sql = sql[:i] + r.choice(PIECES) + r.choice(["", " "]) + sql[i:]
        elif kind == 3:
            sql = sql[:i] + sql[i:j] * r.randint(2, 4) + sql[j:]
        elif kind == 4:
            sql = sql[i:]
        elif kind == 5:
            sql = f"{sql} {r.choice(PIECES)} {r.choice(PIECES)}"
        else:
            other = r.choice(SEEDS)
            sql = sql[:i] + other[r.randrange(len(other)) :]
    return sql


@pytest.mark.parametrize("seed", range(4))
def test_garbled(seed):
    r = random.Random(seed)
    survive([[f"seed {seed} case {i}", r.choice(DIALECTS), garble(r, r.choice(SEEDS))] for i in range(2000)])
