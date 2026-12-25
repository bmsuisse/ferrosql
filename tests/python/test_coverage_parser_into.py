"""`parse_one(into=...)` for every target type, and the parser's options, against sqlglot."""

import importlib
import unittest

from parity import Differences, sqlglot
from test_coverage_parser_statements import LEVELS, PACKAGES

TARGETS = sorted(
    target.__name__ for target in sqlglot.parser.Parser.EXPRESSION_PARSERS if isinstance(target, type)
) + ["TokenType_JOIN_TYPE", "Anonymous", "Literal", "Select"]

FRAGMENTS = [
    "", "a", "a b", "1", "a.b", "(a, b)", "a = 1", "x -> x", "a DESC", "SELECT 1", "WHERE a", "HAVING a", "GROUP BY a", "ORDER BY a",
    "LIMIT 1", "OFFSET 1", "QUALIFY a", "WINDOW w AS (x)", "JOIN t ON a", "WITH t AS (SELECT 1)", "PARTITIONED BY (a)", "CONNECT BY a",
    "WHEN MATCHED THEN DELETE", "RETURNING a", "PARTITION BY a", "PARTITION (a = 1)", "ENGINE = x", "INT", "ARRAY<INT>", "t AS x",
    "LATERAL VIEW EXPLODE(a) b AS c", "PREWHERE a", "CLUSTER BY a", "DISTRIBUTE BY a", "SORT BY a", "CUBE (a)", "ON CONFLICT DO NOTHING",
]


def into(package, target, sql, read, level):
    module = importlib.import_module(package)
    cls = getattr(module.expressions, target, None)
    if cls is None:
        return "missing"
    try:
        tree = module.parse_one(sql, read=read, into=cls, error_level=getattr(module.ErrorLevel, level))
    except Exception as e:  # noqa: BLE001
        name = type(e).__name__
        if name not in ("ParseError", "TokenError"):
            return "error", "other"
        errors = getattr(e, "errors", None)
        # the class object differs only by its module path
        for error in errors or ():
            if isinstance(error.get("into_expression"), type):
                error["into_expression"] = error["into_expression"].__name__
        return "error", name, str(e), errors
    return "ok", repr(tree)


class TestInto(unittest.TestCase, Differences):
    def test_targets(self):
        for target in TARGETS:
            for sql in FRAGMENTS:
                for level in LEVELS:
                    for read in ["", "hive", "snowflake"]:
                        expected, got = (into(p, target, sql, read, level) for p in PACKAGES)
                        self.check((target, sql, level, read), expected, got)


if __name__ == "__main__":
    unittest.main()
