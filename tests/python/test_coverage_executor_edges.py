"""Plans the optimizer would not make, hand built trees and rare values, run directly by the executor."""

import datetime as dt
import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot  # noqa: F401

from test_coverage_executor_objects import (
    EXPECTED_ENV, ExpectedPlan, ExpectedPythonExecutor, ExpectedTable, env, executor, expected_ensure_tables,
    expected_executor, normalized, planner, python, rows, table_module,
)

TABLES = {
    "n": [{"i": i, "j": i % 3} for i in (1, 2, 3, 4)],
    "m": [{"i": i, "k": 10 * i} for i in (2, 3, 5)],
}

# planned as written, which reaches what the optimizer rewrites away
PLANS = [
    "SELECT n.zz FROM n AS n", "SELECT q.i FROM n AS n", "SELECT n.* FROM n AS n", "SELECT * FROM missing AS missing",
    "SELECT n.i, m.k FROM n AS n JOIN m AS m ON n.i = m.i JOIN m AS m ON n.j = m.i",
    "SELECT * FROM n AS n JOIN n AS n ON n.i = n.i", "SELECT n.i FROM n AS n WHERE n.i IN (SELECT m.i FROM m AS m UNION SELECT y.k FROM m AS y)",
    "SELECT n.i FROM n AS n WHERE n.i IN (SELECT m.i, m.k FROM m AS m UNION SELECT n.i, n.j FROM n AS n)",
    "SELECT n.i FROM n AS n WHERE n.i IN (SELECT m.i / 0 FROM m AS m)", "SELECT (SELECT 1 FROM m AS m, m AS m) AS x FROM n AS n",
    "SELECT SUM(n.i), SUM(n.i) FROM n AS n", "SELECT n.i FROM n AS n LIMIT ALL",
    "WITH c AS (SELECT DISTINCT n.j FROM n AS n) SELECT c.j + 1 AS x FROM c AS c WHERE c.j > 0",
    "WITH c AS (SELECT DISTINCT n.j FROM n AS n) SELECT c.j FROM c WHERE c.j > 0",
    "SELECT n.i FROM n AS n WHERE n.i = ANY (SELECT m.i FROM m AS m)", "SELECT n.i FROM n AS n WHERE EXISTS (1)",
    "SELECT CASE WHEN FALSE THEN COALESCE(x -> x) ELSE 2 END AS x FROM n AS n",
]

# trees sqlglot's parser does not make, compiled as they are
BUILT = {
    "not a name": lambda exp: exp.Not(this="x"),
    "like one side": lambda exp: exp.Like(this=exp.Literal.string("a")),
    "in a query which is no subquery": lambda exp: exp.In(this=exp.Literal.number(1), query=exp.select("1")),
    "array any without a lambda": lambda exp: exp.ArrayAny(this=exp.Array(expressions=[])),
    "anonymous identifier": lambda exp: exp.Anonymous(this=exp.to_identifier("upper"), expressions=[exp.Literal.string("a")]),
    "rename of an empty list": lambda exp: exp.Substring(this=exp.Literal.string("abc"), start=exp.Literal.number(2), length=[]),
    "rename of a string": lambda exp: exp.Substring(this="abc", start=exp.Literal.number(2)),
    "exists of a value": lambda exp: exp.Exists(this=exp.Literal.number(1)),
    "unknown name": lambda exp: exp.var("zz"),
    "cast by name": lambda exp: exp.Anonymous(this="CAST", expressions=[exp.Literal.number(1), exp.Literal.number(2)]),
}

# the same, for the generated Python
GENERATE = {
    "cast without a type": lambda exp: exp.Cast(this=exp.column("a")),
    "concat": lambda exp: exp.Concat(expressions=[exp.column("a"), exp.column("b")]),
    "dpipe": lambda exp: exp.DPipe(this=exp.column("a"), expression=exp.column("b"), safe=False),
    "is not": lambda exp: exp.Is(this=exp.column("a"), expression=exp.null(), negate=True),
    "subscript of a name": lambda exp: exp.JSONPathSubscript(this="a"),
    "subscript of a wildcard": lambda exp: exp.JSONPathSubscript(this=exp.JSONPathWildcard()),
}

VALUES = {
    "complex": 1j, "negative complex": complex(-0.0, -2.5), "type": "DType", "short": dt.timedelta(hours=2, microseconds=5),
    "dict": {"z": 1},
}

EXPRESSIONS = [
    "CAST(c AS TEXT)", "CAST(ARRAY(c) AS TEXT)", "c = c", "c + 1", "c + c", "CONCAT(c, 'a')", "LENGTH(c)",
]

