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
    # test_hardening_functions.py: DuckDB knows no unit `MM`
    "short-units": ("spark2", ("SELECT TRUNC(x, 'mm')",)),
    "databricks": ("databricks", ("INSTR(a, b, 1, 2)",)),
    # test_hardening_tsql_blocks.py
    "continued": ("postgres", ("\n'b'", "\n 'b'")),
    "continued-redshift": ("redshift", ("\n'b'", "\n 'b'")),
    "blocks": ("tsql", ("BEGIN RETURN 1 END", "BEGIN SELECT 1 END", "ALTER TABLE t DELETE x", "ANALYZE TABLE t DELETE x", "ANALYZE TABLE t DELETE SYSTEM", "BEGIN /* b */;", "ON DELETE FOO", "DROP HISTOGRAM", "EXECUTE p WITH RECOMPILE")),
    "blocks-fabric": ("fabric", ("DROP HISTOGRAM", "ALTER TABLE t DELETE x", "ANALYZE TABLE t DELETE x", "ANALYZE TABLE t DELETE SYSTEM", "BEGIN /* b */;")),
    # test_silent_changes.py
    "time": ("databricks", ("CAST(b AS TIME WITHOUT TIME ZONE)",)),
    "clauses": ("duckdb", ("WITH (x=1) (a INT)", "PARTITIONED BY (BUCKET(a, 16))")),
    # test_hardening_web.py
    "column-unit": ("duckdb", ("SELECT DATE_TRUNC(x, y)",)),
    # docs/fixes.md: spark2 inherits Spark->DuckDB FROM_UTC_TIMESTAMP and short DATE_TRUNC unit fixes
    "spark2-temporal": ("spark2", ("from_utc_timestamp(x, 'UTC')", "DATE_TRUNC('mm', x")),
    # docs/fixes.md: DuckDB emits INTERVAL (<expr>) <UNIT> sums for non-literal MAKE_INTERVAL args
    "make-interval": ("postgres", ("SELECT MAKE_INTERVAL(a",)),
}

# test_hardening_transpile.py: PostgreSQL's reserved words are quoted as names, and what it cannot express raises.
# What ferrosql writes for an input read as PostgreSQL instead of sqlglot's text; the trees still match.
QUOTED = {
    "SELECT * FROM t ARRAY JOIN": 'SELECT * FROM t AS "array" CROSS JOIN',
    "FROM t |> AGGREGATE SUM(a) AS s DESC, COUNT(*) GROUP BY b ASC": 'WITH __tmp1 AS (SELECT b AS "asc", SUM(a) AS s, COUNT(*) FROM t GROUP BY "asc" ORDER BY s DESC) SELECT * FROM __tmp1',
    "SELECT ARRAY<INT>[1], ARRAY<>": 'SELECT CAST(ARRAY[1] AS INT[]), "array" <>',
    "SELECT CAST(a AS DECIMAL(1) ARRAY[1]), CAST(b AS INT ARRAY)": 'SELECT CAST(a AS DECIMAL(1)) AS "array"',
    "SELECT DISTINCT ALL a": 'SELECT DISTINCT "all" AS a',
    "SELECT DISTINCT a ALL": 'SELECT DISTINCT a AS "all"',
    "SELECT a IS": 'SELECT a AS "is"',
    "LOCKING TABLE t FOR ACCESS SELECT 1": 'LOCKING AS "table"',
    "LOCKING TABLE t IN SHARE MODE SELECT 1": 'LOCKING AS "table"',
}
# What built trees written to PostgreSQL give where `unsupported` raises: the message, or the error's class
NO_MAPS = "STRUCT and MAP types are not supported"
RAISES = {
    "type_values_struct": NO_MAPS,
    "type_MAP": NO_MAPS,
    "type_STRUCT": NO_MAPS,
    "positional_map_bracket": NO_MAPS,
    "posexplode of three names": "UnsupportedError",
}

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


# test_hardening_functions.py: ferrosql's text for a part of what a case compares. The week of a date which starts
# on Monday is Spark's `WEEK`; `ISOWEEK` is NULL there.
REWRITTEN = {"DATE_TRUNC(x, ISOWEEK)": ("TRUNC(x, \'ISOWEEK\')", "TRUNC(x, \'WEEK\')")}


