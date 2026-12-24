"""Each optimizer rule, alone and through optimize(rules=...), against sqlglot: the SQL and the tree."""

import importlib
import inspect
import unittest

from parity import Differences

PACKAGES = ("sqlglot", "ferrosql")

SCHEMA = {
    "x": {"a": "INT", "b": "INT", "c": "INT"},
    "y": {"b": "INT", "c": "INT", "d": "INT"},
    "z": {"c": "INT", "e": "TEXT", "s": "STRUCT<p INT>"},
}
ERRORS = ("OptimizeError", "SchemaError", "ParseError", "ValueError")
RULES = (
    "merge_subqueries", "pushdown_projections", "unnest_subqueries", "pushdown_predicates", "optimize_joins",
    "eliminate_subqueries", "eliminate_joins", "eliminate_ctes", "isolate_table_selects",
    "canonicalize_internal_names", "normalize_identifiers",
)

# (sql, dialect, whether the rule runs on the unqualified tree too)
CASES = [(sql, "", True) for sql in (
    # merging
    "SELECT s.a FROM (SELECT x.a AS a FROM x) AS s",
    "WITH q AS (SELECT a, b FROM x) SELECT q.a, y.d FROM y JOIN q ON q.b = y.b JOIN z ON z.c = y.c",
    "WITH q AS (SELECT x.a, y.d FROM x JOIN y ON x.b = y.b) SELECT q.a, z.e FROM z JOIN q ON q.a = z.c",
    "WITH q AS (SELECT x.a, y.d FROM x JOIN y ON x.b = y.b) SELECT q.a, z.e FROM q JOIN z ON q.a = z.c",
    "SELECT q.a FROM z LEFT JOIN (SELECT x.a, y.d FROM x JOIN y ON x.b = y.b) AS q ON q.a = z.c",
    "SELECT q.a FROM z JOIN (SELECT x.a, y.d FROM x JOIN y ON x.b = y.b) AS q ON q.d = z.c",
    "SELECT q.a FROM z JOIN (SELECT x.a FROM x JOIN y ON x.b = y.b) AS q USING (a)",
    "SELECT q.m, q.n FROM (SELECT 1 AS m, -(2) AS n FROM x) AS q GROUP BY 1, 2",
    "SELECT q.m, COUNT(*) AS k FROM (SELECT (1) AS m, b FROM x) AS q GROUP BY q.m",
    "SELECT q.m AS z FROM (SELECT 1 AS m FROM x) AS q ORDER BY q.m",
    "SELECT q.m, x.a FROM (SELECT 1 AS m FROM x) AS q, x GROUP BY ALL",
    "SELECT q.m, COUNT(*) AS n FROM (SELECT 1 AS m FROM x) AS q GROUP BY ALL",
    "SELECT q.m, SUM(q.a) AS n FROM (SELECT 'k' AS m, a FROM x) AS q GROUP BY ALL",
    "SELECT q.a, y.d FROM y JOIN (SELECT a, b FROM x WHERE a > 1) AS q ON q.b = y.b",
    "SELECT q.a FROM (SELECT a, b FROM x WHERE a > 1) AS q LEFT JOIN y ON q.b = y.b",
    "SELECT q.a FROM y LEFT JOIN (SELECT a, b FROM x WHERE a > 1) AS q ON q.b = y.b",
    "SELECT q.a FROM y FULL JOIN (SELECT a, 1 AS k FROM x) AS q ON q.a = y.b",
    "SELECT q.a FROM (SELECT a, b FROM x ORDER BY a) AS q",
    "SELECT q.a FROM (SELECT a, b FROM x ORDER BY a) AS q ORDER BY q.a DESC",
    "SELECT SUM(q.a) AS n FROM (SELECT a FROM x ORDER BY a) AS q",
    "SELECT q.a FROM (SELECT /*+ BROADCAST(x) */ a FROM x) AS q",
    "SELECT /*+ BROADCAST(q) */ q.a FROM (SELECT /*+ MERGE(x) */ a FROM x) AS q",
    "SELECT q.a, x.b FROM (SELECT x.a FROM x) AS q, x",
    "SELECT q.a, x.b FROM x JOIN (SELECT x.a, y.d FROM y JOIN x ON x.b = y.b) AS q ON x.a = q.a",
    "SELECT q.a FROM x JOIN (SELECT /*+ BROADCAST(x) */ x.a FROM x) AS q ON x.a = q.a",
    "SELECT x.a, q.b FROM x JOIN (SELECT y.b FROM y AS y WHERE y.c IN (SELECT x.c FROM x)) AS q ON x.a = q.b",
    "SELECT x.a, (SELECT MAX(q.b) FROM (SELECT y.b FROM y WHERE y.c = x.c) AS q) AS m FROM x",
    "SELECT (SELECT MAX(q.v) FROM (SELECT x.a + y.d AS v FROM y) AS q) AS m FROM x",
    "SELECT q.v FROM x, LATERAL (SELECT x.a + 1 AS v) AS q",
    "WITH RECURSIVE r AS (SELECT a FROM x UNION ALL SELECT r.a FROM r) SELECT r.a FROM r",
    "WITH r AS (SELECT a FROM x) SELECT q.a FROM (SELECT a FROM r) AS q JOIN r ON q.a = r.a",
    "SELECT q.a FROM (SELECT a FROM x) AS q TABLESAMPLE (1 ROWS)",
    "SELECT q.w FROM (SELECT ROW_NUMBER() OVER () AS w FROM x) AS q WHERE q.w = 1",
    "SELECT q.w FROM (SELECT ROW_NUMBER() OVER () AS w FROM x) AS q JOIN y ON y.b = q.w",
    "SELECT q.s FROM (SELECT z.s AS s FROM z) AS q WHERE q.s.p > 0",
    "SELECT q.a + 1 AS a, q.a * 2 AS b, CAST(q.a AS TEXT) AS c, q.a.p AS d FROM (SELECT a + b AS a FROM x) AS q",
    "SELECT q.a FROM (SELECT a FROM x LIMIT 1) AS q",
    "SELECT q.a FROM (SELECT DISTINCT a FROM x) AS q",
    "WITH q AS (SELECT a FROM x) SELECT a FROM q UNION SELECT a FROM q",
    # projections
    "SELECT s.a FROM (SELECT a, b FROM x UNION SELECT b, c FROM y) AS s",
    "SELECT s.a FROM (SELECT a, b FROM x UNION ALL SELECT b, c FROM y ORDER BY a) AS s",
    "SELECT s.a FROM (SELECT a, b FROM x INTERSECT SELECT b, c FROM y) AS s",
    "SELECT s.a FROM (SELECT a, b FROM x UNION ALL BY NAME SELECT c, b FROM y) AS s",
    "SELECT s.c FROM (SELECT a, b FROM x UNION ALL BY NAME SELECT c FROM y) AS s",
    "SELECT s.a FROM (SELECT a, SUM(b) AS n FROM x GROUP BY 1) AS s",
    "SELECT s.n FROM (SELECT a, SUM(b) AS n, c FROM x GROUP BY 1, 3) AS s",
    "SELECT COUNT(*) AS n FROM (SELECT SUM(a) AS s FROM x) AS s",
    "SELECT COUNT(*) AS n FROM (SELECT a FROM x UNION SELECT b FROM y) AS s",
    "SELECT COUNT(*) AS n FROM (SELECT a FROM x UNION ALL SELECT SUM(b) FROM y) AS s",
    "SELECT COUNT(*) AS n FROM ((SELECT a, b FROM x) LIMIT 1) AS s",
    "SELECT s.a FROM ((SELECT a, b FROM x) ORDER BY b LIMIT 1) AS s",
    "WITH q AS (SELECT a, b FROM x), r AS (SELECT a FROM q) SELECT 1 AS one",
    "WITH q AS (SELECT a, b FROM x) SELECT 1 AS one FROM y",
    "SELECT s.p FROM (SELECT a, b FROM x) AS s(p, r)",
    "WITH RECURSIVE r(n, m) AS (SELECT a, b FROM x UNION ALL SELECT n, m FROM r) SELECT n FROM r",
    "SELECT 1 AS one FROM x SEMI JOIN (SELECT b, c FROM y) AS s ON s.b = x.b",
    "SELECT s.a FROM (SELECT a, b, EXPLODE(c) AS e FROM x) AS s",
    "SELECT (SELECT y.b FROM y LIMIT 1) AS m FROM x",
    "SELECT s.a FROM (SELECT a, b FROM x) AS s WHERE EXISTS(SELECT s.b FROM y)",
    # unnesting
    "SELECT a FROM x WHERE a = (SELECT MAX(b) FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE a > (SELECT COUNT(*) FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE a IN (SELECT b FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE a IN (SELECT b FROM y WHERE y.c = x.c AND y.d > x.a)",
    "SELECT a FROM x WHERE a IN (SELECT y.c FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE a = ANY (SELECT b FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE a < ALL (SELECT b FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE EXISTS(SELECT b FROM y WHERE y.c = x.c AND y.d = x.b)",
    "SELECT a FROM x WHERE NOT EXISTS(SELECT * FROM y WHERE y.c = x.c AND y.d < x.b)",
    "SELECT a FROM x WHERE EXISTS(SELECT MAX(b) FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE EXISTS(SELECT b FROM y WHERE y.c = x.c GROUP BY b)",
    "SELECT a FROM x WHERE a IN (SELECT SUM(b) FROM y WHERE y.c = x.c GROUP BY d)",
    "SELECT a FROM x WHERE a IN (SELECT DISTINCT b FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE a IN (SELECT b FROM y WHERE y.c = x.c ORDER BY d)",
    "SELECT a FROM x WHERE a = (SELECT b FROM y WHERE y.c = x.c LIMIT 1)",
    "SELECT a FROM x WHERE a = (SELECT b FROM y WHERE y.c < x.c)",
    "SELECT a FROM x WHERE a = (SELECT b FROM y WHERE y.c = x.c OR y.d = 1)",
    "SELECT a FROM x WHERE a = (SELECT b + x.a FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE a = (SELECT b FROM y WHERE y.c + x.c = 1)",
    "SELECT a FROM x WHERE a = (SELECT MAX(b) FROM y WHERE y.c = x.c HAVING MAX(d) > x.a)",
    "SELECT a, (SELECT MAX(b) FROM y WHERE y.c = x.c) AS m FROM x",
    "SELECT a, (SELECT COUNT(b) FROM y WHERE y.c = x.c) + 1 AS m FROM x GROUP BY a, c",
    "SELECT x.a, SUM((SELECT MAX(b) FROM y WHERE y.c = x.c)) AS m FROM x GROUP BY x.a",
    "SELECT x.a FROM x GROUP BY x.a HAVING SUM(x.b) > (SELECT MAX(b) FROM y)",
    "SELECT x.a FROM x GROUP BY x.a HAVING x.a IN (SELECT b FROM y)",
    "SELECT x.a FROM x JOIN y ON x.b = (SELECT MAX(z.c) FROM z WHERE z.c = y.c)",
    "SELECT x.a FROM x JOIN y ON x.b = y.b AND x.a IN (SELECT z.c FROM z)",
    "SELECT x.a FROM x LEFT JOIN y ON y.d IN (SELECT z.c FROM z WHERE z.c = x.c)",
    "SELECT x.a FROM x SEMI JOIN y ON x.b = y.b WHERE x.a IN (SELECT z.c FROM z)",
    "SELECT (SELECT MAX(b) FROM y) AS m",
    "SELECT a FROM x WHERE a = (SELECT MAX(b) FROM y) AND b IN (SELECT c FROM z) AND c = ANY (SELECT d FROM y)",
    "SELECT a FROM x WHERE a IN (SELECT b FROM y UNION SELECT c FROM z)",
    "SELECT a FROM x WHERE a = (SELECT MAX(b) FROM y WHERE y.c = x.c UNION SELECT 1)",
    "SELECT a FROM x WHERE x.a IN (SELECT y.b FROM y WHERE y.c IN (SELECT z.c FROM z WHERE z.c = x.a))",
    "SELECT a FROM x WHERE a IN (SELECT ARRAY_AGG(b) FROM y WHERE y.c = x.c)",
    "SELECT a FROM x WHERE a = (SELECT b FROM y WHERE y.c = x.c AND x.a = 1)",
    "SELECT a FROM x WHERE a = (SELECT b FROM y WHERE y.c = x.c AND y.d = x.c)",
    # predicates
    "SELECT s.a FROM (SELECT a FROM x) AS s WHERE s.a > 1 AND 1 = 1",
    "SELECT s.a FROM (SELECT a, b FROM x UNION SELECT b, c FROM y) AS s WHERE s.a > 1",
    "SELECT s.a FROM (SELECT a, SUM(b) AS n FROM x GROUP BY a) AS s WHERE s.n > 1 AND s.a > 0",
    "SELECT s.w FROM (SELECT ROW_NUMBER() OVER () AS w FROM x) AS s WHERE s.w = 1",
    "SELECT s.a FROM (SELECT a FROM x LIMIT 1) AS s WHERE s.a > 1",
    "SELECT x.a FROM x JOIN (SELECT b FROM y) AS s ON x.b = s.b WHERE s.b > 1",
    "SELECT x.a FROM x LEFT JOIN y ON x.b = y.b WHERE y.d > 1",
    "SELECT x.a FROM x RIGHT JOIN y ON x.b = y.b WHERE x.a > 1",
    "SELECT x.a FROM x FULL JOIN y ON x.b = y.b WHERE x.a > 1",
    "SELECT x.a FROM x, y WHERE x.b = y.b AND y.d > 1",
    "SELECT x.a FROM x CROSS JOIN y WHERE (x.b = y.b AND x.a > 1) OR (x.b = y.b AND y.d > 2)",
    "SELECT s.a FROM (SELECT a FROM x) AS s, (SELECT b FROM y) AS r WHERE s.a = r.b AND r.b = 1 AND s.a = 2",
    "WITH s AS (SELECT a FROM x) SELECT s.a FROM s WHERE s.a > 1",
    # joins
    "SELECT x.a FROM x CROSS JOIN y CROSS JOIN z WHERE x.a = z.c",
    "SELECT x.a FROM x CROSS JOIN y JOIN z ON y.c = z.c AND x.c = z.c",
    "SELECT x.a FROM x JOIN y ON y.c = z.c JOIN z ON z.c = x.c",
    "SELECT x.a FROM x JOIN y ON x.b = y.b JOIN x AS x2 ON x2.a = x.a JOIN y ON 1",
    "SELECT x.a FROM x LEFT JOIN (SELECT DISTINCT b FROM y) AS s ON x.b = s.b",
    "SELECT x.a FROM x LEFT JOIN (SELECT b, c FROM y GROUP BY b, c) AS s ON x.b = s.b AND x.c = s.c",
    "SELECT x.a FROM x LEFT JOIN (SELECT b, c FROM y GROUP BY b, c) AS s ON x.b = s.b",
    "SELECT x.a FROM x LEFT JOIN (SELECT MAX(b) AS m FROM y) AS s ON x.b = s.m",
    "SELECT x.a FROM x CROSS JOIN (SELECT MAX(b) AS m FROM y) AS s",
    "SELECT x.a FROM x LEFT JOIN (SELECT b FROM y LIMIT 1) AS s ON 1",
    # subqueries to CTEs, isolation, unused CTEs
    "SELECT s.a FROM (SELECT a FROM x) AS s JOIN (SELECT a FROM x) AS r ON s.a = r.a",
    "SELECT s.a FROM (SELECT a FROM (SELECT a FROM x) AS q) AS s",
    "WITH s AS (SELECT a FROM x) SELECT s.a FROM (SELECT a FROM y AS s) AS s",
    "WITH q AS (SELECT a FROM x) SELECT q.a FROM (SELECT a FROM x) AS q",
    "WITH q AS (WITH r AS (SELECT a FROM x) SELECT a FROM r) SELECT a FROM q",
    "SELECT a FROM x WHERE a IN (SELECT q.b FROM (SELECT b FROM y) AS q)",
    "SELECT a FROM (SELECT a FROM x) AS q UNION SELECT a FROM (SELECT a FROM x) AS r",
    "CREATE TABLE t AS SELECT s.a FROM (SELECT a FROM x) AS s",
    "INSERT INTO t WITH w AS (SELECT a FROM x) SELECT s.a FROM (SELECT a FROM w) AS s",
    "DELETE FROM x WHERE a IN (SELECT q.b FROM (SELECT b FROM y) AS q)",
    "UPDATE x SET a = 1 FROM (SELECT b FROM y) AS q",
    "SELECT * FROM (VALUES (1)) AS v(a)",
    "SELECT 1",
    "SELECT x.a FROM x, x AS w",
    "SELECT a FROM x, LATERAL (SELECT b FROM y WHERE y.c = x.c) AS l",
)]
CASES += [(sql, "bigquery", False) for sql in (
    "SELECT q.a FROM (SELECT a FROM x) AS q, UNNEST([q.a]) AS u",
    "SELECT AS STRUCT q.a FROM (SELECT a FROM x) AS q",
    "SELECT (SELECT AS STRUCT y.b, y.c FROM y WHERE y.b = x.a) AS s FROM x",
    "SELECT TO_JSON_STRING(q) AS j FROM (SELECT a FROM x) AS q",
    "SELECT TO_JSON_STRING(x) AS j FROM (SELECT x.a FROM x) AS q, x",
    "SELECT a FROM x WHERE a IN UNNEST((SELECT ARRAY_AGG(b) FROM y))",
)]
CASES += [(sql, "snowflake", False) for sql in (
    "SELECT s.a FROM (SELECT a, b FROM x) AS s, LATERAL FLATTEN(input => s.b) AS f",
    "SELECT $1 FROM (SELECT a, b FROM x) AS s",
    "SELECT * FROM TABLE(fn(TABLE(SELECT a FROM x)))",
)]
CASES += [(sql, "spark", True) for sql in (
    "SELECT q.a, e FROM (SELECT a, c FROM x) AS q LATERAL VIEW EXPLODE(q.c) t AS e",
    "SELECT /*+ COALESCE(3), BROADCAST(q) */ q.a FROM (SELECT /*+ REPARTITION(2) */ a FROM x) AS q",
    "SELECT TRANSFORM(q.a) USING 'cat' AS (p) FROM (SELECT a, b FROM x) AS q",
)]


