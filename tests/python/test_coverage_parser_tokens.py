"""The tokenizer and the JSON path tokenizer of every dialect, against sqlglot."""

import importlib
import unittest

from parity import Differences

PACKAGES = ("sqlglot", "ferrosql")

DIALECTS = [
    "", "athena", "bigquery", "clickhouse", "databricks", "dax", "doris", "dremio", "drill", "druid", "duckdb", "dune",
    "exasol", "fabric", "hive", "materialize", "mysql", "oracle", "postgres", "presto", "prql", "redshift",
    "risingwave", "singlestore", "snowflake", "solr", "spark", "spark2", "sqlite", "starrocks", "tableau", "teradata",
    "trino", "tsql",
]

PATHS = [
    "$", "$.a.b", "$..a", "a:b", "$.*", "$[*]", "$[0]", "$[-1]", "$[1:2:3]", "$[:]", "$['a b']", '$["a\\"b"]',
    "$['a\\nb\\a\\b\\f\\r\\t\\v\\0\\e\\N\\/\\=\\`\\\\']", '$."a\\nb"', "$[?(@.a)]", "$[(@.length-1)]", "$[0,'a']",
    "$.1a", "$.1_000", "$.a-b", "$.a-1", "$.a:1", "$[a", "$[", "$.", "$x", "$.a b", "$[1.5]", "$..*", "$.`a`", "$[1_0]", "$['a\\\nb']", "$['a\\\rb']",
]

QUOTED = ["'", '"', "`", "[", "$$", "$t$", "r'", "R\"", "b'", "B\"", "x'", "X\"", "n'", "N'", "u&'", "U&'", "e'", "E'", "q'[", "nq'{", '"""', "'''", "rb'", "br'"]
CLOSERS = {"[": "]", "$t$": "$t$", "$$": "$$", "q'[": "]'", "nq'{": "}'", '"""': '"""', "'''": "'''"}
BODIES = [
    "", "a", "a''b", "a\\'b", "\\", "\\\\", "\\n\\t\\x41\\x4\\xZZ\\101\\7\\400\\0", "\\u0041\\u12\\uD83D\\uDE00", "\\uD800",
    "\\uD800x", "\\uD800\\uD800", "\\uDC00 ", "\\U0001F600\\U00110000", "\\303\\251x", "\\xc3\\xa9x", "\\xe2\\x82\\xacx",
    "\\xf0\\x9f\\x98\\x80x", "\\xc3x", "\\xc3\\x41x", "\\xc3\\xa9", "\\541", "\\x80", "\\u00e9", "é€😀", "0101", "DE AD\tBE", "12",
    "{{ x }}", "a\nb", "%s", "\\z",
]

NUMBERS = [
    "1", "1.5", ".5", "1.", "1..2", "1e5", "1e+5", "1e-5", "1e", "1e+", "1ex", "0x1F", "0x", "0xG", "0b10", "0b", "0b2", "0X1_F",
    "0x_1", "1_000", "1__000", "1_", "1_a", "_1", "1_000.5_0", "0x1__F", "0b1_0", "0b1_", "0o17", "1L", "1S", "1Y", "1D", "1F",
    "1BD", "1d", "10n", "1abc", "1.a", "1.2.3", "1y2", "١", "1١", "²", "1²", "123456789012345678901234567890123456789012345",
    "0x" + "f" * 40,
]

