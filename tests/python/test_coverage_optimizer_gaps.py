"""Rarer inputs of the optimizer rules, and projection_reachability with every root, against sqlglot."""

import importlib
import unittest

from parity import Differences, outcome

PACKAGES = ("sqlglot", "ferrosql")
TYPES = {
    "x": {"a": "INT", "b": "INT"}, "y": {"b": "INT", "c": "STRUCT<d INT>", "a": "INT"}, "w": {"b": "INT"},
    "t": {"s": "STRUCT<v INT, w TEXT>", "k": "TEXT"}, "u": {"z": "INT"},
}

# (sql, dialects)
MERGE = [
    ("WITH c AS (SELECT a FROM x) SELECT * FROM f(TABLE c)", ("bigquery", "snowflake")),
    ("SELECT * FROM f(TABLE (SELECT a FROM x) AS s)", ("bigquery", "snowflake")),
    ("SELECT y.b, s.a FROM y LEFT JOIN ((SELECT x.a AS a FROM x WHERE x.a = 1) AS s) ON y.b = s.a", ("bigquery",)),
    ("SELECT s.a FROM ((SELECT x.a AS a FROM x JOIN w ON 1) AS s CROSS JOIN y)", ("bigquery",)),
    ("SELECT (SELECT s.v FROM (SELECT y.b + x.a AS v FROM y) AS s JOIN x ON 1) AS q FROM x", ("bigquery",)),
    ("SELECT (SELECT (SELECT s.v FROM x) FROM (SELECT y.b + x.a AS v FROM y) AS s) AS q FROM x", ("bigquery",)),
    ("SELECT y.b, s.a FROM y JOIN (SELECT x.a AS a FROM x WHERE x.a = w.b) AS s ON y.b = s.a CROSS JOIN w", (None,)),
    ("SELECT y.b, s.a FROM y JOIN (SELECT x.a AS a FROM x WHERE x.a IN (SELECT w.b FROM w)) AS s ON y.b = s.a", (None,)),
    ("SELECT s.r FROM (SELECT RANDOM() AS r FROM x) AS s", (None, "spark")),
    ("SELECT x.a, s.v FROM x LEFT JOIN (SELECT y.b AS b, (y.c).f() AS v FROM y) AS s ON x.a = s.b", (None, "spark")),
    ("SELECT x.a, s.v FROM x LEFT JOIN (SELECT y.b AS b, (y.c).d AS v FROM y) AS s ON x.a = s.b", (None, "bigquery")),
    ("SELECT y.b, s.a FROM y, (SELECT /*+ BROADCAST(y) */ y.a AS a FROM x AS y CROSS JOIN w) AS s", ("spark",)),
    ("SELECT y.b, s.a FROM y CROSS JOIN (SELECT /*+ BROADCAST(y) */ y.a AS a FROM x AS y) AS s", ("spark",)),
    ("SELECT /*+ BROADCAST(w) */ s.a FROM (SELECT /*+ MERGE(x) */ x.a AS a FROM x) AS s, w", ("spark",)),
    ("SELECT y.b, s.a FROM y, (SELECT y AS a FROM x AS y) AS s", ("bigquery", "postgres", "duckdb")),
    ("SELECT y.b, s.a FROM y, (SELECT TO_JSON(y) AS a FROM x AS y) AS s", ("bigquery", "postgres", "duckdb")),
    ("SELECT TO_JSON(y) AS q, s.a FROM y, (SELECT y AS a FROM x AS y) AS s", ("bigquery", "postgres")),
    ("SELECT y.b, s.a FROM y, (SELECT (SELECT TO_JSON(y) FROM w AS y) AS a FROM x AS y) AS s", ("bigquery",)),
]

