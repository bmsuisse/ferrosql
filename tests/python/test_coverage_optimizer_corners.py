"""Null extension, resolver and scope corners, and single rules on unqualified trees, against sqlglot."""

import importlib
import unittest

from parity import Differences, outcome

NONNULL = {"x": {"a": "INT NOT NULL", "b": "INT NOT NULL"}, "y": {"a": "INT NOT NULL", "b": "INT NOT NULL", "c": "INT NOT NULL"}}
TYPES = {"t": {"l": "ARRAY<STRUCT<p INT>>", "arr": "ARRAY", "s": "STRUCT<v INT>", "k": "INT"}, "x": {"a": "INT", "b": "INT"}, "y": {"a": "INT", "b": "INT"}, "w": {"b": "INT"}}
RULES = (
    "unnest_subqueries", "merge_subqueries", "pushdown_projections", "canonicalize_internal_names",
    "eliminate_subqueries", "pushdown_predicates",
)

# (sql, dialect), with NOT NULL columns
NULLABILITY = [
 ("SELECT v.c + x.a FROM x LATERAL VIEW EXPLODE(ARRAY(1)) v AS c", "spark"),
 ("SELECT x.a, l.z FROM x LEFT JOIN LATERAL (SELECT y.a AS z FROM y) AS l ON TRUE", "postgres"),
 ("SELECT x.a, l.z FROM x OUTER APPLY (SELECT y.a AS z FROM y) AS l", "tsql"),
 ("SELECT x.a, l.z FROM x CROSS APPLY (SELECT y.a AS z FROM y) AS l", "tsql"),
 ("SELECT x.a, y.a FROM x LATERAL VIEW OUTER EXPLODE(ARRAY(1)) v AS c LEFT JOIN y ON x.a = y.a", "spark"),
 ("SELECT x.a, p.z FROM x PIVOT(SUM(b) FOR a IN (1 AS z)) AS p", "bigquery"),
 ("SELECT y.a, p.z FROM (SELECT a, b FROM x) AS s PIVOT(SUM(b) FOR a IN (1 AS z)) AS p LEFT JOIN y ON y.a = p.z", None),
 ("SELECT x.a FROM x UNION SELECT y.a FROM y ORDER BY a", None),
 ("SELECT (SELECT y.a FROM y WHERE y.a = x.a ORDER BY x.b LIMIT 1) AS q, nope.a FROM x", None),
]
# (sql, dialect)
QUERIES = [("SELECT * FROM (SELECT a FROM x OUTER UNION ALL BY NAME SELECT b FROM y)", "bigquery")] + [
 ("SELECT (SELECT u FROM UNNEST(t.arr) AS u) FROM t", "bigquery"),
 ("SELECT (SELECT u FROM UNNEST(t.s) AS u) FROM t", "bigquery"),
 ("SELECT (SELECT p FROM UNNEST(t.l)) FROM t", "bigquery"),
 ("SELECT (SELECT u FROM UNNEST(t.k) AS u) FROM t", "bigquery"),
 ("SELECT (SELECT a FROM UNNEST([STRUCT(1 AS a)])) FROM t", "bigquery"),
 ("SELECT a FROM t, UNNEST([STRUCT(k AS a)])", "bigquery"),
 ("SELECT (SELECT a FROM UNNEST([STRUCT(t.k AS a, 2 AS b)])) FROM t", "bigquery"),
 ("SELECT x.a FROM x SEMI JOIN y ON x.a = y.a WHERE y.a.b > 0", "spark"),
 ("SELECT x.a, y.a.b FROM x LEFT SEMI JOIN y AS y ON x.a = y.a", "spark"),
 ("SELECT zz FROM x, y", None),
 ("SELECT c.a, c.a + 1, COALESCE(c.a, 1) FROM (SELECT * FROM unknown) AS c", None),
 ("SELECT ((SELECT 1)) UNION SELECT 2", None),
 ("SELECT * FROM (SELECT * FROM x) AS s WHERE EXISTS (((SELECT 1)))", None),
 ("WITH c(p, q) AS ((SELECT 1 AS a, 2 AS b UNION BY NAME SELECT 3 AS b, 4 AS a) UNION BY NAME SELECT 5 AS a, 6 AS b) SELECT * FROM c", "duckdb"),
 ("WITH c(p) AS (SELECT 1 AS a UNION BY NAME VALUES (1)) SELECT * FROM c", "duckdb"),
 ("SELECT * FROM VECTOR_SEARCH(TABLE x, 'a', (SELECT b FROM y)) AS v", "bigquery"),
 ("SELECT base.a FROM VECTOR_SEARCH((SELECT a FROM x), 'a', (SELECT b FROM y))", "bigquery"),
 ("SELECT * FROM x JOIN y ON x.a = y.a JOIN w ON w.b = y.b AND w.b IN (SELECT t.k FROM t WHERE t.k = x.a)", None),
 ("SELECT * FROM x JOIN y ON x.a = y.a JOIN w ON w.b = (SELECT MAX(t.k) FROM t WHERE t.k = x.a)", None),
 ("SELECT * FROM x SEMI JOIN w ON x.a = w.b JOIN y ON x.a = y.a JOIN w AS v ON v.b = (SELECT MAX(t.k) FROM t WHERE t.k = y.a)", "spark"),
 ("SELECT * FROM x WHERE x.b > 0 AND EXISTS (SELECT MAX(y.a) FROM y WHERE y.a = x.a)", None),
 ("SELECT * FROM x WHERE x.a IN (SELECT MAX(y.a) FROM y WHERE y.a = x.a)", None),
 ("SELECT EXISTS (SELECT MAX(y.a) FROM y WHERE y.a = x.a) FROM x", None),
 ("SELECT (SELECT MAX(y.a) FROM y WHERE y.a = x.a HAVING COUNT(*) > 0) FROM x", None),
 ("SELECT ((SELECT MAX(y.b) FROM y WHERE y.a = x.a) AS m) + 1 FROM x", None),
 ("SELECT (SELECT ABS(y.a) FROM y WHERE y.a = x.a) FROM x", None),
 ("SELECT (SELECT -COUNT(y.a) + ABS(1) FROM y WHERE y.a = x.a) FROM x", None),
 ("SELECT * FROM x WHERE x.a > (SELECT y.b FROM y WHERE y.a = x.a ORDER BY MAX(y.b))", None),
 ("SELECT * FROM x WHERE x.a = ANY (SELECT y.b FROM y WHERE y.a = x.a ORDER BY y.b)", None),
 ("SELECT a FROM x WHERE (SELECT y.a FROM y WHERE y.a = x.a) IS NULL", None),
 ("SELECT a, b FROM (SELECT a, COUNT(*) AS b FROM x GROUP BY 5) AS s", None),
 ("SELECT s.a FROM (SELECT a, b FROM x GROUP BY 2, 1) AS s", None),
 ("SELECT s.a FROM (SELECT a, b FROM x GROUP BY a, 9) AS s", None),
 ("SELECT s.a FROM (SELECT SUM(a) AS a FROM x UNION ALL BY NAME SELECT SUM(b) AS b FROM x) AS s", None),
 ("SELECT s.q FROM (SELECT SUM(a) AS a, SUM(b) AS q FROM x UNION ALL BY NAME SELECT SUM(b) AS b FROM x) AS s", "duckdb"),
 ("SELECT (SELECT 1) FROM x", None),
 ("(SELECT * FROM x) LIMIT 1", None),
 ("SELECT * FROM x AS x, y AS y JOIN w ON x.a = w.b AND y.b = w.b AND w.b = 1", None),
 ("WITH z AS (SELECT a FROM x) SELECT * FROM z AS p, z AS q WHERE p.a = q.a AND p.a > 1", None),
 ("SELECT * FROM (SELECT a FROM x) AS p, (SELECT a FROM y) AS q WHERE p.a > 1 AND p.a < q.a AND q.a = 2", None),
 ("SELECT x.a, s.v FROM x LEFT JOIN (SELECT y.a AS b, y.b.f(y.a) AS v FROM y) AS s ON x.a = s.b", None),
 ("SELECT y.a, s.a FROM y, (SELECT TO_JSON(y) AS a FROM x AS y CROSS JOIN w AS y_2) AS s", "bigquery"),
 ("SELECT y.a, s.a FROM y CROSS JOIN (SELECT TO_JSON(y) AS a, TO_JSON(w) AS b FROM x AS y CROSS JOIN w) AS s", "bigquery"),
 ("SELECT s.a FROM (SELECT x.a FROM x CROSS JOIN (SELECT 1 AS z) AS j) AS s", None),
 ("SELECT MAX(a) OVER w FROM x WINDOW w AS (missing ORDER BY a)", None),
] + [
 ("SELECT COALESCE(c, 1) AS q, x.a FROM x LATERAL VIEW EXPLODE(ARRAY(1)) v AS c", "spark"),
 ("SELECT COALESCE(c, 1) AS q, x.a FROM x LATERAL VIEW OUTER EXPLODE(ARRAY(1)) v AS c LEFT JOIN y ON x.a = y.a", "spark"),
 ("SELECT COALESCE(l.z, 1) AS q FROM x JOIN LATERAL (SELECT 1 AS z) AS l ON TRUE", "postgres"),
 ("SELECT COALESCE(l.z, 1) AS q FROM x OUTER APPLY (SELECT 1 AS z) AS l", "tsql"),
 ("SELECT COALESCE(l.z, 1) AS q FROM x CROSS APPLY (SELECT 1 AS z) AS l", "tsql"),
 ("SELECT COALESCE(y.a, 1) AS q FROM x POSITIONAL JOIN y", "duckdb"),
 ("SELECT COALESCE(p.z, 1) AS q FROM x PIVOT(SUM(b) FOR a IN (1 AS z)) AS p", "bigquery"),
 ("SELECT COALESCE((SELECT x.a FROM y), 1) AS q, COALESCE(nope.a, 1) AS r FROM x", None),
 ("SELECT COALESCE((SELECT zz.a FROM y), 1) AS q FROM x", None),
 ("SELECT * FROM (((SELECT 1 AS a)) UNION SELECT 2) AS s", None),
 ("SELECT * FROM (SELECT ((SELECT a FROM x)) AS q) AS s", None),
 ("SELECT * FROM (SELECT 1 AS a UNION BY NAME VALUES (1)) AS t", "duckdb"),
 ("SELECT * FROM VECTOR_SEARCH(TABLE x, 'a', (SELECT b FROM y))", "bigquery"),
 ("SELECT a FROM (VALUES (1)) AS (a)", "postgres"),
 ("SELECT a FROM UNNEST([1]) AS (a)", "bigquery"),
 ("SELECT a FROM UNNEST([STRUCT(1 AS a)])", "bigquery"),
 ("SELECT a FROM UNNEST([STRUCT(1 AS a, 2 AS b)]) AS u", "bigquery"),
 ("SELECT COALESCE(u.p, 1) FROM t, UNNEST(t.l) AS u", "bigquery"),
 ("SELECT u FROM t, UNNEST(t.arr) AS u", "bigquery"),
 ("SELECT u FROM t, UNNEST(t.k) AS u", "bigquery"),
 ("SELECT a FROM x RIGHT UNION ALL BY NAME SELECT a FROM y", "bigquery"),
 ("SELECT * FROM (SELECT a FROM x FULL OUTER UNION ALL BY NAME SELECT b FROM y)", "bigquery"),
 ("SELECT * FROM (SELECT a FROM x LEFT OUTER UNION ALL BY NAME SELECT b FROM y)", "bigquery"),
 ("SELECT * FROM (SELECT a FROM x OUTER UNION ALL BY NAME SELECT b FROM y)", "bigquery"),
 ("SELECT a FROM x JOIN y USING (b) JOIN t USING (zz)", None),
 ("SELECT a FROM x AS x1, y WHERE a IN (SELECT a FROM unknown)", None),
 ("SELECT zz FROM x, y JOIN unknown USING (b)", None),
 ("SELECT (SELECT u FROM y) FROM x AS u", "bigquery"),
 ("SELECT x.a + x.a + x.a, COALESCE(t.s.v, 1), t.s.v + t.s.v FROM x, t", None),
 ("SELECT COALESCE(s.q, 1), s.q + s.q FROM (SELECT zz AS q FROM unknown) AS s", None),
 ("WITH c AS (SELECT * FROM unknown) SELECT COALESCE(c.q, 1), c.q + 1 FROM c", None),
]

