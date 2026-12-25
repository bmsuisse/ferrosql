"""Optimizer and lineage inputs a random search found to reach rare branches, against sqlglot."""

import importlib
import unittest

from parity import Differences, outcome

UNION = (
    "SELECT t.baz AS baz FROM (SELECT 1 AS foo, 2 AS bar UNION BY NAME SELECT 3 AS bar, 4 AS baz) AS t ORDER BY baz"
)
STRUCT = (
    "SELECT t.s.k AS k FROM (VALUES (1, 10, {'k': 10}), (2, 20, {'k': 99})) AS t(id, k, s) "
    "ANTI JOIN (VALUES (20)) AS s(k) ON t.k = s.k JOIN (VALUES (10)) AS u(k) ON t.s.k = u.k"
)
# (sql, dialect)
CASES = [
    (UNION, ""),
    ("SELECT zz FROM GENERATE_SERIES(1, 2), GENERATE_SERIES(3, 4)", ""),
    ("SELECT zz FROM GENERATE_SERIES(1, 2), GENERATE_SERIES(3, 4)", "postgres"),
    ("SELECT c FROM x LATERAL VIEW EXPLODE (a) t AS c", "spark"),
    ("SELECT t.a FROM (SELECT b FROM x) AS s LATERAL VIEW EXPLODE(s.b) t AS a", "spark"),
    ("SELECT * FROM x PIVOT (SUM(b) FOR a IN (1, 2)) AS p", ""),
    ("SELECT * FROM x PIVOT (SUM(b) FOR a IN (1, 2)) AS p", "snowflake"),
    ("SELECT ((nested_0).nested_1).* FROM structs", "risingwave"),
    (STRUCT, "duckdb"),
]
SCHEMA = {"x": {"a": "INT", "b": "INT"}, "structs": {"nested_0": "STRUCT<nested_1 STRUCT<c INT, d INT>>"}}


def qualified(package, sql, dialect, schema, then):
    glot = importlib.import_module(package)
    rule = importlib.import_module(f"{package}.optimizer.qualify")
    names = importlib.import_module(f"{package}.optimizer.canonicalize_internal_names")
    options = {"schema": schema} if schema else {}
    tree = rule.qualify(glot.parse_one(sql, read=dialect), dialect=dialect, validate_qualify_columns=False, **options)
    if then:
        tree = names.canonicalize_internal_names(tree)
    return tree.sql(dialect), repr(tree)


def lineage(package, column, sql, dialect):
    node = importlib.import_module(f"{package}.lineage").lineage(column, sql, dialect=dialect)
    return [(found.name, found.source.sql(dialect), found.expression.sql(dialect)) for found in node.walk()]


class TestFound(Differences, unittest.TestCase):
    def test_qualify(self):
        for sql, dialect in CASES:
            for schema in (None, SCHEMA):
                for then in (False, True):
                    found = (outcome(qualified, p, sql, dialect, schema, then) for p in ("sqlglot", "ferrosql"))
                    self.check((sql, dialect, bool(schema), then), *found)

    def test_lineage(self):
        for column in ("baz", "bar", "foo"):
            self.check(column, *(outcome(lineage, p, column, UNION, "") for p in ("sqlglot", "ferrosql")))


if __name__ == "__main__":
    unittest.main()
