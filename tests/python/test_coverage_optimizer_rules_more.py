"""Inputs for rarer branches of the rules, against sqlglot: through qualify, one rule and optimize."""

import importlib
import unittest

from parity import Differences
from test_coverage_optimizer_rules import ERRORS, PACKAGES, RULES, call  # noqa: F401

SCHEMA = {
    "x": {"a": "INT", "b": "INT", "c": "INT"},
    "y": {"b": "INT", "c": "INT", "d": "INT"},
    "z": {"c": "INT", "e": "TEXT", "s": "STRUCT<p INT NOT NULL, q ARRAY<STRUCT<r INT>>>"},
    "w": {"n": "INT NOT NULL", "arr": "ARRAY<INT>", "recs": "ARRAY<STRUCT<f INT, g TEXT>>"},
}

CASES = {
    "": [
        # pushdown of predicates
        "SELECT x.a FROM x JOIN (y JOIN z ON y.c = z.c) ON x.b = y.b WHERE y.d > 1 AND z.e = 'k'",
        "SELECT x.a FROM x, LATERAL (SELECT y.b FROM y) AS l WHERE l.b > 1",
        "SELECT x.a FROM x RIGHT JOIN (y RIGHT JOIN z ON 1) ON 1 WHERE x.a > 1 AND y.b = 1",
        "SELECT x.a FROM x JOIN (SELECT b FROM y) AS s ON x.b = s.b JOIN (y AS p FULL JOIN z AS q ON 1) ON 1 WHERE s.b > 1",
        "SELECT s.n FROM (SELECT SUM(a) AS n FROM x HAVING SUM(a) > 0) AS s WHERE s.n > 1",
        "SELECT s.k FROM (SELECT 1 AS k FROM x ORDER BY SUM(a)) AS s WHERE s.k > 1",
        "SELECT s.k FROM (SELECT 1 AS k FROM x ORDER BY a) AS s WHERE s.k > 1",
        "SELECT x.a FROM x CROSS JOIN y WHERE EXISTS(SELECT 1 FROM z WHERE z.c = x.c) AND x.b = y.b",
        # unnesting
        "SELECT a FROM x WHERE a IN (SELECT f(y.b) FROM y WHERE y.c = x.c)",
        "SELECT a FROM x WHERE EXISTS(SELECT f(y.b) FROM y WHERE y.c = x.c)",
        "SELECT a FROM x WHERE a > ANY (SELECT b FROM y WHERE y.c = x.c)",
        "SELECT a FROM x WHERE f(a = ANY (SELECT b FROM y WHERE y.c = x.c))",
        "SELECT x.a FROM x WHERE (a = ANY (SELECT b FROM y)) = TRUE",
        "SELECT x.a FROM x SEMI JOIN z ON x.a = z.c JOIN y ON y.b = x.b AND y.d IN (SELECT c FROM z)",
        "SELECT x.a FROM x ANTI JOIN z ON x.a = z.c JOIN y ON y.d = (SELECT MAX(c) FROM z)",
        "SELECT a FROM x WHERE a IN (SELECT b FROM y WHERE y.c = x.c GROUP BY ROLLUP (b))",
        "SELECT a FROM x WHERE EXISTS(SELECT b FROM y WHERE y.c = x.c GROUP BY CUBE (b))",
        "SELECT a FROM x WHERE a = (SELECT b FROM y WHERE y.c = x.c AND y.c = x.b)",
        "SELECT a FROM x WHERE a = (SELECT b FROM y WHERE y.b = x.c AND y.b = x.a)",
        "SELECT a FROM x WHERE a IN (SELECT b FROM y WHERE y.b = x.c AND y.b = x.a)",
        "SELECT a, COALESCE((SELECT b FROM y WHERE y.c = x.c), 1) AS m FROM x",
        "SELECT a, COALESCE((SELECT MAX(b) FROM y WHERE y.c = x.c), 1) AS m FROM x",
        "SELECT a, (SELECT b FROM y WHERE y.c = x.c) AS m FROM x",
        "SELECT a, -(SELECT MAX(b) FROM y WHERE y.c = x.c) AS m FROM x",
        "SELECT a, (SELECT -COUNT(b) FROM y WHERE y.c = x.c) AS m FROM x",
        "SELECT a, (SELECT -SUM(b) + MAX(d) FROM y WHERE y.c = x.c) AS m FROM x",
        "SELECT a FROM x WHERE a NOT IN (SELECT b FROM y WHERE y.c = x.c)",
        "SELECT a FROM x WHERE (a IN (SELECT b FROM y WHERE y.c = x.c)) IS TRUE",
        "SELECT a FROM x ORDER BY (SELECT MAX(b) FROM y WHERE y.c = x.c)",
        "SELECT ARRAY(SELECT b FROM y WHERE y.c = x.c) AS m FROM x",
        "SELECT a FROM x WHERE a = ALL (SELECT b FROM y)",
        "SELECT a FROM x WHERE a IN (SELECT f(b) FROM y)",
        "SELECT a FROM x WHERE a > ANY (SELECT b FROM y)",
        "SELECT a FROM x WHERE a > (SELECT b FROM y) AND a < ANY (SELECT c FROM z)",
        "SELECT a FROM x WHERE f(a) = ANY (SELECT b FROM y) OR a = 1",
        "SELECT a FROM x WHERE a IN (SELECT b FROM y WHERE y.c = x.c) AND b IN (SELECT b FROM y WHERE y.c = x.c GROUP BY b)",
        "SELECT a FROM x WHERE EXISTS(SELECT 1 FROM y WHERE y.c = x.c AND y.d <> x.a AND y.b > x.b)",
        "SELECT a FROM x WHERE a = (SELECT y.c FROM y WHERE y.c = x.c)",
        "SELECT a FROM x WHERE x.a = (SELECT MAX(y.b) FROM y WHERE y.c = x.c GROUP BY y.c)",
        # canonical names and tables
        "SELECT s.* FROM (SELECT x.* FROM x) AS s",
        "SELECT * FROM (SELECT a FROM x) AS s UNION BY NAME SELECT b AS a, c FROM y",
        "SELECT * FROM x PIVOT (SUM(a) FOR b IN (1))",
        "SELECT q.* FROM (SELECT a, b, c FROM x) AS s PIVOT (SUM(a) FOR b IN (1)) AS q",
        "INSERT INTO x SELECT * FROM (VALUES (1, 2, 3)) AS v",
        "CREATE TABLE t AS (SELECT a FROM x) UNION (SELECT b FROM y)",
        "CREATE FUNCTION f() RETURNS INT AS ((SELECT 1))",
        "INSERT INTO x (SELECT a, b, c FROM x)",
        "SELECT * FROM ((x)) AS j",
        "SELECT * FROM (((SELECT a FROM x))) AS j",
        "SELECT * FROM (x) AS j",
        # merging
        "SELECT q.a FROM x JOIN (SELECT y.b AS a FROM y) AS q ON x.a = q.a WHERE x.b IN (SELECT q.c FROM z AS q)",
        "SELECT q.a FROM (SELECT y.b AS a FROM y WHERE y.d > 1) AS q JOIN x ON x.a = q.a JOIN z ON z.c = q.a",
        "SELECT x.a FROM x JOIN z ON x.c = z.c JOIN (SELECT y.b, y.c FROM y WHERE y.d > 1) AS q ON q.b = x.b",
        "SELECT q.a FROM z, (SELECT x.a FROM x JOIN y ON x.b = y.b) AS q WHERE q.a = z.c",
        "SELECT q.v FROM (SELECT x.a + 1 AS v FROM x) AS q GROUP BY q.v HAVING q.v > 1",
        "SELECT q.v + 1 AS w, q.v.p AS p FROM (SELECT z.s AS v FROM z) AS q",
        "SELECT q.a FROM (SELECT x.a, x.b FROM x) AS q(a, b)",
        "WITH q AS (SELECT a FROM x), r AS (SELECT a FROM q) SELECT r.a FROM r JOIN q ON q.a = r.a",
        # subqueries, joins and names
        "(SELECT s.a FROM (SELECT a FROM x) AS s) LIMIT 1",
        "((SELECT a FROM x)) ORDER BY 1",
        "WITH y AS (SELECT a FROM x) SELECT s.a FROM (SELECT a FROM x) AS s",
        "SELECT s.a FROM (SELECT a FROM x) AS s JOIN (SELECT a FROM x) AS s2 ON 1 JOIN (SELECT b FROM y) AS s_2 ON 1",
        "SELECT * FROM (x JOIN y ON x.b = y.b) AS j",
        "SELECT * FROM x JOIN (y JOIN z ON y.c = z.c) ON x.b = y.b",
        "SELECT x.a FROM x JOIN y ON x.b = y.b JOIN z ON z.c = x.c AND z.c = y.c",
        "SELECT a FROM x UNION BY NAME SELECT b AS a FROM y",
        "SELECT a, c FROM x UNION BY NAME SELECT c, b AS a FROM y",
        "SELECT * FROM (SELECT a, b FROM x UNION BY NAME (SELECT b, c AS a FROM y UNION BY NAME SELECT d AS a, b FROM y)) AS t(p, q)",
        "SELECT * FROM (SELECT * FROM unknown UNION BY NAME SELECT b FROM y) AS t(p, q)",
        "SELECT q.b FROM (SELECT a AS b FROM x UNION SELECT c FROM y) AS q",
        "SELECT SUM(a) OVER w1, SUM(a) OVER w2 FROM x WINDOW w1 AS (PARTITION BY b), w2 AS (w1 ORDER BY c)",
        "SELECT q.m FROM (SELECT SUM(a) OVER w AS m FROM x WINDOW w AS (ORDER BY SUM(b)), w AS (ORDER BY c)) AS q WHERE q.m > 1",
        # nullability
        "SELECT w.n FROM x LEFT JOIN w ON w.n = x.a",
        "SELECT w.n, x.a FROM w RIGHT JOIN x ON w.n = x.a",
        "SELECT w.n FROM w FULL JOIN x ON w.n = x.a",
        "SELECT w.n FROM x SEMI JOIN w ON w.n = x.a",
        "SELECT w.n FROM x POSITIONAL JOIN w",
        "SELECT v.n FROM x LEFT JOIN (SELECT n FROM w) AS v ON v.n = x.a",
        "SELECT w.n FROM x LEFT JOIN (w JOIN y ON y.b = w.n) ON w.n = x.a",
        "SELECT (SELECT w.n FROM y) AS m FROM x LEFT JOIN w ON w.n = x.a",
        "SELECT p.n FROM w AS p PIVOT (SUM(n) FOR arr IN (1)) LEFT JOIN x ON 1",
        "SELECT z.s.p FROM x LEFT JOIN z ON z.c = x.a",
        # errors of names
        "SELECT zz FROM x JOIN y ON zz = 1 JOIN z ON 1",
        "SELECT a FROM x JOIN y ON y.b = c JOIN z ON 1",
    ],
    "spark": [
        "SELECT w.n, e FROM w LATERAL VIEW OUTER EXPLODE(arr) t AS e",
        "SELECT x.a FROM x LATERAL VIEW EXPLODE(ARRAY(x.a)) t AS e WHERE e > 1",
        "SELECT x.a FROM x CROSS APPLY (SELECT w.n FROM w) AS l",
        "SELECT w.n FROM x OUTER APPLY (SELECT n FROM w) AS l, w",
        "SELECT zz FROM x, explode(array(1)) AS t(e)",
    ],
    "bigquery": [
        "SELECT e FROM w, UNNEST(arr) AS e",
        "SELECT e, f FROM w, UNNEST(w.recs) AS e",
        "SELECT f, g FROM w CROSS JOIN UNNEST(recs)",
        "SELECT r FROM z, UNNEST(z.s.q)",
        "SELECT p, q FROM UNNEST([STRUCT(1 AS p, 'k' AS q)])",
        "SELECT p FROM UNNEST([STRUCT(1 AS p), STRUCT(2)])",
        "SELECT v FROM UNNEST(1) AS v",
        "SELECT x.a FROM x, UNNEST([x.a, x.b]) AS v WHERE v > 1",
        "SELECT * FROM VECTOR_SEARCH(TABLE w, 'n', (SELECT [1] AS q))",
        "SELECT a FROM x WHERE a IN (SELECT e FROM w, UNNEST(w.arr) AS e WHERE w.n = x.b)",
        "SELECT w.n FROM w LEFT JOIN UNNEST(w.arr) AS e ON TRUE WHERE e > 1",
    ],
    "clickhouse": [
        "SELECT a FROM x FINAL",
        "SELECT w.n FROM x FINAL LEFT JOIN w FINAL ON w.n = x.a",
        "SELECT a, e FROM x ARRAY JOIN [1, 2] AS e",
    ],
    "tsql": [
        "SELECT x.a FROM x OUTER APPLY (SELECT TOP 1 y.b FROM y WHERE y.c = x.c) AS l",
        "SELECT q.n FROM x, OPENJSON(x.a) WITH (n INT '$.n') AS q",
    ],
    "postgres": [
        "SELECT x.a FROM x, LATERAL (SELECT y.b FROM y WHERE y.c = x.c) AS l WHERE l.b > 1",
        "SELECT g FROM x, GENERATE_SERIES(1, x.a) AS g",
        "SELECT zz FROM x, GENERATE_SERIES(1, 2)",
        "SELECT zz FROM GENERATE_SERIES(1, 2), GENERATE_SERIES(3, 4)",
    ],
    "duckdb": [
        "SELECT w.n FROM x ASOF LEFT JOIN w ON x.a >= w.n",
        "SELECT * FROM (SELECT a, b FROM x UNION BY NAME SELECT b, d FROM y) AS t(p, q, r)",
        "PIVOT x ON a USING SUM(b)",
    ],
}