CANONICALIZE = (
 "SELECT x.* FROM x AS x", "SELECT * FROM x PIVOT(SUM(a) FOR b IN (1))", "SELECT q.z FROM x PIVOT(SUM(a) FOR b IN (1)) AS q",
 "WITH c AS (SELECT 1 AS a UNION BY NAME VALUES (2)) SELECT * FROM c", "SELECT a FROM x UNION BY NAME (VALUES (1))",
 "SELECT * FROM UNNEST([1]) AS u(v), (SELECT v FROM UNNEST([2]) AS u(v)) AS s")
ELIMINATE = (
 "SELECT * FROM (SELECT 1) AS a, (SELECT 1) AS b", "WITH a AS (SELECT 1), b AS (SELECT 1) SELECT * FROM a, b", "(SELECT * FROM (SELECT 1)) LIMIT 1")
# (sql, dialect, options)
TABLES = (
    ('SELECT * FROM x', 'snowflake', {'db': '"', 'catalog': 'SELECT'}),
    ("SELECT * FROM VECTOR_SEARCH(TABLE x, 'a', (SELECT b FROM y))", 'bigquery', {}),
    ("SELECT * FROM VECTOR_SEARCH(TABLE x, 'a', (SELECT b FROM y)) PIVOT(SUM(a) FOR b IN (1))", 'bigquery', {}),
    ('SELECT * FROM UNNEST([1])', 'bigquery', {}),
    ('SELECT * FROM (VALUES (1))', None, {}),
    ('SELECT * FROM f(1), (VALUES (1))', None, {}),
)


