"""The executor on Python objects, the errors it raises, the generated Python and the classes around a query."""

import datetime as dt
import importlib
import pickle
import re
import unittest

from parity import SQLGLOT_ERRORS, Differences, ferrosql, outcome, sqlglot  # noqa: F401

import sqlglot.executor as expected_executor
from sqlglot.executor.env import ENV as EXPECTED_ENV
from sqlglot.executor.python import Python as ExpectedPython
from sqlglot.executor.python import PythonExecutor as ExpectedPythonExecutor
from sqlglot.executor.table import Table as ExpectedTable
from sqlglot.executor.table import ensure_tables as expected_ensure_tables
from sqlglot.planner import Plan as ExpectedPlan

executor = importlib.import_module("ferrosql.executor")
env = importlib.import_module("ferrosql.executor.env")
python = importlib.import_module("ferrosql.executor.python")
table_module = importlib.import_module("ferrosql.executor.table")
planner = importlib.import_module("ferrosql.planner")

UTC = dt.timezone.utc
OBJECTS = [
    {
        "i": 5, "f": 2.5, "s": "it's \"q\" \\ \n\r\t", "d": dt.date(2024, 3, 5), "ts": dt.datetime(2024, 3, 5, 10, 11, 12, 13),
        "tz": dt.datetime(2024, 3, 5, 1, tzinfo=UTC), "tm": dt.time(10, 11, 12, 13), "td": dt.timedelta(days=1, seconds=5),
        "arr": [1, "a", None], "tup": (1,), "st": {3, 1}, "dct": {"k": [1.5], "l": None},
    },
    {
        "i": -3, "f": float("nan"), "s": "plain", "d": dt.date(1, 1, 1), "ts": dt.datetime(9999, 12, 31, 23),
        "tz": dt.datetime(2000, 1, 1, tzinfo=dt.timezone(dt.timedelta(hours=-5))), "tm": dt.time(0, 0),
        "td": dt.timedelta(microseconds=-1), "arr": [], "tup": (), "st": set(), "dct": {},
    },
]
COLUMNS = list(OBJECTS[0])

# inferring a schema fails on a set or a timedelta, so the objects come with one
TYPES = ("int", "double", "text", "date", "timestamp", "timestamptz", "time", "interval", "array<int>", "unknown", "unknown", "json")
SCHEMA = {"t": dict(zip(COLUMNS, TYPES))}

# one row each, for expressions whose error would hide the other rows
ONE = [OBJECTS[0]]