# Cases, `(sql, ...)` or `(sql, dialect, ...)`, where sqlglot returns other rows or types or raises on a star it could keep (docs/fixes.md):
# test_hardening_wrong_results.py asserts what ferrosql gives instead.
WRONG_RESULTS = (
    "x + 1.5 = 3",
    # test_hardening_functions.py: Spark binds `&` above `|`
    "a DIV b < 1 AND a % b = 0 AND a & b | c ^ d << e >> f > 0",
    "SELECT x[1] FROM (SELECT [1] AS x, [2] AS x) AS s",
    "SELECT y.x[1] FROM (SELECT [1] AS x) AS s",
    ("1.5 / 0.5", "duckdb"),
    ("6.0 / 2", "duckdb"),
    # sqlglot writes `c <> a = b` for `c <> (a = b)`, which reads as `(c <> a) = b`
    "F(1 + 1, a % b, a || b, a = b <> c, -a, +a, ~a, NOT a) + 0",
    # a `USING` after a comma reads the table after it, sqlglot reads the one before
    ("qualify_columns", "SELECT zz FROM x, y JOIN unknown USING (b)"),
    # 1.0.0 optimizer fixes: do not hoist correlated derived tables or reorder duplicate join aliases
    "SELECT (SELECT s.v FROM (SELECT y.b + x.a AS v FROM y) AS s JOIN x ON 1) AS q FROM x",
    "SELECT (SELECT (SELECT s.v FROM x) FROM (SELECT y.b + x.a AS v FROM y) AS s) AS q FROM x",
    ("optimize_joins", "SELECT x.a FROM x JOIN y ON x.b = y.b JOIN x AS x2 ON x2.a = x.a JOIN y ON 1"),
    ("eliminate_subqueries", "SELECT x.a, (SELECT MAX(q.b) FROM (SELECT y.b FROM y WHERE y.c = x.c) AS q) AS m FROM x"),
    ("eliminate_subqueries", "SELECT (SELECT MAX(q.v) FROM (SELECT x.a + y.d AS v FROM y) AS q) AS m FROM x"),
    # 1.0.0 unnest_subqueries fix: do not decorrelate IN subqueries with UDTFs (e.g. BigQuery ARRAY_AGG fails on NULL)
    "SELECT a FROM x WHERE a IN (SELECT e FROM w, UNNEST(w.arr) AS e WHERE w.n = x.b)",
)

# test_hardening_wrong_results.py: ORDER BY and LIMIT stay outside the DISTINCT ON emulation
EMULATED = (
    "SELECT DISTINCT ON (a) a, b FROM t ORDER BY a, b",
    "SELECT DISTINCT ON (1) a, b FROM t ORDER BY 2",
    "SELECT TOP 5 DISTINCT ON (a) a FROM t",
)


# Whole inputs whose outcome differs from sqlglot's on purpose, with the read dialects it differs in; None where
# the parser itself differs, in every dialect. Pipe operators apply in turn and more of them are read
# (test_hardening_pipe.py); T-SQL's CURRENT_DATE is a date (test_hardening_syntax.py).
HUGE = "999999999999999999999999999999999999999999"
DIFFERENT = {
    "1e30 / 1e30": None,  # stays a float division, not the integer 1 (test_hardening_wrong_results.py)
    "FROM t |> OFFSET 1": None,
    "FROM t |> OFFSET 1 |> OFFSET 2": None,
    "FROM t |> OFFSET 1 |> OFFSET 1.25": None,
    "FROM t |> OFFSET 1 |> OFFSET -" + HUGE: None,
    f"FROM t |> OFFSET {HUGE} |> OFFSET {HUGE}": None,
    "FROM t |> LIMIT 3 |> OFFSET 1 |> OFFSET 2": None,
    "FROM t |> DROP a": None,
    "FROM t |> SET a = 1": None,
    "FROM t |> SELECT a |> SET a = 1 |> RENAME a AS b |> DROP a": None,
    "FROM t |> AS x |> EXTEND 1 AS y |> DROP y |> RENAME a AS b": None,
    "FROM t |> WINDOW SUM(a) OVER () AS w |> CALL f()": None,
    "FROM t |> CALL f(1)": None,
    "FROM t |> AGGREGATE COUNT(*) GROUP AND ORDER BY a": None,
    "FROM t |> AGGREGATE COUNT(*) GROUP AND ORDER BY a DESC": None,
    "FROM t |> UNION ALL (SELECT 1 UNION SELECT 2), (SELECT 3)": None,
    "FROM t |> WHERE a |> UNION DISTINCT BY NAME (SELECT 1 ORDER BY 1 LIMIT 1)": None,
    "FROM t |> LIMIT 1 OFFSET 99999999999999999999 |> LIMIT 2 OFFSET 99999999999999999999": None,
    "FROM t |> LIMIT 1 OFFSET 170141183460469231731687303715884105727 |> LIMIT 1 OFFSET 1": None,
    "FROM t |> LIMIT 2 |> LIMIT ALL OFFSET 1": (
        "athena", "databricks", "duckdb", "dune", "materialize", "postgres", "presto", "redshift", "risingwave",
        "spark", "trino",
    ),
    "FROM t |> AGGREGATE SUM(a) AS s DESC, COUNT(*) GROUP BY b ASC": ("bigquery", "postgres"),
    "FROM t |> TABLESAMPLE SYSTEM (1 PERCENT)": ("databricks",),
    "/* a */ BEGIN /* b */; COMMIT AND NO CHAIN": ("databricks",),
    "DATE_TRUNC('month', c) = c AND EXTRACT(YEAR FROM c) = 2024 AND CURRENT_DATE": ("tsql",),
    "SELECT CURTIME (FORMAT 'HH'), CURDATE (FORMAT 'YY')": ("teradata",),
    "SELECT CURDATE()": ("exasol", "teradata"),
    "SELECT ADD_MONTHS(CURRENT_DATE, 1), ADD_MONTHS(CURRENT_TIMESTAMP, 1.5)": ("snowflake",),
    # #24: a comment between the last CTE and the query is the query's (test_hardening_comments.py)
    "/* a */ WITH x AS (SELECT 1) /* b */ SELECT 1": None,
    ";WITH a AS (SELECT 1) /* c */ MERGE t USING a ON 1 = 1 WHEN MATCHED THEN DELETE;": None,
    # 1.0.0 Wave 1 comment fixes: preserve comments across `.` and `::` (docs/fixes.md)
    "SELECT /* a */ a /* b */ . /* c */ b": None,
    "SELECT x::INT./* c */y": None,
    "SELECT a.b./* c */c": None,
    "SELECT f(x)./* c */y, a./* d */f()": None,
    "SELECT a . /* c */ b.c": None,
    "SELECT a /* b */ :: /* c */ INT": None,
}