def run(package, name, sql, dialect, schema):
    tree = importlib.import_module(package).parse_one(sql, read=dialect)
    if name == "optimize":
        tree = importlib.import_module(f"{package}.optimizer").optimize(tree, schema=schema, dialect=dialect)
    elif name == "qualify_columns":
        module = importlib.import_module(f"{package}.optimizer.qualify_columns")
        tree = module.qualify_columns(tree, schema=schema, dialect=dialect)
    else:
        tree = getattr(importlib.import_module(f"{package}.optimizer.{name}"), name)(tree)
    return tree.sql(dialect), repr(tree)


def qualify_tables(package, sql, dialect, options):
    module = importlib.import_module(f"{package}.optimizer.qualify_tables")
    tree = importlib.import_module(package).parse_one(sql, read=dialect)
    tree = module.qualify_tables(tree, dialect=dialect, **options)
    return tree.sql(dialect), repr(tree)


class TestCorners(Differences, unittest.TestCase):
    def compare(self, name, sql, dialect, schema):
        results = (outcome(run, p, name, sql, dialect, schema) for p in ("sqlglot", "ferrosql"))
        self.check((name, sql, dialect), *results)

    def test_nullability(self):
        for sql, dialect in NULLABILITY:
            self.compare("optimize", sql, dialect, NONNULL)

    def test_queries(self):
        for sql, dialect in QUERIES:
            for name in ("qualify_columns", "optimize", *RULES):
                self.compare(name, sql, dialect, TYPES)

    def test_single_rules(self):
        for sql in CANONICALIZE:
            self.compare("canonicalize_internal_names", sql, None, None)
        for sql in ELIMINATE:
            self.compare("eliminate_subqueries", sql, None, None)

    def test_qualify_tables(self):
        for case in TABLES:
            self.check(case, *(outcome(qualify_tables, p, *case) for p in ("sqlglot", "ferrosql")))


if __name__ == "__main__":
    unittest.main()
