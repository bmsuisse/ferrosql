"""Lineage of unusual queries and source names, against sqlglot."""

import importlib
import unittest

from parity import Differences, outcome

SCHEMA = {"x": {"a": "INT", "b": "INT"}, "y": {"a": "INT", "b": "INT"}}
# (column, sql, keyword arguments)
CASES = [
    ("a", "DELETE FROM x", {}),
    ("a", "CREATE TABLE t AS SELECT a FROM x", {}),
    ("a", "SELECT a FROM (SELECT b FROM x) AS s", {}),
    ("a", "SELECT z.a FROM x", {}),
    ("a", "SELECT a", {}),
    ("a", "SELECT x.a, (SELECT 1 FROM unknown) AS q FROM x", {}),
    ("q", "SELECT (SELECT y.a FROM y) UNION SELECT b AS q FROM x", {}),
    ("q", "SELECT EXISTS((SELECT 1) UNION SELECT 2) AS q", {}),
    ("a", "SELECT a FROM x /* sql */ AS x", {}),
    ("a_s", "SELECT * FROM x PIVOT(SUM(a) AS s FOR b)", {}),
    ("v", "SELECT * FROM x PIVOT(SUM(a) FOR b) AS p(v)", {}),
    ("v", "SELECT * FROM x UNPIVOT(v FOR n IN (a, b)) UNPIVOT(w FOR m IN (v))", {}),
    ("a_1", "SELECT * FROM x PIVOT(SUM(a) FOR b IN (1)) PIVOT(MAX(a_1) FOR z IN (1))", {}),
    ("1", "SELECT * FROM (SELECT * FROM unknown) PIVOT(SUM(a) FOR b IN (1))", {}),
    ("b", "SELECT * FROM x PIVOT(SUM(a) FOR b IN (1)) UNPIVOT(v FOR n IN ([1]))", {}),
    ("a", "SELECT * FROM ((SELECT * FROM x) PIVOT(SUM(a) FOR b IN (1)))", {}),
    ("a", "SELECT a FROM ((SELECT a FROM x) AS s)", {}),
    ("a", "SELECT a FROM (SELECT a FROM x) AS s", {"sources": {"ROWS FROM (f())": "SELECT 1"}}),
    ("a", "SELECT a FROM x", {"sources": {"a b.c d": "SELECT 1"}}),
    ("a", "SELECT a FROM x", {"sources": {"a.b.c.d e": "SELECT 1"}}),
    ("a", "SELECT a FROM x", {"sources": {"x": "SELECT b AS a FROM y"}}),
    ("a", "SELECT a FROM ROWS FROM (f(1)) AS t(a)", {"dialect": "postgres"}),
]


def run(package, column, sql, options):
    module = importlib.import_module(f"{package}.lineage")
    node = module.lineage(column, sql, schema=SCHEMA, **options)
    return [(n.name, n.expression.sql(), n.source.sql(), n.source_name, n.reference_node_name) for n in node.walk()]


class TestLineageNames(Differences, unittest.TestCase):
    def test_cases(self):
        for case in CASES:
            self.check(case, *(outcome(run, p, *case) for p in ("sqlglot", "ferrosql")))


if __name__ == "__main__":
    unittest.main()
