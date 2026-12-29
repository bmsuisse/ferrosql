"""Shared by the coverage tests: an outcome of real sqlglot, computed at run time, against ferrosql's.

Needs `ferrosql` importable and SQLGLOT_CHECKOUT naming a sqlglot checkout at the pinned commit.
"""

import logging
import os
import sys

sys.path.insert(0, os.environ["SQLGLOT_CHECKOUT"])
logging.disable(logging.CRITICAL)

import ferrosql  # noqa: E402, F401
import sqlglot  # noqa: E402, F401

# Inputs of these tests whose outcome differs from sqlglot's on purpose, by issue or fix (docs/fixes.md);
# test_upstream_fixes.py asserts what ferrosql gives instead.
KEPT = ("INSTR(a, b, 1, 2)", "CAST(b AS TIME WITHOUT TIME ZONE)")
FIXED = {
    9709: ("snowflake", (r"REGEXP_REPLACE(x, '(a)', '\\1b')",)),
    "spark": ("spark", KEPT),
    "databricks": ("databricks", ("INSTR(a, b, 1, 2)",)),
    # test_hardening_tsql_blocks.py
    "continued": ("postgres", ("\n'b'", "\n 'b'")),
    "continued-redshift": ("redshift", ("\n'b'", "\n 'b'")),
    "blocks": ("tsql", ("BEGIN RETURN 1 END", "BEGIN SELECT 1 END", "ALTER TABLE t DELETE x", "ANALYZE TABLE t DELETE x", "ANALYZE TABLE t DELETE SYSTEM", "BEGIN /* b */;", "ON DELETE FOO", "DROP HISTOGRAM")),
    "blocks-fabric": ("fabric", ("DROP HISTOGRAM", "ALTER TABLE t DELETE x", "ANALYZE TABLE t DELETE x", "ANALYZE TABLE t DELETE SYSTEM", "BEGIN /* b */;")),
    # test_silent_changes.py
    "time": ("databricks", ("CAST(b AS TIME WITHOUT TIME ZONE)",)),
    "clauses": ("duckdb", ("WITH (x=1) (a INT)", "PARTITIONED BY (BUCKET(a, 16))")),
}

# test_hardening_transpile.py: PostgreSQL's reserved words are quoted, and what it cannot express warns.
# Exact inputs read as PostgreSQL, then built trees written to it.
QUOTED = {
    "SELECT * FROM t ARRAY JOIN",
    "FROM t |> AGGREGATE SUM(a) AS s DESC, COUNT(*) GROUP BY b ASC",
    "SELECT ARRAY<INT>[1], ARRAY<>",
    "SELECT CAST(a AS DECIMAL(1) ARRAY[1]), CAST(b AS INT ARRAY)",
    "SELECT DISTINCT ALL a",
    "SELECT DISTINCT a ALL",
    "SELECT f(FROM := 1)",
    "SELECT SELECT := 1",
    "SELECT a IS",
    "LOCKING TABLE t FOR ACCESS SELECT 1",
    "LOCKING TABLE t IN SHARE MODE SELECT 1",
}
WARNED = {"type_values_struct", "type_MAP", "type_STRUCT", "positional_map_bracket", "posexplode of three names"}

# The executor's `%` takes the dividend's sign, as SQL's does: the rows ferrosql gives instead
REMAINDER = {
    "-0.0 % 5": ["(-0.0,)"],
    "-4.0 % 2": ["(-0.0,)"],
    "0 % -3.0": ["(0.0,)"],
    "4.0 % -2": ["(0.0,)"],
    "SELECT b % f AS x FROM t": ["(1.0,)", "(0.0,)", "(None,)"],
    "SELECT f % 2 AS x FROM t": ["(1.5,)", "(-0.25,)", "(0.0,)"],
    "SELECT f % 2.5 AS x FROM t": ["(1.5,)", "(-2.25,)", "(0.0,)"],
    "SELECT f % TRUE AS x FROM t": ["(0.5,)", "(-0.25,)", "(0.0,)"],
    "SELECT i % 2 AS x FROM t": ["(1,)", "(-1,)", "(0,)"],
    "SELECT i % 2.5 AS x FROM t": ["(1.0,)", "(-2.0,)", "(0.0,)"],
    "f % -f": ["(0.0,)"],
    ("-0.0 % 5", 2): ["(-0.0,)", "(-0.0,)"],
    ("-4.0 % 2", 2): ["(-0.0,)", "(-0.0,)"],
    ("0 % -3.0", 2): ["(0.0,)", "(0.0,)"],
    ("4.0 % -2", 2): ["(0.0,)", "(0.0,)"],
    ("f % -f", 2): ["(0.0,)", "(nan,)"],
}


def fixed(case):
    """Whether a case, `(read, ..., sql)`, is one a fix changes."""
    if not isinstance(case, tuple):
        return False
    if case[0] == "postgres" and isinstance(case[-1], str) and case[-1] in QUOTED:
        return True
    if case[0] in WARNED and case[1] == "postgres":
        return True
    return any(
        case[0] == read and any(part in case[-1] for part in parts) for read, parts in FIXED.values()
    )


SQLGLOT_ERRORS = ("ParseError", "TokenError", "UnsupportedError", "OptimizeError", "SchemaError")


def outcome(function, *args, **kwargs):
    try:
        return "ok", function(*args, **kwargs)
    except Exception as e:  # noqa: BLE001
        name = type(e).__name__
        # ferrosql does not copy sqlglot's internal crashes (AGENTS.md): only "it raised" is compared
        return "error", name if name in SQLGLOT_ERRORS else "other"


class Differences:
    """Collects mismatches, so one test reports all of them."""

    def check(self, case, expected, got):
        # where sqlglot crashes, the port may do anything but crash itself (a Rust panic still fails)
        if expected == ("error", "other") or (got != expected and fixed(case)):
            return
        for remainder, rows in REMAINDER.items():  # a case may be unhashable
            if case == remainder:
                expected = ("ok", (["x"], rows))
        with self.subTest(case=case):
            self.assertEqual(got, expected)
