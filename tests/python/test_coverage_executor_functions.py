"""The functions of ENV called by name, which reaches them with any number and type of arguments."""

import unittest

from parity import Differences, outcome, sqlglot  # noqa: F401

from test_coverage_executor_objects import OBJECTS, SCHEMA, expected_executor, executor, rows

# names which the base dialect parses to no expression of its own, or to one the optimizer leaves alone
NAMES = [
    "ADD", "ARRAYANY", "ARRAYCONCAT", "ARRAYTOSTRING", "BITWISEAND", "BITWISELEFTSHIFT", "BITWISEOR",
    "BITWISERIGHTSHIFT", "BITWISEXOR", "CONCATWS", "COUNT", "DATESTRTODATE", "DOT", "EQ", "FIRST", "GT", "GTE", "IF", "ILIKE",
    "INT", "INTDIV", "JSONEXTRACT", "LEFT", "LT", "LTE", "MAP", "MIN", "MOD", "MUL", "NEQ", "ORD", "RIGHT",
    "SAFECONCAT", "STRFTIME", "STRPOSITION", "STRTOTIME", "STRUCT", "SUB", "TIMESTRTOTIME", "UNIXTOTIME",
    "CONCAT", "SUBSTRING", "ROUND", "TRIM", "LENGTH", "COALESCE", "DATEDIFF", "INTERVAL", "LIKE", "NOT", "POW", "MAX",
]

ARGUMENTS = [
    "", "i", "s", "arr", "NULL", "i, i", "f, i", "s, s", "arr, arr", "arr, i", "i, arr", "tup, tup", "dct, dct", "d, d", "ts, ts",
    "d, ts", "tz, ts", "td, td", "tm, tm", "st, st", "s, i", "i, s", "arr, s", "dct, s", "NULL, i", "i, NULL", "i, i, i",
    "s, s, i", "s, i, i", "arr, s, s", "NULL, NULL, NULL",
    "'2024-03-05', '%Y'", "'%d/%m/%Y %H:%M:%S.%f|%y|%I|%p|%j|%B|%b|%A|%a|%%|%q|%', '2024-03-05 13:14:15.5'",
    "'nope', '2024'", "'2024-03-05T01:02:03+05:30'", "'not a date'",
]

# written out, as the clock may move between the two runs
CLOCKS = ["CURRENTDATETIME", "CURRENTTIMESTAMP", "CURRENTTIME", "CURRENTDATE"]


# what returns an object of Python's own (a generator, a `reverse_key`) is looked into instead
EXPRESSIONS = [
    "ARRAYUNIQUEAGG(ZIPNOTNULL(tup, tup))", "ARRAYUNIQUEAGG(ZIPNOTNULL(i))", "ORDERED(i, FALSE, TRUE)", "ORDERED(NULL, TRUE, FALSE)", "ORDERED(i)",
    "ARRAYUNIQUEAGG(arr)", "ARRAYUNIQUEAGG(i)", "ARRAYUNIQUEAGG(i, i)", "INT(s, 36)", "STRUCT('k', i, 'k', f)", "INT(s, 99)", "INT(i, 2)",
]


class TestExecutorFunctions(Differences, unittest.TestCase):
    def compare(self, case, sql):
        for row in OBJECTS:
            tables = {"t": [row]}
            self.check(
                (case, row["i"]),
                outcome(rows, expected_executor.execute, sql, tables=tables, schema=SCHEMA),
                outcome(rows, executor.execute, sql, tables=tables, schema=SCHEMA),
            )

    def test_by_name(self):
        for name in NAMES:
            for arguments in ARGUMENTS:
                sql = f"SELECT {name}({arguments}) AS x FROM t"
                self.compare(sql, sql)

    def test_expressions(self):
        for e in EXPRESSIONS:
            sql = f"SELECT {e} AS x FROM t"
            self.compare(sql, sql)

    def test_clocks(self):
        for name in CLOCKS:
            sql = f"SELECT YEAR({name}()) > 2000 AS x, {name}() = NULL AS y FROM t"
            self.compare(sql, sql)


if __name__ == "__main__":
    unittest.main()
