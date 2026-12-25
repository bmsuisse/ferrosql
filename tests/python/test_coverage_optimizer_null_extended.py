"""Scope.is_null_extended against sqlglot."""

import importlib
import unittest

from parity import Differences, outcome

QUERIES = [
    "SELECT * FROM x",
    "SELECT * FROM x LEFT JOIN y ON x.b = y.b",
    "SELECT * FROM x RIGHT JOIN y ON x.b = y.b FULL JOIN z ON y.b = z.b",
    "SELECT * FROM x LEFT JOIN y ON x.b = y.b WHERE EXISTS (SELECT 1 FROM z WHERE z.b = y.b)",
]


def run(package, sql):
    glot = importlib.import_module(package)
    scope = importlib.import_module(f"{package}.optimizer.scope")
    return [
        [(name, s.is_null_extended(name)) for name in ("x", "y", "z", "missing")]
        for s in scope.traverse_scope(glot.parse_one(sql))
    ]


class TestNullExtended(Differences, unittest.TestCase):
    def test_sources(self):
        for sql in QUERIES:
            self.check(sql, *(outcome(run, p, sql) for p in ("sqlglot", "ferrosql")))


if __name__ == "__main__":
    unittest.main()