OBJECT_EXPRESSIONS = [
    *COLUMNS,
    *(f"{c} = {c}" for c in COLUMNS),
    *(f"{c} < {c}" for c in COLUMNS),
    *(f"NOT {c}" for c in COLUMNS),
    *(f"CAST({c} AS TEXT)" for c in COLUMNS),
    *(f"SAFE_CONCAT(ARRAY({c}), STRUCT({c} AS k))" for c in COLUMNS),
    *(f"LENGTH({c})" for c in COLUMNS),
    *(f"ARRAY_ANY({c}, x -> x = 1)" for c in COLUMNS),
    *(f"{c}[0]" for c in COLUMNS),
    *(f"{c}[1:2]" for c in COLUMNS),
    *(f"SUBSTRING({c}, 2)" for c in COLUMNS),
    *(f"SUBSTRING({c}, -1, 1)" for c in COLUMNS),
    *(f"SUBSTRING({c}, 0)" for c in COLUMNS),
    *(f"ABS({c})" for c in COLUMNS),
    *(f"-{c}" for c in COLUMNS),
    *(f"INT({c})" for c in COLUMNS),
    "tz < ts", "tz - tz", "ts - ts", "d - d", "d - ts", "ts + td", "d + td", "td + d", "d - td", "td + td", "td - td",
    "td * 2", "2 * td", "td * 1.5", "td / 2", "td / 0", "td / td", "td / (td - td)", "td / 'a'", "td % td", "td % (td - td)",
    "td % 2", "-td % INTERVAL '7' SECOND", "td % -td", "tup + tup", "tup = tup", "st - st", "st = st", "dct = dct",
    "st < st", "ts + INTERVAL '10000000' DAY", "CAST(tm AS TIME)", "CAST(ts AS TIME)", "CAST(tz AS TIMESTAMP)",
    "CAST(ts AS DATE)", "CAST(d AS TIMESTAMP)", "CAST(i AS TIME)", "CAST(i AS DATE)", "CAST(arr AS INT)", "CAST(arr AS DOUBLE)",
    "EXTRACT(HOUR FROM tm)", "EXTRACT(MINUTE FROM ts)", "EXTRACT(SECOND FROM tm)", "EXTRACT(MICROSECOND FROM ts)",
    "EXTRACT(YEAR FROM tm)", "EXTRACT(HOUR FROM d)", "EXTRACT(WEEK FROM ts)", "YEAR(tm)", "DATEDIFF(i, i)",
    "arr[1]", "arr[-1]", "arr[5]", "arr['a']", "dct['k']", "dct['zz']", "s[1]", "i[0]", "arr[1:]", "arr[:2]", "s[1:3]",
    "ARRAY(1, 2, 3)[TRY_CAST('1' AS INT)]", "arr[i:]", "arr[s:]", "dct[1:2]", "arr[CAST(f AS INT):]",
    "REVERSE(arr)", "LEFT(arr, 2)", "RIGHT(arr, 2)", "LEFT(s, 'a')", "LEFT(dct, 1)", "REVERSE(dct)",
    "ARRAY_CONCAT(arr, arr)", "arr || arr", "arr * 2", "2 * s", "s * -1", "arr + arr", "arr + tup",
    "ARRAY_TO_STRING(ARRAY(s, NULL), '-')", "ARRAY_TO_STRING(arr, '-')",
    "CAST(f AS INT)", "CAST('inf' AS DOUBLE)", "CAST('-inf' AS DOUBLE)", "CAST('nan' AS DOUBLE)", "CAST('1e300' AS DOUBLE)",
    "CAST(ARRAY(1e300, 1e-7, 100.0, -0.0) AS TEXT)", "CAST(CAST('nan' AS DOUBLE) AS INT)", "CAST(CAST('inf' AS DOUBLE) AS INT)",
    "UNIX_TO_TIME(1e30)", "UNIX_TO_TIME(1) < UNIX_TO_TIME(2)", "UNIX_TO_TIME(i)", "UNIX_TO_TIME(s)",
    "POW(2.0, 10000)", "POW(0, -1)", "POW(-8, 0.5)", "POW(-2.5, -1.5)", "CAST(POW(-8, 1.5) AS TEXT)", "ABS(POW(-8, 0.5))",
    "-POW(-8, 0.5)", "POW(-8, 0.5) + 1", "1 - POW(-8, 0.5)", "POW(-8, 0.5) * POW(-8, 0.5)", "POW(-8, 0.5) / 2",
    "POW(-8, 0.5) = POW(-8, 0.5)", "POW(-8, 0.5) < 1", "NOT POW(-8, 0.5)", "0 % -3.0", "-4.0 % 2", "4.0 % -2", "-0.0 % 5", "i % -i", "f % -f",
    "s % arr", "'x' % arr", "'x%s' % arr", "'%r!' % arr", "'100%%' % arr", "'%' % arr", "'%s %s' % arr", "'%d' % arr",
    "'x' % dct", "'%s' % i", "'%r' % s", "'x' % i", "'%s' % tup", "'%s%s' % tup", "'%s-%s' % tup", "'' % tup",
    "1 << -1", "1 >> -1", "i & f", "~f", "TRUE & FALSE", "TRUE | FALSE", "TRUE ^ TRUE",
    "STRPOS(s, 'q')", "LOCATE('t', s, -2)", "LOCATE('t', s, 'a')", "ROUND(12345, -2)", "ROUND(12350, -2)", "ROUND(1, -40)",
    "ROUND(1234.5, -2)", "ROUND(f, -500)", "ROUND(CAST('inf' AS DOUBLE), 2)", "ROUND(CAST('nan' AS DOUBLE), -1)", "ROUND(s)",
    "ROUND(f, 'a')", "ORD(s)", "ORD(i)", "TRIM(i)", "TRIM(s, i)", "LOWER(i)", "CONCAT_WS('-', i)", "CONCAT_WS(i, s)",
    "MAP(ARRAY('k', 'k'), ARRAY(1, 2))", "MAP(ARRAY(arr), ARRAY(1))", "MAP(arr)", "MAP()", "STRUCT(1 AS k, 2 AS k)",
    "STR_TO_TIME(s, '%Y')", "STRFTIME(s, '%Y')", "STRFTIME('2024-03-05 13:14:15.5', '%Y %y %m %d %H %I %p %M %S %f %j %B %b %A %a %% %q %')",
    "STR_TO_TIME('69 Mar Tuesday 01 PM .5', '%y %b %A %I %p .%f')", "STR_TO_TIME('12 march wed am', '%y %B %a %p')",
    "STR_TO_TIME('68%', '%y%%')", "STR_TO_TIME('x', '%y')", "STR_TO_TIME('2024x', '%Y')", "STR_TO_TIME('2024', '%Y-')",
    "STR_TO_TIME('2024', '%q')", "STR_TO_TIME('foo', '%b')", "STR_TO_TIME('2023-02-29', '%Y-%m-%d')",
    "TIME_STR_TO_TIME(s)", "DATE_STR_TO_DATE(s)", "JSON_EXTRACT(dct, '$.k[0]')", "JSON_EXTRACT(dct, '$.k.x')",
    "JSON_EXTRACT(dct, '$.l.x')", "JSON_EXTRACT(arr, '$[-1]')", "JSON_EXTRACT(arr, '$[9]')", "JSON_EXTRACT(s, '$.a')",
    "nope(i)", "IF(i, 1)", "x IN (1)",
    *(f"INTERVAL '2' {u}" for u in ("WEEK", "DAY", "HOUR", "MINUTE", "SECOND", "MILLISECOND", "MICROSECOND", "MONTH", "YEAR")),
    "INTERVAL '1.5' DAYS", "INTERVAL 'a' DAY", "INTERVAL '2' MILLISECONDS",
    "CAST(ARRAY(d, ts, tz, tm, td, s, st, dct, tup, 'a''b', '') AS TEXT)", "CAST(ARRAY(td - td, UNIX_TO_TIME(0.5)) AS TEXT)",
    "CAST(ARRAY(POW(-8, 0.5), 1 / POW(-8, 0.5), CAST('-inf' AS DOUBLE)) AS TEXT)", "POW(-8, 0.5) = 1", "1 / POW(-8, 0.5)",
    "POW(-1e300, 1.5)", "UNIX_TO_TIME(1e12)", "dct | dct", "arr[1:2:0]", "STRUCT(1 AS a) | STRUCT(2 AS b)",
]

