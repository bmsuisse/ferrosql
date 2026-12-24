"""The executor: every function and operator of sqlglot/executor/env.py on values of every type."""

import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot  # noqa: F401

from sqlglot.executor import execute as expected_execute

execute = importlib.import_module("ferrosql.executor").execute

TABLES = {
    "t": [
        {"i": 1, "f": 1.5, "s": "abc", "b": True, "n": None, "d": "2024-03-05", "ts": "2024-03-05 10:11:12", "j": {"a": {"b": [1, 2]}}},
        {"i": -7, "f": -2.25, "s": "A_b%", "b": False, "n": None, "d": "1999-12-31", "ts": "1999-12-31 23:59:59", "j": {"a": None}},
        {"i": 0, "f": 0.0, "s": "", "b": None, "n": None, "d": None, "ts": None, "j": None},
    ],
    "u": [{"i": 1, "g": "x"}, {"i": 1, "g": "y"}, {"i": 2, "g": None}],
}

VALUES = [
    "i", "f", "s", "b", "n", "d", "ts", "0", "2", "2.5", "'b'", "NULL", "TRUE",
    "CAST(d AS DATE)", "CAST(ts AS TIMESTAMP)", "CAST(ts AS TIME)", "INTERVAL '1' DAY", "ARRAY(i, 2)", "STRUCT(i AS x)",
]

BINARY = [
    "{a} + {b}", "{a} - {b}", "{a} * {b}", "{a} / {b}", "{a} % {b}", "{a} DIV {b}", "{a} = {b}", "{a} <> {b}",
    "{a} < {b}", "{a} <= {b}", "{a} > {b}", "{a} >= {b}", "{a} AND {b}", "{a} OR {b}", "{a} IN ({b}, NULL)",
    "{a} IN ({b}, 1)", "{a} LIKE {b}", "{a} ILIKE {b}", "{a} & {b}", "{a} | {b}", "{a} ^ {b}", "{a} << {b}",
    "{a} >> {b}", "COALESCE({a}, {b})", "CONCAT({a}, {b})", "POW({a}, {b})", "{a} BETWEEN {b} AND 3",
    "DATEDIFF({a}, {b})", "NULLIF({a}, {b})", "{a} || {b}",
]

UNARY = [
    "ABS({a})", "NOT {a}", "-{a}", "~{a}", "LENGTH({a})", "LOWER({a})", "UPPER({a})", "REVERSE({a})", "LEFT({a}, 2)",
    "RIGHT({a}, 2)", "SUBSTRING({a}, 2)", "SUBSTRING({a}, -2, 1)", "SUBSTRING({a}, 0)", "SUBSTRING({a})",
    "STRPOS({a}, 'b')", "LOCATE('b', {a}, 2)", "ROUND({a})", "ROUND({a}, 1)", "TRIM({a})", "TRIM({a}, 'a')",
    "ORD({a})", "YEAR({a})", "MONTH({a})", "DAY({a})", "EXTRACT(YEAR FROM {a})", "EXTRACT(HOUR FROM {a})",
    "CAST({a} AS TEXT)", "CAST({a} AS INT)", "CAST({a} AS DOUBLE)", "CAST({a} AS BOOLEAN)", "CAST({a} AS DATE)",
    "CAST({a} AS TIME)", "CAST({a} AS TIMESTAMP)", "CAST({a} AS DATETIME)", "CAST({a} AS DECIMAL)",
    "CAST({a} AS BINARY)", "STRFTIME({a}, '%Y/%m')", "STR_TO_TIME({a}, '%Y-%m-%d')", "TIME_STR_TO_TIME({a})",
    "DATE_STR_TO_DATE({a})", "UNIX_TO_TIME({a})", "{a} IS NULL", "{a} IS NOT TRUE", "IF({a}, 1, 2)",
    "CASE WHEN {a} THEN 1 END", "CASE {a} WHEN 1 THEN 'x' ELSE 'y' END", "ARRAY_TO_STRING(ARRAY({a}, 'z'), ',')",
    "ARRAY_TO_STRING(ARRAY({a}, 'z'), ',', '?')", "ARRAY_CONCAT(ARRAY({a}), ARRAY(1))", "CONCAT_WS('-', {a}, 'z')",
    "SAFE_CONCAT({a}, 1)", "ARRAY_ANY(ARRAY({a}), x -> x = 1)", "MAP(ARRAY('k'), ARRAY({a}))",
]