def run(package, sql, dialect, rules):
    glot = importlib.import_module(package)
    module = f"{package}.optimizer"

    def get(name):
        return getattr(importlib.import_module(f"{module}.{name}"), name)

    def apply():
        tree = glot.parse_one(sql, dialect=dialect)
        if rules == "optimize":
            found = importlib.import_module(f"{module}.optimizer").optimize(tree, schema=SCHEMA, dialect=dialect)
        else:
            found = get("qualify")(tree, dialect=dialect, schema=SCHEMA, validate_qualify_columns=False,
                                   identify=False, quote_identifiers=False)
            if rules == "annotate_types":
                found = get(rules)(found, schema=SCHEMA, dialect=dialect)
                return repr(found), [n.meta.get("nonnull") for n in found.walk()]
            if rules in ("pushdown_predicates", "normalize_identifiers"):
                found = get(rules)(found, dialect=dialect)
            elif rules == "isolate_table_selects":
                found = get(rules)(found, schema=SCHEMA)
            elif rules != "qualify":
                found = get(rules)(found)
        return found.sql(dialect=dialect), repr(found)

    return call(apply)


class TestMoreRules(Differences, unittest.TestCase):
    def test_cases(self):
        for dialect, cases in CASES.items():
            for sql in cases:
                for rules in (*RULES, "qualify", "annotate_types", "optimize"):
                    self.check((sql, dialect, rules), *(run(package, sql, dialect, rules) for package in PACKAGES))


if __name__ == "__main__":
    unittest.main()