# rows of numbers, for what aggregates and sets do with them
NUMBERS = {
    "n": [{"i": i, "f": f, "s": s, "a": [i]} for i, f, s in [
        (1, 1e16, "a"), (9, 1.0, "b"), (17, 1e-16, "a"), (25, -1.5, None), (33, 0.5, "c"), (-1, 2.0 ** 70, "d"),
        (-2, -0.0, "e"), (None, None, None), (1, float("inf"), "a"), (65, float("-inf"), "f"),
    ]],
    "m": [{"i": i, "f": f} for i, f in [(41, 1.5), (49, 2.5), (1, 1.0), (57, -2.5), (None, None), (2 ** 61, 1e40)]],
    "big": [{"i": i * 2 ** 16} for i in range(40)],
    "e": [],
}

QUERIES = [
    "SELECT ARRAY_UNIQUE_AGG(i) AS x FROM n", "SELECT ARRAY_UNIQUE_AGG(f) AS x FROM n", "SELECT ARRAY_UNIQUE_AGG(i) AS x FROM big",
    "SELECT ARRAY_UNIQUE_AGG(a) AS x FROM n", "SELECT DISTINCT a FROM n", "SELECT a FROM n UNION SELECT a FROM n",
    "SELECT i FROM n UNION SELECT i FROM m", "SELECT f FROM n UNION SELECT f FROM m", "SELECT i, f FROM n UNION SELECT i, f FROM m",
    "SELECT i FROM m UNION SELECT i FROM n", "SELECT i FROM n UNION SELECT i FROM big", "SELECT i FROM big UNION SELECT i FROM n",
    "SELECT i FROM n UNION SELECT i FROM n", "SELECT i FROM big UNION SELECT i FROM big", "SELECT i FROM e UNION SELECT i FROM n",
    "SELECT i FROM n UNION SELECT i FROM e", "SELECT i FROM m UNION SELECT i FROM m ORDER BY i", "SELECT i FROM n UNION SELECT i FROM m LIMIT 3",
    "SELECT i FROM n INTERSECT ALL SELECT i FROM m", "SELECT i FROM n EXCEPT ALL SELECT i FROM m",
    "SELECT SUM(f) AS s, AVG(f) AS a FROM n", "SELECT SUM(f) AS s, AVG(f) AS a FROM m", "SELECT SUM(COALESCE(f, i)) AS s FROM n",
    "SELECT SUM(CASE WHEN i > 1 THEN i ELSE f END) AS s FROM n", "SELECT SUM(CASE WHEN i > 1 THEN s ELSE f END) AS s FROM n",
    "SELECT AVG(s) AS a FROM n", "SELECT SUM(CASE WHEN i = 1 THEN 1e100 WHEN i = 9 THEN 1.0 ELSE -1e100 END) AS s FROM n",
    "SELECT AVG(CASE WHEN i = 1 THEN 1.0 WHEN i = 9 THEN 1.1102230246251565e-16 ELSE 1e-32 END) AS s FROM n",
    "SELECT COUNT(*) AS c, SUM(i) AS s, ARRAY_AGG(i) AS a FROM e", "SELECT i, COUNT(*) AS c FROM e GROUP BY i",
    "SELECT MAX(a) AS x, MIN(a) AS y FROM n", "SELECT (SELECT i FROM n) AS x FROM m", "SELECT i FROM m WHERE i > (SELECT MAX(i) FROM e)",
    "SELECT i FROM n WHERE i IN (SELECT i FROM m)", "SELECT i FROM n WHERE i > ALL (SELECT i FROM m)",
    "SELECT i FROM n WHERE ARRAY_ANY(a, x -> x = i)", "SELECT i, f FROM n ORDER BY f DESC, i LIMIT 3 OFFSET 2",
    "SELECT i FROM n LIMIT 0", "SELECT i FROM n OFFSET 20", "SELECT i FROM n ORDER BY a DESC",
    "SELECT i FROM m WHERE i = (SELECT i, f FROM m)", "SELECT i FROM m WHERE EXISTS (SELECT i, f FROM m WHERE i > 100)",
    "SELECT i FROM n WHERE i IN (SELECT i FROM m UNION SELECT i FROM n)", "SELECT i FROM n WHERE i = ANY (SELECT i FROM m)",
    "SELECT i FROM n WHERE i >= ALL (SELECT i FROM m WHERE m.i < n.i)", "SELECT i FROM n WHERE EXISTS (SELECT 1 FROM m WHERE m.i = n.i OR n.i < 0)",
    "SELECT i, (SELECT MAX(f) FROM m WHERE m.i > n.i OR n.a = n.a) AS x FROM n", "SELECT i FROM n WHERE ARRAY_ANY(a, x -> x IN (SELECT i FROM m))",
    "SELECT i FROM n WHERE i IN (SELECT m.i FROM m WHERE m.i = n.i OR n.i IS NULL)", "SELECT ARRAY_UNIQUE_AGG(f) AS x FROM m",
    "SELECT AVG(f) AS a FROM n WHERE f > 0", "SELECT AVG(f) AS a FROM n WHERE f < 0",
    "WITH c AS (SELECT DISTINCT i FROM m) SELECT i + 1 AS x FROM c WHERE i > 1",
    "WITH c AS (SELECT i FROM m ORDER BY i LIMIT 4) SELECT a.i, b.i AS j FROM c AS a JOIN c AS b ON a.i < b.i",
    "SELECT i FROM n WHERE EXISTS (SELECT i FROM m UNION SELECT i FROM n)", "SELECT i FROM n WHERE COALESCE(ANY (SELECT i FROM m))",
    "SELECT i FROM n LIMIT 1 + 1",
    "SELECT n.i, m.f FROM n FULL JOIN m ON n.i = m.i AND n.f > 0", "SELECT n.i, m.i AS j FROM n JOIN m ON n.a = ARRAY(m.i)",
]