# Issues #16 to #18, asserted by test_hardening_transpile.py: no gap for what a target cannot write, parentheses
# and routine clauses PostgreSQL reads, DuckDB's time travel. Built trees by name, statements by (dialect, SQL),
# scripts by a part of their text.
CHANGED_TREES = ("bracket_json_chain", "positional_json_bracket", "positional_map_bracket", "(STRUCT(1 AS y)).y")
CHANGED_SQL = {
    ("bigquery", "SELECT FILTER(a, x INT -> x > 0)"),
    ("materialize", "SELECT FILTER(a, x INT -> x > 0)"),
    ("postgres", "SELECT FILTER(a, x INT -> x > 0)"),
    ("redshift", "SELECT FILTER(a, x INT -> x > 0)"),
    ("risingwave", "SELECT FILTER(a, x INT -> x > 0)"),
    ("duckdb", "SELECT * FROM t FOR SYSTEM_TIME AS OF x"),
    ("postgres", "CREATE FUNCTION f() NO SQL AS 'x'"),
    ("postgres", "SELECT EXTRACT(x.y FROM a), EXTRACT(`x y` FROM a)"),
    ("postgres", "SELECT f(x)./* c */y, a./* d */f()"),
    ("postgres", "SELECT x::INT./* c */y"),
    ("redshift", "SELECT a IN UNNEST(x), b NOT IN (SELECT 1)"),
    ("redshift", "SELECT x NOT IN UNNEST(y"),
    ("redshift", "SELECT * FROM t LATERAL VIEW EXPLODE(x) y AS z"),
    # docs/fixes.md: ANSI INTERVAL '...' YEAR TO MONTH spans translate to DuckDB multi-part intervals
    ("duckdb", "SELECT INTERVAL '1' DAY TO SECOND, INTERVAL '1-2' YEAR TO MONTH, INTERVAL 1 + 1 DAY"),
}
# (read, write, SQL), without `unsupported` raising
CHANGED_TRANSPILE = {
    ('bigquery', 'tsql', "SELECT SPLIT_PART(x, '.', 1.5)"),
    ('snowflake', 'tsql', "SELECT SPLIT_PART('a.b', '.', -1)"),
    ('bigquery', 'redshift', 'SELECT EXPLODE(x)'),
    ('bigquery', 'redshift', 'SELECT * FROM UNNEST(a, b)'),
    ('bigquery', 'redshift', 'SELECT x IN UNNEST(y)'),
    ('bigquery', 'redshift', 'SELECT UNNEST(x)'),
    ('spark', 'redshift', 'SELECT EXPLODE(x)'),
    ('databricks', 'spark', "SELECT * FROM read_parquet('a', 'b')"),
    ('duckdb', 'spark', 'SELECT * FROM READ_PARQUET(x, hive_partitioning => 1)'),
    ('snowflake', 'fabric', 'SELECT TO_TIMESTAMP(x, 3), TO_TIMESTAMP(x, 0), TO_TIMESTAMP(x)'),
}
CHANGED_OTHER = (
    ("clickhouse", 0, None),
    ("clickhouse", 1, None),
    ("bigquery", "tsql", "SELECT SPLIT_PART(x, '.', 1.5)", None),
    ("tsql", "SELECT PARSENAME('a.b', 99999999999999999999)"),
)
CHANGED_SCRIPTS = (
    'H("SELECT FILTER(x, (a, i)',
    "e.Bracket(this=e.Concat(",
    "e.ArrayFilter(this=col(",
    "e.MakeInterval(year=v,",
)

