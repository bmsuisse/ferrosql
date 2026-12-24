"""Record what Python sqlglot's `execute` returns, for the port scorer.

Usage: PYTHONHASHSEED=0 python3 tools/gen_executor_cases.py SQLGLOT_CHECKOUT conformance

With `PORTED_RULES=1`, `execute` optimizes with only the rules the port has, which tells a
difference in the executor from a missing rule. Needs duckdb, numpy and pandas, which tests/test_executor.py imports. Writes
`executor.jsonl` (the calls of the tests and extra edge cases) and, for the TPC-H and TPC-DS
queries, `executor_tpc.jsonl`, too large to commit. The checkout is only read.
"""

import ast
import csv
import datetime
import functools
import gzip
import hashlib
import json
import math
import os
import random
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True
ROOT = Path(sys.argv[1]).resolve()
OUT = Path(sys.argv[2])
sys.path.insert(0, str(ROOT))

from sqlglot import exp, parse_one  # noqa: E402
import sqlglot.executor as executor  # noqa: E402
from sqlglot.optimizer.optimizer import RULES  # noqa: E402
from sqlglot.executor import env  # noqa: E402
from sqlglot.executor.table import Table  # noqa: E402

real = executor.execute
if os.environ.get("PORTED_RULES"):
    names = "qualify normalize optimize_joins quote_identifiers annotate_types canonicalize simplify"
    rules = tuple(r for r in RULES if r.__name__ in names.split())
    executor.optimize = functools.partial(executor.optimize, rules=rules)
cases = {}
current = "extra"