def call(function):
    try:
        return "ok", function()
    except Exception as e:  # noqa: BLE001
        name = type(e).__name__
        return ("error", name, str(e)) if name in ERRORS else ("error", "other")


def run(package, rule, sql, dialect, qualified, options):
    glot = importlib.import_module(package)
    module = importlib.import_module(f"{package}.optimizer.{rule}")
    qualify = importlib.import_module(f"{package}.optimizer.qualify").qualify

    def apply():
        tree = glot.parse_one(sql, dialect=dialect)
        if qualified:
            tree = qualify(tree, dialect=dialect, schema=SCHEMA, validate_qualify_columns=False, identify=False,
                           quote_identifiers=False)
        kwargs = dict(options)
        if "dialect" in inspect.signature(getattr(module, rule)).parameters:
            kwargs["dialect"] = dialect
        if "schema" in inspect.signature(getattr(module, rule)).parameters:
            kwargs["schema"] = SCHEMA
        journal = [] if kwargs.pop("journal", False) else None
        if journal is not None:
            kwargs["journal"] = journal
        found = getattr(module, rule)(tree, **kwargs)
        result = [found.sql(dialect=dialect), repr(found)]
        if journal is not None:
            result.append([(node.sql(dialect=dialect), key) for node, key, _ in journal])
            importlib.import_module(f"{package}.optimizer.journal").revert(journal)
            result.append((found.sql(dialect=dialect), repr(found), len(journal)))
        return result

    return call(apply)