OTHER = [
    "", " ", ";", ";;", "SELECT 1;", "SELECT 1 -- c", "SELECT 1; -- c", "SELECT 1; /* c */", "-- only", "/* only */",
    "/* a /* b */ c */ SELECT 1", "/* a /* b */", "/* open", "#c\nSELECT 1", "--x\n1", "1 --x", "SELECT --1", "1--\x011", "{# j #} 1", "{# j",
    "{{ a }} {% b %} {{- c -}} {%+ d +%}", "SELECT /*+ H */ 1", "UPDATE /*+ H */ t", "a /*+ x */", "SHOW TABLES", "SHOW x; SHOW y",
    "GRANT a; 1", "CALL f(1)", "EXPLAIN  SELECT ';' ; 2", "RENAME TABLE a TO b", "OPTIMIZE t", "@v $v #v :v ?", "@$x",
    "@ 1", "$1", "$a$", "$a b$", "$1$x$1$", "$$x", "$t$x", "$t$x$u$", "$ t$x$ t$", "$a-b$x$a-b$", "@stage/path", "PUT file://a/b @s",
    "GET @s file://x", "COPY INTO t FROM @~/a.csv", "'a' 'b'", "'a'\n'b'", "'a' -- c\n'b'", "'a'\n-- c\n'b'", "'a'\n/* c */\n'b'",
    "'a' /* c\n */ 'b'", "E'a'\n'b'", "X'AB'\n'CD'", "B'1'\n'0'", "'a'\n\n  'b'", "'a'\n--c", "'a'\n/*c", "a\r\nb\rc\td", "é𝔸 = 'é'",
    "x\u00a0y", "x\u2028y", "!= <> <=> !~~* ->> #>> @> <@ ?| ?& || && ** // ~~ !! ^@ &< &> -|- |/ ||/ <-> <#>",
    "SELECT 1\n/* c */", "SELECT a\n/* c */;", "SELECT a\n-- c\n; 1", "U&'a' UESCAPE '!'\n-- c\n\n -- d\n 'b'", "U&'a' UESCAPE '!' \n\t\n--c\n--d\n'b'",
    "SHOW '\\", "SHOW \"", "SHOW a /*", "SHOW {#", "1 --", "SELECT 1 /* c */;", "SHOW /* x", "SHOW a /* x */; 1", "E'a' -- c\n'b'", "E'a'\n-- c\n'b'", "E'a'\n-- c", "E'\\xc3\\q'",
    "b'é\\n'", "b'é\\qé'", "SELECT a FROM t WHERE b = 'unterminated", '"unterminated', "`unterminated", "[unterminated", "UESCAPE '!'",
]

SQL = OTHER + NUMBERS + [f"{q}{body}{CLOSERS.get(q, q[-1])}" for q in QUOTED for body in BODIES] + [q + "a" for q in QUOTED]


def fields(token):
    return token.token_type.name, token.text, token.line, token.col, token.start, token.end, list(token.comments)


def token_outcome(package, dialect, sql):
    instance = importlib.import_module(package).Dialect.get_or_raise(dialect)
    try:
        return "ok", [fields(t) for t in instance.tokenize(sql)]
    except Exception as e:  # noqa: BLE001
        return "error", type(e).__name__, str(e)


def jsonpath(package, dialect, path):
    module = importlib.import_module(f"{package}.jsonpath")
    return repr(module.parse(path, dialect=dialect))


def jsonpath_message(package, dialect, path):
    try:
        return "ok", jsonpath(package, dialect, path)
    except Exception as e:  # noqa: BLE001
        name = type(e).__name__
        return "error", (name, str(e)) if name in ("ParseError", "TokenError") else "other"


class TestTokens(unittest.TestCase, Differences):
    def test_every_dialect(self):
        for dialect in DIALECTS:
            if dialect == "athena":
                continue
            for sql in SQL:
                self.check((dialect, sql), token_outcome("sqlglot", dialect, sql), token_outcome("ferrosql", dialect, sql))

    def test_athena_tokenize(self):
        # known difference: ferrosql-python's tokenize skips Athena.Tokenizer.tokenize (no HIVE_TOKEN_STREAM)
        self.assertNotEqual(*(token_outcome(p, "athena", "SHOW TABLES") for p in PACKAGES))

    def test_base_tokenizer(self):
        # the tokens scanned before an error stay readable on the tokenizer
        for sql in SQL:
            results = []
            for package in PACKAGES:
                tokenizer = importlib.import_module(package).Tokenizer()
                try:
                    tokenizer.tokenize(sql)
                    error = None
                except Exception as e:  # noqa: BLE001
                    error = type(e).__name__, str(e)
                results.append((error, [fields(t) for t in tokenizer.tokens]))
            self.check(sql, *results)

    def test_jsonpath(self):
        for dialect in DIALECTS:
            for path in PATHS:
                expected, got = (jsonpath_message(p, dialect, path) for p in PACKAGES)
                if expected == ("error", ("error", "other")) or expected == ("error", "other"):
                    continue
                self.check((dialect, path), expected, got)


if __name__ == "__main__":
    unittest.main()