GENERATED = [
    "a", "t.a", '"a b"', "a + 1", "a - b * c / d % e", "a DIV b", "a = b", "a <> b", "a < b", "a <= b", "a > b", "a >= b",
    "a AND b OR NOT c", "a IS NULL", "a IS NOT NULL", "'x' IS NULL", "'x' IS NOT TRUE", "1 IS NOT NULL", "a IS TRUE", "a IN (1, 'b')",
    "a LIKE 'x%'", "a NOT LIKE 'x%'", "a ILIKE 'x\\\\y'", "a NOT ILIKE b", "a BETWEEN 1 AND 2", "CASE WHEN a THEN 1 END",
    "CASE a WHEN 1 THEN 'x' WHEN 2 THEN 'y' ELSE 'z' END", "a AS b", "ARRAY(1, 2)", "TRUE", "FALSE", "NULL", "1.5", "-a", "~a",
    "(a)", "a & b", "a | b", "a ^ b", "a << b", "a >> b", "a || b", "ARRAY(1) || b", "CAST(a AS INT)", "CAST(a AS DECIMAL(10, 2))",
    "TRY_CAST(a AS ARRAY<TEXT>)", "CONCAT(a, b)", "CONCAT_WS('-', a, b)", "COUNT(DISTINCT a)", "COUNT(DISTINCT a, b)", "COUNT(*)",
    "SUM(a)", "a / 2", "EXTRACT(YEAR FROM a)", "INTERVAL '1' DAY", "STRUCT(a AS x, 2 AS y)", "JSON_EXTRACT(a, '$.b[1].c')",
    "a -> 'x' -> 2", "ARRAY_ANY(a, x -> x > b)", "TRANSFORM(a, (X, y) -> x + y + z)", "COALESCE(a, b, c)", "IF(a, b, c)",
    "SUBSTRING(a, 1, 2)", "ROUND(a, 2)", "ABS(a)", "POW(a, 2)", "a[1]", "a[1:2]", "a[1:2:3]", "a[1:]", "UPPER(LOWER(a))",
    "TRIM(a)", "UNKNOWN_FN(a, 1)", "x ORDER BY", "SELECT a FROM t ORDER BY a DESC NULLS LAST, b", "DATEDIFF(a, b)", "CURRENT_DATE",
    "DATE_ADD(a, INTERVAL '1' DAY)", "ANY_VALUE(a)", "ARRAY_AGG(a ORDER BY b)", "GREATEST(a, b)", "NULLIF(a, b)", "STRPOS(a, b)",
]