def encode(v):
    if type(v).__module__ == "numpy":
        v = v.item()
    if v is None or isinstance(v, (bool, str, int)):
        return v
    if isinstance(v, float):
        return v if math.isfinite(v) else {"$float": repr(v)}
    if isinstance(v, datetime.datetime):
        return {"$datetime": str(v)}
    if isinstance(v, datetime.date):
        return {"$date": str(v)}
    if isinstance(v, datetime.time):
        return {"$time": str(v)}
    if isinstance(v, datetime.timedelta):
        return {"$delta": v // datetime.timedelta(microseconds=1)}
    if isinstance(v, list):
        return [encode(x) for x in v]
    if isinstance(v, tuple):
        return {"$tuple": [encode(x) for x in v]}
    if isinstance(v, dict):
        return {"$dict": [[encode(k), encode(x)] for k, x in v.items()]}
    raise TypeError(type(v))


def encode_tables(d):
    out = []
    for name, value in d.items():
        if isinstance(value, Table):
            data = {
                "$table": {
                    "columns": list(value.columns),
                    "rows": [[encode(x) for x in r] for r in value.rows],
                }
            }
        elif isinstance(value, dict):
            data = {"$map": encode_tables(value)}
        else:
            data = {"$records": [[[c, encode(x)] for c, x in row.items()] for row in value]}
        out.append([name, data])
    return out


def encode_schema(d):
    return [[k, encode_schema(v) if isinstance(v, dict) else str(v)] for k, v in d.items()]


def record(sql, schema=None, dialect=None, tables=None, shared=None):
    error = None
    try:
        result = real(sql, schema=schema, dialect=dialect, tables=tables)
        expect = {
            "columns": list(result.columns),
            "rows": [[encode(x) for x in row] for row in result.rows],
        }
    except Exception as e:
        error = e
        cause = e.__cause__
        expect = {"error": type(e).__name__, "cause": type(cause).__name__ if cause else None}
    # a built expression cannot always be written as SQL which parses back to it
    if isinstance(sql, str) or parse_one(sql.sql(dialect), dialect=dialect) == sql:
        text = sql if isinstance(sql, str) else sql.sql(dialect)
        opts = {}
        if schema:
            opts["schema"] = encode_schema(schema)
        if shared:
            opts["shared"] = shared
        elif tables:
            opts["tables"] = encode_tables(tables)
        now = env.ENV["CURRENTDATETIME"]
        if now != datetime.datetime.now:
            opts["now"] = str(now())
        body = {
            "test": current,
            "op": "execute",
            "input": text,
            "read": dialect,
            "write": None,
            "opts": opts,
            "expect": expect,
        }
        digest = hashlib.sha256(json.dumps(body, sort_keys=True).encode()).hexdigest()[:12]
        cases[f"{current}:{digest}"] = {"id": f"{current}:{digest}", **body}
    if error:
        raise error
    return result


executor.execute = record

from tests import test_executor  # noqa: E402

SKIPPED = {"test_execute_tpch", "test_execute_tpcds", "test_optimized_tpch"}


class Result(unittest.TextTestResult):
    def startTest(self, test):
        global current
        current = test.id()
        super().startTest(test)


loader = unittest.TestLoader()
names = [
    n for n in loader.getTestCaseNames(test_executor.TestExecutor) if n not in SKIPPED
]
suite = unittest.TestSuite(test_executor.TestExecutor(n) for n in names)
with mock.patch.object(test_executor.TestExecutor, "setUpClass", classmethod(lambda cls: None)):
    with mock.patch.object(test_executor.TestExecutor, "tearDownClass", classmethod(lambda cls: None)):
        run = unittest.TextTestRunner(resultclass=Result, verbosity=0).run(suite)
assert run.wasSuccessful() or os.environ.get("PORTED_RULES")

# ---- edge cases -----------------------------------------------------------------------------
current = "extra.edge"
TABLES = {
    "t": [
        {"i": 1, "f": 1.5, "s": "a", "b": True, "d": "2020-01-31", "g": 1},
        {"i": -7, "f": -0.25, "s": "B_%", "b": False, "d": "2021-03-01", "g": 2},
        {"i": None, "f": None, "s": None, "b": None, "d": None, "g": 1},
        {"i": 3, "f": 1e20, "s": "", "b": True, "d": "1999-12-31", "g": 2},
        {"i": 0, "f": 0.1, "s": "a", "b": False, "d": "2020-02-29", "g": None},
    ],
    "u": [{"i": 1, "v": "x"}, {"i": 3, "v": None}, {"i": 3, "v": "z"}, {"i": None, "v": "n"}],
}
EXPRESSIONS = [
    "i + f", "i - f", "i * f", "i / f", "i % 3", "i % -3", "f % 2", "-i", "~i", "i & 3", "i | 3",
    "i ^ 3", "i << 2", "i >> 1", "i / 0", "i / i", "s || i", "s || s", "CONCAT(s, f)", "i = f",
    "i <> f", "i < f", "i >= f", "s < 'b'", "s = i", "s < i", "b AND i", "b OR NOT b", "NOT i",
    "NOT s", "i IS NULL", "i IS NOT NULL", "b IS TRUE", "b IS NOT FALSE", "i IN (1, 3, NULL)",
    "i NOT IN (1, 3)", "i BETWEEN -1 AND 2", "s LIKE '_'", "s LIKE '%!_!%' ", "s ILIKE 'b%'",
    "CASE WHEN i > 0 THEN 'p' WHEN i < 0 THEN 'n' END", "COALESCE(i, f, 9)", "IF(b, i, f)",
    "NULLIF(i, 1)", "IFNULL(s, 'z')", "UPPER(s)", "LOWER(s)", "LENGTH(s)", "SUBSTRING(s, 2)",
    "SUBSTRING(s, -1)", "LEFT(s, 2)", "RIGHT(s, 2)", "RIGHT(s, 0)", "TRIM(s, 'a')",
    "STR_POSITION(s, '_')", "REVERSE(s)", "ABS(i)", "ABS(f)", "ROUND(f)", "ROUND(f, 1)",
    "ROUND(i, -1)", "POWER(i, 2)", "POWER(i, -1)", "CAST(i AS TEXT)", "CAST(f AS TEXT)",
    "CAST(b AS TEXT)", "CAST(f AS INT)", "CAST(s AS INT)", "CAST(i AS DOUBLE)",
    "CAST(i AS BOOLEAN)", "CAST(d AS DATE)", "CAST(d AS TIMESTAMP)", "CAST(d AS DATE) + INTERVAL '1' DAY",
    "CAST(d AS DATE) - INTERVAL '2' WEEK", "CAST(d AS TIMESTAMP) + INTERVAL '90' MINUTE",
    "CAST(d AS DATE) + INTERVAL '1' MONTH", "EXTRACT(YEAR FROM CAST(d AS DATE))",
    "DATEDIFF(CAST(d AS DATE), CAST('2000-01-01' AS DATE))", "CAST(d AS DATE) < CAST('2020-06-01' AS DATE)",
    "STRFTIME(CAST(d AS TEXT), '%Y/%j %b %A')", "ARRAY(i, f)", "[i, 2][0]", "[i, 2][5]",
    "CAST(i AS VARCHAR(3))", "CAST(i AS DECIMAL(10, 2))", "TRY_CAST(i AS TEXT)", "MD5(s)",
    "CASE i WHEN 1 THEN 2 END", "UNIX_TO_TIME(i)", "CONCAT_WS('-', s, s)",
]
QUERIES = [
    "SELECT COUNT(*), COUNT(i), SUM(i), AVG(i), MIN(i), MAX(i), SUM(f), AVG(f) FROM t",
    "SELECT MIN(s), MAX(s), COUNT(DISTINCT s), ARRAY_AGG(i) FROM t",
    "SELECT ARRAY_UNIQUE_AGG(i), SUM(DISTINCT i), SUM(i + 1) * 2 FROM t",
    "SELECT SUM(i), COUNT(*) FROM t WHERE i > 100",
    "SELECT g, SUM(i), COUNT(*) FROM t GROUP BY g",
    "SELECT g, b, COUNT(*) AS c FROM t GROUP BY g, b ORDER BY c DESC, g, b",
    "SELECT g + 1 AS h, MAX(i) FROM t GROUP BY g + 1 HAVING COUNT(*) > 1",
    "SELECT g, SUM(i) FROM t WHERE i > 100 GROUP BY g",
    "SELECT i FROM t ORDER BY i", "SELECT i FROM t ORDER BY i DESC", "SELECT s, i FROM t ORDER BY s, i",
    "SELECT DISTINCT s FROM t ORDER BY s", "SELECT i FROM t ORDER BY i + f",
    "SELECT i, f FROM t ORDER BY 2 LIMIT 2 OFFSET 1", "SELECT i FROM t LIMIT 2 OFFSET 2",
    "SELECT t.i, u.v FROM t JOIN u ON t.i = u.i", "SELECT t.i, u.v FROM t LEFT JOIN u ON t.i = u.i",
    "SELECT t.i, u.v FROM t RIGHT JOIN u ON t.i = u.i", "SELECT t.i, u.v FROM t FULL JOIN u ON t.i = u.i",
    "SELECT t.i, u.i FROM t CROSS JOIN u", "SELECT t.i, u.i FROM t, u WHERE t.i < u.i",
    "SELECT t.i, u.v FROM t JOIN u ON t.i = u.i OR t.g = u.i",
    "SELECT u.v, SUM(t.f) FROM t JOIN u ON t.i = u.i GROUP BY u.v ORDER BY u.v",
    "WITH c AS (SELECT i, g FROM t WHERE i > 0) SELECT * FROM c",
    "WITH c AS (SELECT i FROM t), e AS (SELECT i + 1 AS j FROM c) SELECT SUM(j) FROM e",
    "SELECT * FROM (SELECT i AS a FROM t) AS q WHERE a > 0",
    "SELECT i FROM t UNION SELECT i FROM u", "SELECT i, v FROM u UNION SELECT i, v FROM u",
    "SELECT i FROM t UNION ALL SELECT i FROM u", "SELECT i FROM t INTERSECT SELECT i FROM u",
    "SELECT i FROM u EXCEPT ALL SELECT i FROM t", "SELECT i FROM t EXCEPT SELECT i FROM u",
    "SELECT i FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.i = t.i)",
    "SELECT i, (SELECT COUNT(*) FROM u WHERE u.i = t.i) FROM t",
    "SELECT i FROM t WHERE i > ALL (SELECT i FROM u WHERE i IS NOT NULL)",
    "SELECT i FROM t WHERE i = ANY (SELECT i FROM u)", "SELECT i FROM t WHERE i NOT IN (SELECT i FROM u)",
    "SELECT (SELECT i FROM u) FROM t", "SELECT nope FROM t", "SELECT * FROM nope",
    "SELECT 1 UNION SELECT 9 UNION SELECT 17 UNION SELECT 25 UNION SELECT 2 UNION SELECT 1000000 UNION SELECT -1",
    "SELECT 'x' AS a, 2 AS b, NULL AS c, 1.5 AS d, TRUE AS e",
]
for expression in EXPRESSIONS:
    for dialect in (None, "postgres"):
        for sql in (f"SELECT {expression} AS x FROM t WHERE i = 1", f"SELECT {expression} AS x FROM t"):
            try:
                record(sql, dialect=dialect, tables=TABLES)
            except Exception:
                pass
for sql in QUERIES:
    try:
        record(sql, tables=TABLES)
    except Exception:
        pass

# ---- random ---------------------------------------------------------------------------------
current = "extra.random"
rng = random.Random(1)


def scalar(depth=0):
    if depth > 2 or rng.random() < 0.4:
        return rng.choice(["x.a", "x.b", "x.c", "1", "0", "2", "-3", "NULL", "0.5"])
    op = rng.choice(["+", "-", "*", "/", "%", "=", "<", ">=", "<>", "AND", "OR", "fn"])
    if op == "fn":
        return rng.choice(["ABS({})", "COALESCE({}, {})", "CASE WHEN {} THEN {} ELSE {} END"]).format(
            scalar(depth + 1), scalar(depth + 1), scalar(depth + 1)
        )
    return f"({scalar(depth + 1)} {op} {scalar(depth + 1)})"


for n in range(300):
    rows = [
        {k: rng.choice([None, -2, -1, 0, 1, 2, 3, 7]) for k in "abc"}
        for _ in range(rng.randrange(1, 7))
    ]
    rows[0] = {k: rng.randrange(-3, 4) for k in "abc"}
    shape = rng.choice(
        [
            "SELECT {e} AS r FROM x",
            "SELECT x.a FROM x WHERE {e}",
            "SELECT x.a, SUM({e}) AS s, COUNT(x.b) AS n, MIN(x.c) AS m FROM x GROUP BY x.a ORDER BY x.a",
            "SELECT x.a, x.b FROM x ORDER BY {e}, x.a DESC NULLS LAST, x.b",
            "SELECT x.a, y.b FROM x LEFT JOIN x AS y ON x.a = y.b AND {e}",
            "SELECT DISTINCT {e} AS r FROM x ORDER BY r",
            "SELECT x.a FROM x WHERE x.a IN (SELECT y.b FROM x AS y WHERE y.c < x.c)",
            "SELECT x.a, (SELECT SUM(y.b) FROM x AS y WHERE y.a = x.a) AS s FROM x",
        ]
    )
    try:
        record(shape.format(e=scalar()), tables={"x": rows})
    except Exception:
        pass

# ---- TPC ------------------------------------------------------------------------------------
main = dict(cases)
cases.clear()

from tests.helpers import FIXTURES_DIR, TPCDS_SCHEMA, TPCH_SCHEMA, load_sql_fixture_pairs  # noqa: E402

shared = {}
for kind, schema, folder in (("tpch", TPCH_SCHEMA, "tpc-h"), ("tpcds", TPCDS_SCHEMA, "tpc-ds")):
    tables = {}
    for table, columns in schema.items():
        with gzip.open(f"{FIXTURES_DIR}/optimizer/{folder}/{table}.csv.gz", "rt", newline="") as f:
            reader = csv.reader(f, delimiter="|")
            next(reader)
            rows, types = [], []
            for row in reader:
                if not types:
                    for v in row:
                        try:
                            types.append(type(ast.literal_eval(v)))
                        except (ValueError, SyntaxError):
                            types.append(str)
                rows.append(tuple(None if (t is not str and v == "") else t(v) for t, v in zip(types, row)))
        tables[table] = Table(columns=columns, rows=rows)
    shared[kind] = encode_tables(tables)
    current = f"tests.test_executor.TestExecutor.test_execute_{kind}"
    for i, (meta, sql, _) in enumerate(load_sql_fixture_pairs(f"optimizer/{folder}/{folder}.sql")):
        # without pushdown_predicates the comma joins of TPC are cross joins, which never end
        if not meta.get("execute") or os.environ.get("PORTED_RULES"):
            continue
        used = {t.name for t in parse_one(sql).find_all(exp.Table)}
        try:
            record(sql, schema=schema, tables={k: v for k, v in tables.items() if k in used}, shared=kind)
        except Exception as e:
            print(kind, i + 1, type(e).__name__, str(e)[:200])
        key = next(reversed(cases))
        cases[key]["opts"]["n"] = i + 1
        cases[key]["opts"]["used"] = sorted(used & set(tables))


def write(name, rows):
    with open(OUT / name, "w") as f:
        for row in rows:
            f.write(json.dumps(row) + "\n")


write("executor.jsonl", main.values())
write("executor_tpc.jsonl", cases.values())
for kind, tables in shared.items():
    (OUT / f"executor_{kind}.json").write_text(json.dumps(tables))
print(len(main), "cases,", len(cases), "TPC cases")