class TestRules(Differences, unittest.TestCase):
    def compare(self, rule, cases, options={}):
        for sql, dialect, unqualified in cases:
            for qualified in (True, False) if unqualified else (True,):
                expected, got = (run(package, rule, sql, dialect, qualified, options) for package in PACKAGES)
                self.check((rule, sql, dialect, qualified, options), expected, got)

    def test_rules(self):
        for rule in RULES:
            self.compare(rule, CASES)

    def test_options(self):
        self.compare("merge_subqueries", CASES, {"leave_tables_isolated": True})
        self.compare("merge_subqueries", CASES, {"max_copy_factor": 0, "min_copy_budget": 0})
        for rule in ("eliminate_ctes", "pushdown_projections"):
            self.compare(rule, CASES, {"journal": True})

    def test_optimize(self):
        for sql, dialect, _ in CASES:
            for rules in (None, ("qualify", "pushdown_projections", "merge_subqueries", "eliminate_joins"),
                          ("qualify_tables", "normalize_identifiers", "qualify_columns", "isolate_table_selects")):
                results = []
                for package in PACKAGES:
                    glot = importlib.import_module(package)
                    optimizer = importlib.import_module(f"{package}.optimizer.optimizer")

                    def apply(rules=rules):
                        kwargs = {}
                        if rules:
                            kwargs["rules"] = [
                                getattr(importlib.import_module(f"{package}.optimizer.{name}"), name) for name in rules
                            ]
                        found = optimizer.optimize(glot.parse_one(sql, dialect=dialect), schema=SCHEMA,
                                                   dialect=dialect, **kwargs)
                        return found.sql(dialect=dialect), repr(found)

                    results.append(call(apply))
                self.check((sql, dialect, rules), *results)


if __name__ == "__main__":
    unittest.main()