# expressions compiled as they are, without the optimizer
EVALUATED = [
    "1 + 2", "UPPER('a') || 'b'", "CASE WHEN 1 > 2 THEN 1 ELSE CURRENT_DATE IS NULL END", "double(4)", "nope(1)", "(1)", "(1, 2)",
    "TRUE AND NULL", "FALSE OR NULL", "'a' IS NULL", "1 IS TRUE", "NULL IS NOT NULL", "NOT TRUE", "1 IN (2, 1)", "2 BETWEEN 1 AND 3",
    "0 BETWEEN 1 AND 3", "4 BETWEEN 1 AND 3", "NULL BETWEEN 1 AND 3", "DATEDIFF(1, 2)", "007", "00", "1.5e3", "0.0",
    "ARRAY_ANY(ARRAY(1), 2)", "ARRAY_ANY(ARRAY(), 2)", "ARRAY_ANY(ARRAY(1), x -> y)", "ARRAY_ANY(ARRAY(1), (x, y) -> x)",
    "ARRAY_ANY(NULL, x -> x)", "x -> 1", "CASE 1 WHEN 1 THEN 2 END", "CASE WHEN FALSE THEN 1 ELSE 2 END", "CASE WHEN FALSE THEN 1 END",
    "CAST(1 AS VARCHAR(3))", "CAST(1 AS UUID)", "CAST(1 AS DECIMAL(10, 2))", "INTERVAL '1' DAY",
    "STRUCT(1 AS a)", "COUNT(*)", "CONCAT('a')", "COALESCE(NULL)", "a.b.upper('x')", "x.y", "JSON_EXTRACT(1, '$.a')",
    "JSON_EXTRACT(ARRAY(1), '$[0]')", "1 IN UNNEST(ARRAY(1))", "~1", "-(2)",
    "ARRAY(1, 2)[0]", "ARRAY(1, 2)[0, 1]", "'abc'[1:2]", "ROUND(2.5)", "SUBSTRING('abc', 2)", "TRIM(' a ')", "LEFT('abc', 2)",
    "CAST(CAST('01:02' AS TIME) AS TIME)", "(1,)", "1 IN x", "COUNT(DISTINCT 1, 2)", "GREATEST(1, 2)", "LOG(2, 8)",
    "CONCAT_WS(',')", "CAST(x AS DATE)", "ARRAY_ANY(ARRAY(1, 2), x -> x > 1)", "EXTRACT(YEAR FROM CAST('2024-01-01' AS DATE))", "SAFE_DIVIDE(1, 0)", "1 / 0", "4 DIV 2", "STRPOS('abc', 'b')",
]

DIALECT_GENERATED = [
    ("postgres", "a || b"), ("mysql", "CONCAT(a, b)"), ("postgres", "'x' NOTNULL"), ("postgres", "a ISNULL"), ("sqlite", "a IS NOT 1"),
    ("bigquery", "JSON_EXTRACT(a, '$.x[0]')"), ("duckdb", "a[1:2]"),
]

TYPED_DIVISIONS = [(read, sql) for read in ("tsql", "postgres", "mysql", "snowflake") for sql in ("a / b", "1.5 / b", "a / 2", "CAST(a AS DOUBLE) / b")]


def rows(run, sql, **kwargs):
    """The result of a query, or the exception a step of it raised."""
    try:
        table = run(sql, **kwargs)
    except Exception as e:  # noqa: BLE001
        if type(e).__name__ != "ExecuteError" or e.__cause__ is None:
            raise
        return "raised", type(e.__cause__).__name__
    return list(table.columns), [repr(row) for row in table.rows]


def normalized(plan):
    """A plan's repr without ids, its lines sorted: dependencies are a set."""
    return sorted(re.sub(r"\(\d+\)", "()", line) for line in repr(plan).split("\n"))


def step_view(step):
    return (
        step.name,
        step.type_name,
        [e.sql() for e in step.projections],
        step.condition and step.condition.sql(),
        sorted(step_view(d)[0] or "" for d in step.dependencies),
    )