QUERIES = [
    "SELECT ORDERED(1, TRUE, FALSE)[1] + 1 AS x", "SELECT custom(ORDERED(1, TRUE, FALSE)) AS x",
    "SELECT MAP(ARRAY('a'), ARRAY(1)) | MAP(ARRAY('b'), ARRAY(2)) AS x",
    "SELECT ARRAY(1) * 100000000000000000000 AS x", "SELECT '%q' % t AS x FROM (SELECT ARRAY(1) AS t) AS s",
    'SELECT "CAST"(1, 2) AS x', 'SELECT "CAST"(NULL, 2) AS x', "SELECT CAST(1 AS INTERVAL DAY) AS x",
    "SELECT CAST(INTERVAL '2' HOUR AS TEXT) AS x", "SELECT INT() AS x", "SELECT JSON_EXTRACT(ARRAY(1), '$[*]') AS x",
    "SELECT JSON_EXTRACT(ARRAY(1), '$..a') AS x", "SELECT JSON_EXTRACT(ARRAY(1), '$[1:2]') AS x",
    "SELECT JSON_EXTRACT(ARRAY(1), '$.*') AS x", "SELECT JSON_EXTRACT(ARRAY(1), '$[0,1]') AS x",
    "SELECT JSON_EXTRACT(ARRAY(1), '$[?(@.a)]') AS x", "SELECT JSON_EXTRACT(ARRAY(1), '$[(@.a)]') AS x",
    "SELECT CAST(1 AS ARRAY<INT>) AS x", "SELECT CAST(1 AS db.udt) AS x",
    "SELECT STR_TO_TIME('0000', '%Y') AS x", "SELECT INTERVAL '999999999' DAY * 2 AS x", "SELECT -INTERVAL '999999999.5' DAY AS x",
    "SELECT INTERVAL '999999999' DAY * 2.0 AS x", "SELECT INTERVAL '999999999' DAY / 0.5 AS x",
    "SELECT INTERVAL '999999999' DAY + INTERVAL '1' DAY AS x", "SELECT INTERVAL '-999999999' DAY - INTERVAL '1' DAY AS x", "SELECT CAST(1 AS DECIMAL(10, 2)) AS x",
]

# sets of dates and tuples, and averages whose exact sum needs every rounding step
SETS = [
    f"SELECT {c} AS c FROM s {op} SELECT {c} AS c FROM r WHERE i > 1"
    for op in ("INTERSECT", "EXCEPT", "INTERSECT ALL", "EXCEPT ALL")
    for c in ("CAST(d AS DATE)", "CAST(d AS TIMESTAMP)", "ORDERED(i, TRUE, FALSE)")
]
FLOATS = {
    "nan": [1.0, float("nan"), 2.0],
    "ties": [9007199254740992.0, -20.0, 562949953421312.0, -5.0, -1.8014398509481984e16],
}

PLAN_REPRS = [
    "SELECT SUM(a), SUM(a) FROM x AS x", "SELECT a FROM x AS x ORDER BY a LIMIT ALL",
    "SELECT SUM(a) AS s FROM x AS x GROUP BY b ORDER BY SUM(a + 1), b",
    "SELECT DISTINCT SUM(a + 1) AS s, b FROM x AS x GROUP BY b ORDER BY SUM(c), b + 1",
]


def run(module, executor_class, plan_class, ensure, sql):
    plan = plan_class(module.parse_one(sql))
    try:
        table = executor_class(tables=ensure(TABLES)).execute(plan)
    except Exception as e:  # noqa: BLE001
        if type(e).__name__ != "ExecuteError" or e.__cause__ is None:
            raise
        return "raised", type(e.__cause__).__name__
    return list(table.columns), [repr(row) for row in table.rows]


def evaluate(module, executor_class, build):
    found = executor_class()
    try:
        return repr(found.context({}).eval(found.generate(build(module.expressions))))
    except Exception as e:  # noqa: BLE001
        return "raised", type(e).__name__


