"""sqlglot's own anonymize tests run against the port, then random inputs compared with sqlglot.

Needs `ferrosql` importable and SQLGLOT_DIR naming a sqlglot checkout at the pinned commit.
"""

import os
import random
import sys
import unittest

sys.path.insert(0, os.environ["SQLGLOT_DIR"])

import ferrosql
import sqlglot.anonymize as original
from sqlglot.dialects.dialect import Dialect
from sqlglot.tokens import Token, TokenType

PY_ANONYMIZE, PY_RENDER = original.anonymize, original.render


def row(t):
    return (t.token_type.name, t.text, t.line, t.col, t.start, t.end, list(t.comments))


def anonymize(sql, dialect=None):
    parser = Dialect.get_or_raise(dialect).parser_class
    names = set(parser.FUNCTIONS) | set(parser.FUNCTION_PARSERS)
    if isinstance(sql, str):
        rows = ferrosql._anonymize(sql, dialect or "", names)
    else:
        rows = ferrosql._anonymize_tokens([row(t) for t in sql], dialect or "", names)
    return [Token(TokenType[kind], *rest) for kind, *rest in rows]


def render(sql, tokens, dialect=None):
    return ferrosql._render(sql, [row(t) for t in tokens], dialect or "")


# sqlglot's tests bind the two names on import; restored, so other tests here still see sqlglot's.
original.anonymize, original.render = anonymize, render
try:
    from tests.test_anonymize import TestAnonymize  # noqa: E402, F401
finally:
    original.anonymize, original.render = PY_ANONYMIZE, PY_RENDER

DIALECTS = [None, "athena", "bigquery", "clickhouse", "databricks", "duckdb", "hive", "mysql",
            "oracle", "postgres", "presto", "redshift", "snowflake", "spark", "sqlite",
            "teradata", "tsql"]
PIECES = [" ", " ", " ", "\n", "\t", "\xa0", "\x1c", "a", "B", "e", "E", "x", "n", "u", "r", "q",
          "é", "😀", "0", "1", "9", ".", "_", "+", "-", "*", "/", "'", "''", '"', "`", "[", "]",
          "$", "$t$", "{", "}", "{#", "#}", "/*", "*/", "/*+", "--", "#", "//", "\\", "(", ")",
          ",", ";", ":", "@", "!", "&", "U&", "UESCAPE", "SELECT ", "FROM ", "COUNT(",
          "JSON_OBJECT(", "r'", "x'", "b'", "N'", "q'[", "]'"]


class TestRandom(unittest.TestCase):
    def test_random(self):
        rng = random.Random(0)
        for _ in range(int(os.environ.get("RANDOM_CASES", "20000"))):
            sql = "".join(rng.choices(PIECES, k=rng.randint(0, 14)))
            dialect = rng.choice(DIALECTS)
            with self.subTest(sql=sql, dialect=dialect):
                try:
                    expected = PY_ANONYMIZE(sql, dialect)
                except Exception:
                    continue  # the port's signature has no error; sqlglot's own crash
                got = anonymize(sql, dialect)
                self.assertEqual([row(t) for t in got], [row(t) for t in expected])
                self.assertEqual(render(sql, got, dialect), PY_RENDER(sql, expected, dialect))


if __name__ == "__main__":
    unittest.main()