class TestExecutorObjects(Differences, unittest.TestCase):
    def compare(self, case, sql, tables, **kwargs):
        self.check(
            case,
            outcome(rows, expected_executor.execute, sql, tables=tables, **kwargs),
            outcome(rows, executor.execute, sql, tables=tables, **kwargs),
        )

    def test_objects(self):
        for e in OBJECT_EXPRESSIONS:
            self.compare(e, f"SELECT {e} AS x FROM t", {"t": ONE}, schema=SCHEMA)
            self.compare((e, 2), f"SELECT {e} AS x FROM t", {"t": OBJECTS}, schema=SCHEMA)

    def test_inferred_types(self):
        for value in [
            1, 2**40, 2**70, 1.5, float("nan"), "a", True, None, dt.date(2020, 1, 1), dt.datetime(2020, 1, 1),
            dt.datetime(2020, 1, 1, tzinfo=UTC), dt.time(1), (1,), [1], [], {"k": 1}, {1}, dt.timedelta(1),
        ]:
            for sql in ["SELECT a FROM t", "SELECT a || a AS x FROM t", "SELECT a / 2 AS x FROM t", "SELECT CONCAT(a, 'z') AS x FROM t"]:
                with self.subTest(value=repr(value), sql=sql):
                    # here sqlglot's ValueError is its refusal to type the value, which is compared too
                    self.assertEqual(
                        outcome(rows, executor.execute, sql, tables={"t": [{"a": value}]}),
                        outcome(rows, expected_executor.execute, sql, tables={"t": [{"a": value}]}),
                    )

    def test_queries(self):
        for sql in QUERIES:
            self.compare(sql, sql, NUMBERS)

    def test_string_union(self):
        # string hashes differ between processes, so only the rows are compared, not their order
        tables = {"a": [{"s": c} for c in "qwertyq"], "b": [{"s": c} for c in "asdfq"]}
        sql = "SELECT s FROM a UNION SELECT s FROM b"
        ordered = lambda run: sorted(run(sql, tables=tables).rows)  # noqa: E731
        self.check(sql, outcome(ordered, expected_executor.execute), outcome(ordered, executor.execute))

    def test_names(self):
        cases = [
            ("SELECT * FROM x", None, {"x": []}),
            ("SELECT * FROM db.x", None, {"db": {"x": [{"a": 1}]}}),
            ("SELECT * FROM x", None, {"db": {"x": [{"a": 1}]}, "eb": {"x": [{"a": 2}]}}),
            ("SELECT * FROM c.db.x", None, {"c": {"db": {"x": [{"a": 1}]}}}),
            ("SELECT * FROM x", None, {"a": {"b": {"c": {"x": [{"a": 1}]}}}}),
            ("SELECT * FROM x", None, {"x": [{"a": 1}, {"b": 2}]}),
            ("SELECT * FROM x", None, {"x": [{"a": object()}]}),
            ("SELECT a FROM x", {"x": {"a": "INT"}}, {"x": [{"a": 1}]}),
            ("SELECT a FROM x", {"x": {"a": sqlglot.exp.DataType.build("int")}}, {"x": [{"a": 1}]}),
            ("SELECT a FROM db.x", {"x": {"a": "INT"}}, {"db": {"x": [{"a": 1}]}}),
            ("SELECT * FROM x", None, {"x": [{"a": 2 ** 40, "b": {1}, "c": (1,), "d": None}]}),
        ]
        for sql, schema, tables in cases:
            with self.subTest(sql=sql, tables=str(tables)):
                expected_schema = schema
                if schema and not isinstance(schema["x"]["a"], str):
                    schema = {"x": {"a": ferrosql.expressions.DataType.build("int")}}
                self.check(
                    (sql, str(tables)),
                    outcome(rows, expected_executor.execute, sql, schema=expected_schema, tables=tables),
                    outcome(rows, executor.execute, sql, schema=schema, tables=tables),
                )

    def test_numpy(self):
        try:
            import numpy as np
        except ImportError:
            self.skipTest("numpy")
        tables = {"t": [{"b": np.bool_(True), "i": np.int64(3), "u": np.uint8(2), "f": np.float32(1.5)}]}
        self.compare("numpy", "SELECT b, i + u AS x, f FROM t", tables)

    def test_custom_functions(self):
        def echo(*args):
            return args

        def fail(*args):
            raise KeyError("boom")

        for function in (echo, fail):
            EXPECTED_ENV["CUSTOM"] = env.ENV["CUSTOM"] = function
            try:
                for e in ["custom(*)", "custom(i, f, s, d, ts, tz, tm, td, arr, tup, st, dct, NULL, TRUE)", "custom(CAST(i AS TEXT))"]:
                    self.compare((function.__name__, e), f"SELECT {e} AS x FROM t", {"t": ONE}, schema=SCHEMA)
            finally:
                del EXPECTED_ENV["CUSTOM"], env.ENV["CUSTOM"]

        # sqlglot hands any object on; ferrosql holds only the values it knows
        env.ENV["CUSTOM"] = lambda: object()
        try:
            self.assertEqual(outcome(rows, executor.execute, "SELECT custom() AS x"), ("ok", ("raised", "TypeError")))
        finally:
            del env.ENV["CUSTOM"]

    def test_generate(self):
        for read, sql in [("", sql) for sql in GENERATED] + TYPED_DIVISIONS + DIALECT_GENERATED:
            def generated(module, generator, annotate):
                expression = module.parse_one(sql, read=read or None)
                return generator().generate(annotate(expression))

            for annotated in (False, True):
                self.check(
                    (read, sql, annotated),
                    outcome(generated, sqlglot, ExpectedPython, self.annotate(sqlglot, annotated)),
                    outcome(generated, ferrosql, python.Python, self.annotate(ferrosql, annotated)),
                )

    @staticmethod
    def annotate(module, wanted):
        if not wanted:
            return lambda e: e
        optimizer = importlib.import_module(f"{module.__name__}.optimizer.annotate_types")
        return lambda e: optimizer.annotate_types(e, schema={})

    def test_table(self):
        def use(table_class):
            out = []
            rows_ = [(i, "x" * i, None) for i in range(13)]
            table = table_class(("a", "long_name", "n"), rows_)
            out += [repr(table), table.width, len(table), table.columns, table.to_pylist()]
            out += [table[0]["a"], table[-1]["long_name"], [reader["a"] for reader in table]]
            table.append((13, "y", 2.5))
            table.pop()
            table.pop()
            out += [len(table), repr(table_class(("a",))), table_class(["a"]).to_pylist(), len(table_class(("a",), ((1,),)))]
            copy = pickle.loads(pickle.dumps(table))
            out += [repr(copy), list(copy.rows)]
            for bad in (lambda: table[99], lambda: table.append((1,)), lambda: table_class(("a",), [(1, 2)])):
                out.append(outcome(bad))
            return out

        self.check("table", outcome(use, ExpectedTable), outcome(use, table_module.Table))

        def query(run, table_class):
            table = table_class(("a", "b"), [(1, "x"), (2, "y")])
            return rows(run, "SELECT b FROM t WHERE a > 1", tables={"t": table})

        self.check(
            "query",
            outcome(query, expected_executor.execute, ExpectedTable),
            outcome(query, executor.execute, table_module.Table),
        )

    def test_tables(self):
        nested = {"c": {"db": {"X": [{"A": 1}]}}, "d": {"db": {"X": [{"A": 2}]}}}
        flat = {"X": [{"A": 1}], "y": []}
        for tables, names, dialect in [
            (nested, ["c.db.x", "d.db.x", "db.x", "x", "c.db.z"], None),
            (flat, ["x", "y", "db.x", "z"], None),
            (flat, ["x", "X"], "snowflake"),
            ({}, ["x"], None),
        ]:
            def find(module, ensure, name):
                found = ensure(tables, dialect=dialect).find(module.expressions.to_table(name, dialect=dialect))
                return None if found is None else (found.columns, list(found.rows))

            for name in names:
                self.check(
                    (str(tables), name, dialect),
                    outcome(find, sqlglot, expected_ensure_tables, name),
                    outcome(find, ferrosql, table_module.ensure_tables, name),
                )

    def test_plan(self):
        tables = {"x": [{"a": 1, "b": 2}], "y": [{"a": 1, "c": 3}]}
        schema = {"x": {"a": "int", "b": "int"}, "y": {"a": "int", "c": "int"}}
        for sql in [
            "SELECT 1 AS a",
            "SELECT a, b FROM x WHERE a > 1 LIMIT 2 OFFSET 1",
            "SELECT x.a, SUM(x.b + 1) AS s FROM x JOIN y ON x.a = y.a AND x.b < y.c WHERE y.c > 0 GROUP BY x.a HAVING SUM(y.c) > 1 ORDER BY s DESC LIMIT 1",
            "SELECT x.a FROM x LEFT JOIN y ON x.a < y.a CROSS JOIN y AS z",
            "SELECT DISTINCT a FROM x ORDER BY a + 1",
            "SELECT a FROM x UNION SELECT a FROM y ORDER BY a",
            "SELECT a FROM x EXCEPT ALL SELECT a FROM y",
            "SELECT a FROM x INTERSECT SELECT a FROM y",
            "WITH c AS (SELECT a FROM x) SELECT * FROM c UNION ALL SELECT * FROM c",
            "SELECT COUNT(*) AS c FROM x",
        ]:
            def build(module, plan_class, optimize):
                return plan_class(optimize(sql, schema, leave_tables_isolated=True))

            expected = build(sqlglot, ExpectedPlan, sqlglot.optimizer.optimize)
            got = build(ferrosql, planner.Plan, importlib.import_module("ferrosql.optimizer").optimize)
            with self.subTest(sql=sql):
                self.assertEqual(normalized(got), normalized(expected))
                self.assertEqual(step_view(got.root), step_view(expected.root))
                self.assertEqual(len(got.dag), len(expected.dag))
                self.assertEqual(len(list(got.leaves)), len(list(expected.leaves)))
                self.assertEqual(got.expression.sql(), expected.expression.sql())

            def run(executor_class, ensure, plan):
                return list(executor_class(tables=ensure(tables)).execute(plan).rows)

            self.check(
                sql,
                outcome(run, ExpectedPythonExecutor, expected_ensure_tables, expected),
                outcome(run, python.PythonExecutor, table_module.ensure_tables, got),
            )

    def test_correlated(self):
        for column in COLUMNS:
            sql = f"SELECT i FROM t WHERE EXISTS (SELECT 1 FROM t AS u WHERE u.{column} = t.{column} OR u.i > t.i)"
            self.compare(sql, sql, {"t": OBJECTS}, schema=SCHEMA)

    def test_host_values(self):
        for value in (1j, dt.time(1, 2, tzinfo=UTC)):
            sql = "SELECT a, a = a AS x FROM t"
            self.compare(repr(value), sql, {"t": [{"a": value}]}, schema={"t": {"a": "unknown"}})
        for dialect in (lambda m: "duckdb", lambda m: m.get_or_raise("duckdb")):
            def run(module, execute_):
                found = dialect(importlib.import_module(f"{module.__name__}.dialects").Dialect)
                return rows(execute_, "SELECT a // 2 AS x FROM t", dialect=found, tables={"t": [{"a": 5}]})

            self.check("dialect", outcome(run, sqlglot, expected_executor.execute), outcome(run, ferrosql, executor.execute))
        for schema in ({"t": {"a": 1}}, {"t": {"a": None}}):
            self.compare(str(schema), "SELECT a FROM t", {"t": [{"a": 1}]}, schema=schema)
        # a replaced function is what the query calls; CAST gets the `DType` itself, and may give it back
        for name, function, sql in [
            ("CAST", lambda this, to: to, "SELECT CAST(a AS TEXT) AS x FROM t"),
            ("EQ", lambda this, e: this != e, "SELECT a FROM t WHERE a = ANY (SELECT a FROM t WHERE a > 5)"),
        ]:
            found = []
            for run, functions in ((expected_executor.execute, EXPECTED_ENV), (executor.execute, env.ENV)):
                original = functions.get(name)
                functions[name] = function
                try:
                    found.append(rows(run, sql, tables={"t": [{"a": 5}, {"a": 6}]}))
                finally:
                    functions.pop(name)
                    if original:
                        functions[name] = original
            self.assertEqual(found[1], found[0], name)

    def test_raw_plans(self):
        """Plans of expressions as parsed, which the optimizer would have rewritten."""
        for sql in [
            "SELECT a FROM x AS x LIMIT ALL", "SELECT a FROM x AS x LIMIT '2' OFFSET 1", "SELECT a FROM x AS x LIMIT 1.5",
            "SELECT s.a FROM (SELECT a FROM x AS x) AS s", "SELECT a FROM x AS x ORDER BY 1", "SELECT DISTINCT a, a FROM x AS x",
            "SELECT DISTINCT a AS k FROM x AS x ORDER BY k + 1, a, k", "SELECT DISTINCT SUM(a) AS s FROM x AS x ORDER BY s",
            "SELECT a, SUM(b) FROM x AS x GROUP BY a, a HAVING a > 1 ORDER BY SUM(b + 1)", "SELECT SUM(a + 1), MAX(a + 1) FROM x AS x",
            "SELECT * FROM x AS x JOIN y AS y ON x.a = y.a JOIN y AS y ON x.b = y.c", "SELECT * FROM x AS x, y AS y",
            "SELECT a FROM x AS x UNION SELECT a FROM y AS y UNION ALL SELECT 1", "(SELECT a FROM x AS x) LIMIT 1",
            "WITH c AS (SELECT 1 AS a), c AS (SELECT 2 AS a) SELECT a FROM c AS c", "SELECT COUNT(DISTINCT a, b) FROM x AS x",
        ]:
            def view(module, plan_class):
                return normalized(plan_class(module.parse_one(sql)))

            self.check(sql, outcome(view, sqlglot, ExpectedPlan), outcome(view, ferrosql, planner.Plan))

    def test_executor_env(self):
        tables = {"x": [{"a": 1}, {"a": 2}]}
        for sql in ["SELECT DOUBLE_IT(a) AS d FROM x AS x", "SELECT NOPE(a) AS d FROM x AS x"]:
            def run(module, executor_class, plan_class, ensure):
                plan = plan_class(module.parse_one(sql))
                found = executor_class(env={"DOUBLE_IT": lambda v: v * 2}, tables=ensure(tables))
                return list(found.execute(plan).rows)

            self.check(
                sql,
                outcome(run, sqlglot, ExpectedPythonExecutor, ExpectedPlan, expected_ensure_tables),
                outcome(run, ferrosql, python.PythonExecutor, planner.Plan, table_module.ensure_tables),
            )

    def test_evaluate(self):
        for sql in EVALUATED:
            def evaluate(module, executor_class):
                run = executor_class(env={"DOUBLE": lambda v: v * 2})
                try:
                    return repr(run.context({}).eval(run.generate(module.parse_one(sql))))
                except Exception as e:  # noqa: BLE001
                    return "raised", type(e).__name__

            self.check(sql, outcome(evaluate, sqlglot, ExpectedPythonExecutor), outcome(evaluate, ferrosql, python.PythonExecutor))


if __name__ == "__main__":
    unittest.main()