class TestExecutorEdges(Differences, unittest.TestCase):
    def compare(self, case, sql, tables, **kwargs):
        self.check(
            case,
            outcome(rows, expected_executor.execute, sql, tables=tables, **kwargs),
            outcome(rows, executor.execute, sql, tables=tables, **kwargs),
        )

    def test_plans(self):
        for sql in PLANS:
            self.check(
                sql,
                outcome(run, sqlglot, ExpectedPythonExecutor, ExpectedPlan, expected_ensure_tables, sql),
                outcome(run, ferrosql, python.PythonExecutor, planner.Plan, table_module.ensure_tables, sql),
            )

    def test_plan_reprs(self):
        for sql in PLAN_REPRS:
            def view(module, plan_class):
                return normalized(plan_class(module.parse_one(sql)))

            self.check(sql, outcome(view, sqlglot, ExpectedPlan), outcome(view, ferrosql, planner.Plan))

    def test_built(self):
        for case, build in BUILT.items():
            self.check(
                case,
                outcome(evaluate, sqlglot, ExpectedPythonExecutor, build),
                outcome(evaluate, ferrosql, python.PythonExecutor, build),
            )

    def test_generate_built(self):
        from sqlglot.executor.python import Python as ExpectedPython

        for case, build in GENERATE.items():
            self.check(
                case,
                outcome(lambda: ExpectedPython().generate(build(sqlglot.expressions))),
                outcome(lambda: python.Python().generate(build(ferrosql.expressions))),
            )

    def test_generate_paths(self):
        from sqlglot.executor.python import Python as ExpectedPython

        for path in ("$[*]", "$.*", "$[1:2]", "$[0,1]", "$..a", "$[?(@.a)]", "$[(@.a)]", "$[-1].b"):
            def generate(module, dialect):
                return dialect().generate(module.parse_one(f"JSON_EXTRACT(a, '{path}')"))

            self.check(path, outcome(generate, sqlglot, ExpectedPython), outcome(generate, ferrosql, python.Python))

    def test_hand_built_plans(self):
        def expressionless(q):
            q.args["with_"].expressions[0].this.set("expressions", [])

        def limit_all(q):
            exp = self.module.expressions
            q.set("limit", exp.Limit(expression=exp.var("ALL")))

        cases = {
            # a CTE left as the views of its join: only the scanned one moves
            "join views": ("WITH n AS (SELECT n.i FROM n AS n JOIN m AS m ON n.i = m.i) SELECT n.i, n.j FROM n AS n", expressionless),
            "limit all": ("SELECT n.i FROM n AS n", limit_all),
        }
        for case, (sql, change) in cases.items():
            def built(module, executor_class, plan_class, ensure):
                self.module = module
                query = module.parse_one(sql)
                change(query)
                found = executor_class(tables=ensure(TABLES)).execute(plan_class(query))
                return [repr(row) for row in found.rows]

            self.check(
                case,
                outcome(built, sqlglot, ExpectedPythonExecutor, ExpectedPlan, expected_ensure_tables),
                outcome(built, ferrosql, python.PythonExecutor, planner.Plan, table_module.ensure_tables),
            )

    def test_ambiguous_table(self):
        tables = {"a": {"n": [{"i": 1}]}, "b": {"n": [{"i": 2}]}}

        def cause(module, executor_class, plan_class, ensure):
            try:
                executor_class(tables=ensure(tables)).execute(plan_class(module.parse_one("SELECT n.i FROM n AS n")))
            except Exception as e:  # noqa: BLE001
                # sqlglot's SchemaError comes out as ferrosql's ExecuteError: only the message is compared
                return str(e.__cause__)

        self.check(
            "ambiguous",
            outcome(cause, sqlglot, ExpectedPythonExecutor, ExpectedPlan, expected_ensure_tables),
            outcome(cause, ferrosql, python.PythonExecutor, planner.Plan, table_module.ensure_tables),
        )

    def test_attributes(self):
        sql = "SELECT n.i, (SELECT MAX(m.k) FROM m AS m WHERE m.i = n.j) AS x FROM n AS n"

        def view(module, executor_class, plan_class, ensure):
            plan = plan_class(module.parse_one(sql))
            found = executor_class(tables=ensure(TABLES))
            found.execute(plan)
            return plan.expression.sql(), [len(cache) for _, cache in found._subquery_plans.values()]

        self.check(
            sql,
            outcome(view, sqlglot, ExpectedPythonExecutor, ExpectedPlan, expected_ensure_tables),
            outcome(view, ferrosql, python.PythonExecutor, planner.Plan, table_module.ensure_tables),
        )

    def test_values(self):
        for name, value in VALUES.items():
            for e in EXPRESSIONS:
                def table(module):
                    return {"t": [{"c": module.expressions.DType.INT if value == "DType" else value}]}

                sql = f"SELECT {e} AS x FROM t"
                schema = {"t": {"c": "unknown"}}
                self.check(
                    (name, e),
                    outcome(rows, expected_executor.execute, sql, tables=table(sqlglot), schema=schema),
                    outcome(rows, executor.execute, sql, tables=table(ferrosql), schema=schema),
                )

    def test_inferred_type_of_a_type(self):
        def infer(module, run_query):
            return rows(run_query, "SELECT a FROM t", tables={"t": [{"a": module.expressions.DType.INT}]})[0]

        self.check("dtype", outcome(infer, sqlglot, expected_executor.execute), outcome(infer, ferrosql, executor.execute))

    def test_queries(self):
        EXPECTED_ENV["CUSTOM"] = env.ENV["CUSTOM"] = lambda v: v is not None
        try:
            for sql in QUERIES:
                self.compare(sql, sql, {})
        finally:
            del EXPECTED_ENV["CUSTOM"], env.ENV["CUSTOM"]

    def test_comparison_replaced(self):
        for name, sql in [("EQ", "SELECT i FROM n WHERE i = ANY (SELECT i FROM m)"), ("GT", "SELECT i FROM n WHERE i > ALL (SELECT i FROM m)")]:
            original = EXPECTED_ENV[name], env.ENV.get(name)
            EXPECTED_ENV[name] = env.ENV[name] = lambda a, b: a != b
            try:
                self.compare(sql, sql, TABLES)
            finally:
                EXPECTED_ENV[name] = original[0]
                del env.ENV[name]

    def test_sets(self):
        days = [{"i": i, "d": f"2024-03-0{i % 3 + 1}"} for i in (1, 2, 3, 4)]
        tables = {"s": days, "r": days}
        for sql in SETS:
            # an ORDERED key prints with its address
            if "ORDERED" not in sql:
                self.compare(sql, sql, tables)
            else:
                count = lambda run_query: len(run_query(sql, tables=tables).rows)  # noqa: E731
                self.check(sql, outcome(count, expected_executor.execute), outcome(count, executor.execute))

    def test_float_average(self):
        for case, values in FLOATS.items():
            self.compare(case, "SELECT AVG(f) AS a, SUM(f) AS s FROM t", {"t": [{"f": f} for f in values]})

    def test_names_which_normalize_alike(self):
        tables = {"t": [{"a": 1}], "T": [{"a": 2}]}
        self.compare("twice", "SELECT a FROM t", tables)

    def test_table_index_error(self):
        for index in ("a", 1.5):
            def get(table_class):
                return table_class(("a",), [(1,)])[index]

            self.check(index, outcome(get, ExpectedTable), outcome(get, table_module.Table))


