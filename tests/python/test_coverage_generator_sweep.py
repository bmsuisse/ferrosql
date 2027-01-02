"""Every expression class built by hand with missing and unusual arguments, against sqlglot."""

import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot

# Differences left, by the file of the cause: none of them is in the generator
KNOWN = {
    # dialects/helpers.rs raises for a missing argument
    "ArrayAppend", "ArrayConcat", "ArrayPrepend", "DateAdd", "DateFromUnixDate", "DateStrToDate", "DateSub",
    "Datetime", "DatetimeAdd", "DatetimeSub", "Getbit", "MonthsBetween", "Time", "TimeAdd",
    "TimeSub", "TimestampAdd", "TimestampSub", "TsOrDsAdd",
    # generator/jsonpath.rs drops a `this` which is not a string
    "JSONPathFilter", "JSONPathRecursive", "JSONPathScript",
    # docs/fixes.md: ARRAY_ANY([]) is false, not true (removed ARRAY_LENGTH(this) = 0 OR)
    "ArrayAny",
    # docs/fixes.md: DuckDB emits INTERVAL (<expr>) <UNIT> sums for non-literal MAKE_INTERVAL args
    "MakeInterval",
}

EXPR = sqlglot.expressions.Expr
CLASSES = sorted(
    name for name, value in vars(sqlglot.expressions).items()
    if isinstance(value, type) and issubclass(value, EXPR) and value.__name__ == name
    and hasattr(ferrosql.expressions, name)
)


def value(e, shape, key):
    if shape == "int":
        return e.Literal.number(2)
    if shape == "str":
        return e.Literal.string("%Y-%m-%d")
    if shape == "typed":
        return e.cast(key, {"this": "timestamptz", "expression": "text"}.get(key, "int"))
    if shape == "binary":
        return e.cast(key, "binary")
    return e.column(key)


def build(package, name, shape, only, write):
    e = importlib.import_module(package).expressions
    args = {}
    for key in getattr(sqlglot.expressions, name).arg_types:
        if only is None or only == key:
            v = value(e, shape, key)
            args[key] = [v] if key == "expressions" else v
    return getattr(e, name)(**args).sql(write)


def shapes(name):
    keys = getattr(sqlglot.expressions, name).arg_types
    # "" names no key, so the node has no arguments at all
    yield from (("column", only) for only in ("", None, *keys))
    yield from ((shape, None) for shape in ("int", "str", "typed", "binary"))


class TestEveryClass(Differences, unittest.TestCase):
    def test_built_by_hand(self):
        for name in CLASSES:
            differences = Differences() if name not in KNOWN else None
            found = False
            for shape, only in shapes(name):
                for write in ("", "duckdb"):
                    case = (name, shape, only, write)
                    expected = outcome(build, "sqlglot", *case)
                    got = outcome(build, "ferrosql", *case)
                    if differences:
                        self.check(case, expected, got)
                    else:
                        found |= expected != ("error", "other") and expected != got
            if not differences:
                with self.subTest(known=name):
                    self.assertTrue(found, "fixed: remove it from KNOWN")


TRANSPILE = (
    ("snowflake", "SELECT STRTOK_TO_ARRAY(a), STRTOK_TO_ARRAY(a, '.'), STUFF(a, 2, 3, b), STUFF(x'AB', 1, 1, x'CD')"),
    ("postgres", "SELECT LEVENSHTEIN_LESS_EQUAL(a, 'b'), LEVENSHTEIN_LESS_EQUAL(a, 'b', 2)"),
    ("dax", 'EVALUATE ROW("a", MAX(x, 1), "b", MIN(x))'),
)


class TestReportedStatements(Differences, unittest.TestCase):
    def test_transpile(self):
        for read, sql in TRANSPILE:
            for write in ("", "duckdb", read):
                for pretty in (False, True):
                    case = (sql, read, write, pretty)
                    expected = outcome(sqlglot.transpile, sql, read=read, write=write, pretty=pretty)
                    got = outcome(ferrosql.transpile, sql, read=read, write=write, pretty=pretty)
                    self.check(case, expected, got)


if __name__ == "__main__":
    unittest.main()