QUERIES = [
    "SELECT {agg}({c}) AS x FROM t" for agg in ("SUM", "AVG", "MIN", "MAX", "COUNT", "ARRAY_AGG", "ARRAY_UNIQUE_AGG", "FIRST")
    for c in ("i", "f", "s", "b", "n", "d")
] + [
    "SELECT COUNT(*) AS c, SUM(i) AS s FROM t WHERE i > 100",
    "SELECT g, COUNT(*) AS c, ARRAY_AGG(i) AS a FROM u GROUP BY g ORDER BY g",
    "SELECT i, COUNT(g) AS c FROM u GROUP BY i HAVING COUNT(g) > 0 ORDER BY c DESC",
    "SELECT * FROM t ORDER BY n, i DESC", "SELECT s FROM t ORDER BY d NULLS LAST", "SELECT s FROM t ORDER BY b DESC NULLS FIRST",
    "SELECT * FROM t ORDER BY s LIMIT 2 OFFSET 1", "SELECT DISTINCT i FROM u",
    "SELECT t.i, u.g FROM t JOIN u ON t.i = u.i", "SELECT t.i, u.g FROM t LEFT JOIN u ON t.i = u.i",
    "SELECT t.i, u.g FROM t RIGHT JOIN u ON t.i = u.i", "SELECT t.i, u.g FROM t FULL JOIN u ON t.i = u.i",
    "SELECT t.i, u.g FROM t CROSS JOIN u", "SELECT t.i, u.g FROM t JOIN u ON t.i < u.i", "SELECT i FROM t JOIN u USING (i)",
    "SELECT i FROM t UNION SELECT i FROM u", "SELECT i FROM t UNION ALL SELECT i FROM u",
    "SELECT i FROM t INTERSECT SELECT i FROM u", "SELECT i FROM t EXCEPT SELECT i FROM u",
    "WITH c AS (SELECT i FROM t) SELECT * FROM c WHERE i IN (SELECT i FROM u)",
    "SELECT * FROM (SELECT i + 1 AS k FROM t) AS q WHERE k > 1", "SELECT 1 AS a, 'x' AS b",
    "SELECT CURRENT_DATE > CAST('2000-01-01' AS DATE) AS a", "SELECT CURRENT_TIMESTAMP > CAST('2000-01-01' AS TIMESTAMP) AS a",
    "SELECT JSON_EXTRACT(j, '$.a') AS a FROM t", "SELECT JSON_EXTRACT(j, '$.a.b[1]') AS a FROM t",
    "SELECT JSON_EXTRACT(j, '$.z.y') AS a FROM t", "SELECT STRUCT(i AS x, n AS y) AS a FROM t",
    "SELECT nope FROM t", "SELECT * FROM nope", "SELECT UNKNOWN_FN(i) FROM t", "SELECT i FROM t WHERE",
]


# Known differences (handoff/coverage.md): asserted to still differ, so a fix removes them from here.
KNOWN = {
    f"SELECT {e} AS x FROM t"
    for e in (
        "b % f", "d % ARRAY(i, 2)", "ts % ARRAY(i, 2)", "'b' % ARRAY(i, 2)", "INTERVAL '1' DAY % INTERVAL '1' DAY",
        "POW(i, f)", "POW(i, 2.5)", "POW(f, f)", "POW(f, 2.5)", "SUBSTRING(ARRAY(i, 2), 2)", "SUBSTRING(ARRAY(i, 2), -2, 1)",
    )
} | {"SELECT i FROM t UNION SELECT i FROM u"}


def rows(run, sql, **kwargs):
    table = run(sql, tables=TABLES, **kwargs)
    return list(table.columns), [repr(row) for row in table.rows]


class TestExecutor(Differences, unittest.TestCase):
    def compare(self, sql):
        expected, got = outcome(rows, expected_execute, sql), outcome(rows, execute, sql)
        if sql in KNOWN:
            self.assertNotEqual(got, expected, sql)
        else:
            self.check(sql, expected, got)

    def test_binary(self):
        for template in BINARY:
            for a in VALUES:
                for b in VALUES:
                    self.compare(f"SELECT {template.format(a=a, b=b)} AS x FROM t")

    def test_unary(self):
        for template in UNARY:
            for a in VALUES:
                self.compare(f"SELECT {template.format(a=a)} AS x FROM t")

    def test_queries(self):
        for sql in QUERIES:
            self.compare(sql)


if __name__ == "__main__":
    unittest.main()