class TestExecutorRefusals(unittest.TestCase):
    """What ferrosql refuses, where Python holds any object."""

    def raises(self, error, function, *args, **kwargs):
        with self.assertRaises(error):
            function(*args, **kwargs)

    def test_boundary(self):
        import numpy as np

        table = table_module.Table
        self.raises(TypeError, executor.execute, "SELECT a FROM t", tables={"t": [{"a": np.complex64(1)}]})
        self.raises(TypeError, table, (1,))
        self.raises(TypeError, repr, table(("a",), [(object(),)]))
        self.raises(TypeError, python.PythonExecutor, tables=1)
        self.raises(TypeError, planner.Plan, 1)
        self.raises(Exception, table_module.ensure_tables, {"x": [{"a": 1}, {"b": 2}]})

        class Bad:
            def __str__(self):
                raise KeyError("no name")

        self.raises(KeyError, executor.execute, "SELECT 1", schema={Bad(): {"a": "int"}})

        bad = table(("a",))
        bad.rows.append((1, 2))
        self.raises(AssertionError, executor.execute, "SELECT a FROM t", tables={"t": bad})

    def test_arguments(self):
        table = table_module.Table(("a",))
        plan = planner.Plan(ferrosql.parse_one("SELECT n.i FROM n AS n"))
        found = python.PythonExecutor()
        tables = table_module.ensure_tables({})
        for method in (table.append, table.pop, table.to_pylist, table.__getitem__, table.__repr__, table.__reduce__,
                       plan._steps, plan.__repr__, found.execute, found._eval, tables.find):
            self.raises(TypeError, method, 1, 2, 3)
        for class_ in (table_module.Table, table_module.Tables, planner.Plan):
            self.raises(TypeError, class_)

    def test_distinct_complex(self):
        def run(package, query, values):
            tables = {"t": [{"a": value} for value in values]}
            return importlib.import_module(f"{package}.executor").execute(query, tables=tables).rows

        for values in ([1, 1 + 0j, 1.0, True], [1 + 2j, 1 + 2j, 2], ["a", "b", "a", 1, 1 + 0j], ["a", 1 + 2j, 1 + 2j]):
            for query in ("SELECT COUNT(DISTINCT a) AS n FROM t", "SELECT DISTINCT a FROM t"):
                expected, got = (outcome(run, package, query, values) for package in ("sqlglot", "ferrosql"))
                self.assertEqual(got, expected, (query, values))

    def test_plan_in_use(self):
        def run(package, use):
            module = lambda name: importlib.import_module(f"{package}.{name}")
            plan = module("planner").Plan(importlib.import_module(package).parse_one("SELECT custom(n.i) AS x FROM n AS n"))
            seen = []
            tables = module("executor.table").ensure_tables(TABLES)
            env = {**module("executor.env").ENV, "CUSTOM": lambda i: seen.append(use(plan)) or i}
            found = module("executor.python").PythonExecutor(env=env, tables=tables).execute(plan)
            return list(found.columns), [tuple(row) for row in found.rows], seen

        for use in (lambda p: bool(repr(p)), lambda p: p.root.name):
            self.assertEqual(run("ferrosql", use), run("sqlglot", use))


if __name__ == "__main__":
    unittest.main()