# test_hardening_tsql_blocks.py: no T-SQL. A statement's word ends the statement before it, and what cannot
# be read is kept as written at IGNORE and WARN, where sqlglot drops or invents parts (docs/fixes.md)
READER = {
    'WITH a AS (SELECT 1) SHOW TABLES',
    'SELECT a:b::',
    'SELECT {a: 1',
    'SELECT a:b[x]',
    'FROM t |> SET a = 1',
    'CREATE VIEW v SHOW x',
    'CREATE TABLE t SHOW x',
    'DROP SCHEMA ( /* c */',
    'CREATE SCHEMA s CALL x',
    'INSERT INTO t SET a + 1',
    'ALTER TABLE t ALTER DISTKEY',
    'EXPLAIN FORMAT=JSON SELECT 1',
    'CREATE FUNCTION f() AS SHOW x',
    'SELECT a:b, a:b.c[0]::INT, a:[0]',
    'CREATE PROCEDURE p AS SHOW TABLES',
    'CREATE VIEW v AS EXPLAIN SELECT 1',
    'CREATE TABLE t (a INT) SHOW TABLES',
    'SELECT IF(a, b, c), IF a THEN b END',
    'CREATE PROCEDURE p WITH x AS SELECT 1',
    'CREATE TABLE t (a INT, UNIQUE (a) USING 1)',
    'FROM t |> WINDOW SUM(a) OVER () AS w |> CALL f()',
    'ALTER TABLE t DROP COLUMN IF EXISTS a, IF EXISTS b',
    'FROM t |> AS x |> EXTEND 1 AS y |> DROP y |> RENAME a AS b',
}


def changed(case):
    if isinstance(case, str):
        return any(part in case for part in CHANGED_SCRIPTS)
    if len(case) == 4 and case[3] is None and case[:3] in CHANGED_TRANSPILE:
        return True
    if case[0] in CHANGED_TREES:
        return case[1] == "postgres"
    return case in CHANGED_OTHER or (len(case) == 3 and isinstance(case[2], str) and (case[0], case[2]) in CHANGED_SQL)


DUCKDB_SPARK_FIXES = ("FROM_UTC_TIMESTAMP(t, 'z')", "ARRAY_REPEAT(x, 3)")


def fixed(case):
    """Whether a case, `(read, ..., sql)` or `(sql, ...)`, is one a fix changes."""
    values = case if isinstance(case, tuple) else (case,)
    for value in values:
        if isinstance(value, str) and value in DIFFERENT:
            reads = DIFFERENT[value]
            if reads is None or any(read in values for read in reads):
                return True
    return isinstance(case, tuple) and (
        any(part in EMULATED for part in case)
        or case[0] in WRONG_RESULTS
        or case[0] in ("tsql", "fabric") and case[-1] in READER
        or case[:2] in WRONG_RESULTS
        or any(case[0] == read and any(part in case[-1] for part in parts) for read, parts in FIXED.values())
        or (
            len(case) == 4
            and case[0] == "spark"
            and case[1] == "duckdb"
            and isinstance(case[3], str)
            and any(part in case[3] for part in DUCKDB_SPARK_FIXES)
        )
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
        if expected == ("error", "other") or (got != expected and (changed(case) or fixed(case))):
            return
        if isinstance(case, tuple) and len(case) == 3:
            name, write, sql = case
            if name == "postgres" and expected[0] == "ok" and isinstance(sql, str) and sql in QUOTED:
                expected = "ok", [(tree, out and QUOTED[sql]) for tree, out in expected[1]]
            # the third part of a built tree's case is its options or unsupported level
            if name in RAISES and write == "postgres" and ("RAISE" in str(sql) or sql == "IMMEDIATE"):
                expected = "error", RAISES[name]
        for part, (theirs, ours) in REWRITTEN.items():
            if isinstance(case, str) and part in case and expected[0] == "ok":
                expected = "ok", expected[1].replace(theirs, ours)
        for remainder, rows in REMAINDER.items():  # a case may be unhashable
            if case == remainder:
                expected = ("ok", (["x"], rows))
        with self.subTest(case=case):
            self.assertEqual(got, expected)