# (sql, dialect, keyword arguments of qualify)
QUALIFY = [
    ("SELECT * FROM UNNEST([1]) JOIN x USING (a)", "bigquery", {}),
    ("SELECT (SELECT x + 1 AS x, x AS y FROM u) FROM x", "clickhouse", {}),
    ("SELECT (SELECT k + 1 AS k, k AS y FROM u) FROM t", "clickhouse", {}),
    ("SELECT a AS b, SUM(b) AS a FROM x GROUP BY 1, 9 HAVING a > 1", "duckdb", {}),
    ("SELECT a AS b, SUM(b) AS a FROM x GROUP BY 1, 0 HAVING a > 1", "postgres", {}),
    ("SELECT $1 FROM x, y", "snowflake", {}),
    ("UPDATE x SET a = 1 FROM y WHERE x.b = y.b", "postgres", {}),
    ("DELETE FROM x USING y WHERE x.b = y.b", "postgres", {}),
    ("SELECT * FROM (SELECT s, k FROM t) AS a PIVOT(SUM(s.v) FOR k IN ('x')) CROSS JOIN u", "bigquery", {}),
    ("SELECT * FROM (SELECT s, k FROM t) AS a PIVOT(SUM(s.v) FOR k IN ('x')) CROSS JOIN u", "duckdb", {}),
    ("SELECT t.$1 FROM (VALUES (1)) AS t(a)", "snowflake", {}),
    ("SELECT u.$1 FROM TABLE(FLATTEN([1])) AS u(a)", "snowflake", {}),
    ("SELECT t.$2 FROM (SELECT 1 AS a UNION BY NAME SELECT 2 AS b) AS t", "snowflake", {}),
    ("SELECT u.$1 FROM (SELECT * FROM unknown) AS u", "snowflake", {}),
    ("SELECT u.$2 FROM unknown AS u(p)", "snowflake", {}),
    ("SELECT x.$5 FROM x", "snowflake", {}),
    ("WITH RECURSIVE r AS (SELECT a FROM y UNION ALL SELECT r.$1 FROM r) SELECT * FROM r", "snowflake", {}),
    ("WITH RECURSIVE r AS (SELECT a FROM y UNION ALL SELECT * FROM r) SELECT * FROM r", None, {}),
    ("SELECT rowid FROM x AS (p)", "oracle", {}),
    ("SELECT ora_rowscn FROM x AS (p)", "oracle", {}),
    ("SELECT ora_rowscn FROM x, y", "oracle", {}),
    ("SELECT CURRENT_USER, USER, UID, USERENV('x') FROM x", "oracle", {}),
    ("SELECT b FROM x, y PIVOT(SUM(c) FOR b IN (1))", None, {}),
    ("SELECT * FROM x, y PIVOT(SUM(b) FOR c IN (1))", None, {"validate_qualify_columns": False}),
    ("SELECT (s).* FROM t", "bigquery", {}),
    ("SELECT (t.s).* FROM t", "bigquery", {}),
    ("SELECT t.s.f().* FROM t", "bigquery", {}),
    ("SELECT t.s.f().g.* FROM t", "bigquery", {}),
    ("SELECT (t.s).* FROM t", "risingwave", {}),
    ("SELECT ((t.s).*) FROM t", "risingwave", {}),
    ("SELECT (t.s.v).* FROM t", "risingwave", {}),
    ("SELECT * EXCEPT (x.a) FROM x, y", "bigquery", {}),
    ("SELECT * ILIKE 'a\\' FROM x", "snowflake", {}),
    ("SELECT * ILIKE $p FROM x", "snowflake", {}),
    ("SELECT x.* ILIKE :p FROM x", "snowflake", {}),
    ("SELECT * FROM x PIVOT(SUM(b) FOR a IN (ANY ORDER BY a))", "snowflake", {}),
    ("SELECT * FROM x PIVOT(SUM(b) FOR a IN (SELECT 1))", "snowflake", {}),
    ("SELECT * FROM x PIVOT(SUM(a) FOR b IN (ANY)) AS p(q, r)", "snowflake", {}),
    ("SELECT * FROM x UNPIVOT(v FOR n IN ('a')) AS u(p, q)", "snowflake", {}),
    ("SELECT * FROM x UNPIVOT(v FOR n IN ('a'))", "snowflake", {}),
    ("SELECT * FROM x PIVOT(SUM(1) FOR 1 IN (1)) AS p(q)", "snowflake", {}),
    ("SELECT TRANSFORM(a) USING 'cat' FROM x", "spark", {}),
    ("WITH c(p, q) AS (SELECT a, b FROM x) SELECT * FROM c", "snowflake", {}),
    ("WITH c(p) AS (SELECT a AS z, b FROM x) SELECT * FROM c", "snowflake", {}),
    ("SELECT STRUCT(), CURRENT_DATE() FROM x", "bigquery", {}),
]

# (sql, dialect): the public function on an unqualified tree
OUTPUTS = [
    ("SELECT (SELECT a + 1 FROM x) FROM y", None),
    ("SELECT (SELECT 1 UNION SELECT 2), (VALUES (1)) FROM y", None),
    ("DELETE FROM x", None),
    ("SELECT CURRENT_USER, SYS_CONTEXT('a', 'b') FROM x", "oracle"),
]


def load(package, name):
    return importlib.import_module(f"{package}.{name}")


def shown(tree, dialect=None):
    return tree.sql(dialect), repr(tree)


class TestGaps(Differences, unittest.TestCase):
    def compare(self, case, run):
        self.check(case, *(outcome(run, package) for package in PACKAGES))

    def test_merge_subqueries(self):
        for sql, dialects in MERGE:
            for dialect in dialects:

                def rule(package):
                    tree = load(package, "optimizer.merge_subqueries").merge_subqueries(
                        load(package, "expressions").maybe_parse(sql, dialect=dialect)
                    )
                    return shown(tree, dialect)

                def whole(package):
                    tree = load(package, "optimizer").optimize(sql, schema=TYPES, dialect=dialect)
                    return shown(tree, dialect)

                self.compare((sql, dialect, "rule"), rule)
                self.compare((sql, dialect, "optimize"), whole)

    def test_qualify(self):
        for sql, dialect, options in QUALIFY:
            for name in ("qualify", "qualify_columns"):

                def run(package):
                    rule = getattr(load(package, f"optimizer.{name}"), name)
                    tree = load(package, "expressions").maybe_parse(sql, dialect=dialect)
                    if name == "qualify_columns":
                        kept = {k: v for k, v in options.items() if k != "validate_qualify_columns"}
                        return shown(rule(tree, TYPES, dialect=dialect, **kept), dialect)
                    return shown(rule(tree, schema=TYPES, dialect=dialect, **options), dialect)

                self.compare((sql, dialect, name), run)

    def test_qualify_outputs(self):
        for sql, dialect in OUTPUTS:

            def run(package):
                tree = load(package, "expressions").maybe_parse(sql, dialect=dialect)
                found = importlib.import_module(package).Dialect.get_or_raise(dialect or "")
                load(package, "optimizer.qualify_columns").qualify_outputs(tree, dialect=found)
                return shown(tree, dialect)

            self.compare((sql, dialect), run)


if __name__ == "__main__":
    unittest.main()
