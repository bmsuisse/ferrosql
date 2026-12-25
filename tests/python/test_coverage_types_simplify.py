"""optimizer/{simplify,normalize,canonicalize}.py over constants, dates, intervals and NULLs, against sqlglot."""

import importlib
import itertools
import unittest
from random import Random

from parity import Differences, ferrosql, outcome, sqlglot  # noqa: F401

PACKAGES = ("sqlglot", "ferrosql")

SCHEMA = {"t": {"a": "int", "b": "int", "c": "date", "d": "datetime", "e": "text", "f": "double",
                "g": "timestamptz", "h": "timestamp", "s": "struct<x int>"}}

DIALECTS = ["", "mysql", "postgres", "bigquery", "snowflake", "tsql", "redshift", "presto", "spark", "duckdb", "sqlite", "oracle", "clickhouse", "hive"]

UNITS = ["year", "quarter", "month", "week", "day", "hour", "minute", "second", "millisecond", "microsecond", "nanosecond", "decade"]
DATES = ["CAST('2024-03-15' AS DATE)", "CAST('2024-03-31 13:14:15.123456' AS DATETIME)", "CAST('2024-01-31 00:00:00+01:00' AS TIMESTAMPTZ)", "CAST('' AS DATE)", "CAST('x' AS DATE)"]

EXPRESSIONS = [
    "(a * b) * c", "a * (b * c)", "a * ((b + 1) * c)", "a * (b * (c * d))", "a * (b / c * d)", "(s).x", "(a.b).*", "-(a = 1)", "~(a IN (1))", "(a = 1) + 1", "NOT (a = 1)",
    "a = 1 AND a IS NULL", "a = 1 AND b = a", "a = 1 AND IF(a = 1, a, 2) = 2", "x = 1 AND (CASE WHEN x = 2 THEN 1 END) = x",
    "a IS NOT NULL", "1 IS NULL", "NULL IS NOT NULL", "NULL IS NULL", "1 IS NOT NULL", "TRUE IS TRUE", "1 IS NOT DISTINCT FROM 1",
    "NULL <=> NULL", "NOT (NULL)", "NOT (((NULL)))", "NOT (a AND b)", "NOT (a OR b)", "NOT TRUE", "NOT 0",
    "a < 1 AND a > 2", "a < 1 AND a >= 1", "a > 2 AND a < 1", "a > 2 AND a <= 2", "a = 1 AND a < 1", "a = 1 AND a <= 0", "a = 1 AND a > 1",
    "a = 1 AND a >= 2", "a = 1 AND a <> 1", "a = 1 AND a <> 2", "a = 1 AND a = 2", "a < 1 OR a < 2", "a >= 1 OR a > 2", "a < 1 OR a > 0", "a <> 1 AND a < 0",
    "c > CAST('2024-01-01' AS DATE) AND c < CAST('2023-01-01' AS DATE)", "e > 'b' AND e < 'a'",
    "1 + 2 * 3", "1 - 2", "6 / 2", "6.0 / 2", "1 / 0", "1.5 / 0.5", "a - 1 - 2", "1 - a - 2",
    "1 < 2", "'a' < 'b'", "'a' = 'a'", "1 = 1.0", "0.1 + 0.2 = 0.3", "1e400 > 1", "-(-1)", "- - a", "+1 + 2",
    "1 + NULL", "IF(a = NULL, 1, 2)", "IF(1 > NULL, 1, 2)", "a = NULL", "NULL + NULL",
    "CAST(1 AS BOOLEAN) AND x", "CAST('2024-01-31' AS DATE) + INTERVAL '1' MONTH", "INTERVAL '1' DAY + CAST('2024-01-31' AS DATE)",
    "CAST('2024-01-31' AS DATE) - INTERVAL '1' HOUR", "CAST('2024-01-31' AS DATE) + INTERVAL '24' HOUR", "CAST('2024-01-31' AS DATE) * INTERVAL '1' DAY",
    "CAST('9999-12-31' AS DATE) + INTERVAL '1' DAY", "CAST('2024-01-01' AS DATE) + INTERVAL '999999999999999999999999999999999999999' YEAR",
    "CAST('2024-01-01' AS DATE) + INTERVAL 'x' DAY", "CAST('2024-01-01' AS DATE) + INTERVAL (TRUE) DAY", "CAST('2024-01-01' AS DATE) + INTERVAL NULL DAY",
    "DATE_ADD('2024-01-01', 1, 'month')", "DATE_SUB(CAST('2024-01-01' AS DATE), 1, 'hour')", "DATETIME_ADD(CAST('2024-01-01 00:00:00' AS DATETIME), INTERVAL '1' HOUR)",
    "TRUE AND (x OR FALSE)", "x AND NOT x", "x OR NOT x", "a = 1 AND NOT a = 1", "(a OR b) AND (a OR NOT b)", "(a AND b) OR (a AND NOT b)", "a AND (a OR b)", "a OR (NOT a AND b)",
    "(NOT a OR b) AND a", "(a OR b) AND (b OR a) AND c", "x BETWEEN 1 AND 0", "x IN (1)", "x + 1 = 3", "x - 1 > 3", "3 = 1 - x", "x + 1.5 = 3", "c + INTERVAL '1' DAY = CAST('2024-01-01' AS DATE)",
    "c - INTERVAL '1' MONTH = CAST('2024-02-29' AS DATE)", "c + INTERVAL '1' MONTH < CAST('2024-02-29' AS DATE)", "d + INTERVAL '1' HOUR > CAST('2024-01-01 00:00:00' AS DATETIME)",
    "c + INTERVAL '1' HOUR > CAST('2024-01-01' AS DATE)", "h - INTERVAL '1' MINUTE <= CAST('2024-01-01 00:00:00' AS TIMESTAMP)", "g + INTERVAL '1' HOUR = CAST('2024-01-01 00:00:00' AS TIMESTAMPTZ)",
    "CONCAT('a', 'b', e, 'c', 'd')", "CONCAT(e)", "'a' || 'b'", "'a' || e || 'c' || 'd'", "e || 'a' || 'b'", "CONCAT_WS(',', 'a', 'b', e)", "CONCAT_WS(e, 'a', 'b')", "CONCAT_WS(NULL, 'a')", "CONCAT('a', NULL)",
    "COALESCE(a, 1) = 2", "COALESCE(a, 1) = 1", "2 = COALESCE(a, b, 1)", "COALESCE(NULL, a)", "COALESCE(a)", "COALESCE(a, 1) IS NULL", "IF(TRUE, 1, 2)", "CASE WHEN FALSE THEN 1 END", "CASE 1 WHEN 1 THEN 2 ELSE 3 END",
    "STARTSWITH('abc', 'a')", "STARTSWITH(e, '')", "x = 1 OR x = 1", "a AND a AND a", "a XOR a", "TRUE XOR FALSE",
    "x > 5 AND x > 3 AND x > 1", "COALESCE(x, 1) = 1 AND x = 2", "CAST(CAST(a AS INT) AS INT) = 1", "CAST(a AS BIGINT) = 1", "CAST(1 AS INT) + 1 = 2",
    "x IN (1, 2) AND x = 1", "@@x + 1 = 2", "F(1 + 1, a % b, a || b, a = b <> c, -a, +a, ~a, NOT a) + 0", "`Weird`(1) AND \"Q\"(2)", "x[1] IN (SELECT 1) AND EXISTS(SELECT 1) AND a LIKE 'b' ESCAPE 'c' AND a ILIKE b",
    "a DIV b < 1 AND a % b = 0 AND a & b | c ^ d << e >> f > 0", "a ** 2 AND a <=> b AND a IS DISTINCT FROM b AND a OVERLAPS b", "x:y.z AND x->'a' AND x->>'b' AND x @> y",
    "CAST(x AS DECIMAL(10, 2)) AND TRY_CAST(x AS ARRAY<STRUCT<a INT>>)", "DATE_TRUNC('month', c) = c AND EXTRACT(YEAR FROM c) = 2024 AND CURRENT_DATE", "a.b.c AND \"A\".\"B\" AND @p AND :q AND ? AND $1 AND *",
    "SUM(x) OVER (PARTITION BY a ORDER BY b ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) /* c */", "STRUCT(1 AS a) AND ARRAY(1, 2) AND (1, 2) AND X'ab' AND N'x' AND B'1'",
]

TRUNC = [
    f"DATE_TRUNC('{unit}', {column}) {op} {value}"
    for unit, op, column, value in itertools.product(
        UNITS, ["=", "<>", "<", ">="], ["c", "d"],
        ["CAST('2024-01-01' AS DATE)", "CAST('2024-03-11 10:00:00' AS DATETIME)"],
    )
] + [
    f"DATE_TRUNC('{unit}', {date}) = x" for unit in UNITS for date in DATES
] + [
    f"DATE_TRUNC('{unit}', c) IN ({values})"
    for unit in ("month", "week", "nanosecond")
    for values in (
        "CAST('2024-01-01' AS DATE), CAST('2024-02-01' AS DATE)", "CAST('2024-01-01' AS DATE), CAST('2024-01-01 00:00:00' AS DATETIME)",
        "CAST('2024-01-02' AS DATE)", "CAST('2024-01-01' AS DATE), x", "CAST('2024-01-01 00:00:00' AS DATETIME), CAST('2024-01-01 00:00:00+00:00' AS TIMESTAMPTZ)",
    )
] + [f"DATE_TRUNC(WEEK({day}), c) = CAST('2024-01-01' AS DATE)" for day in ("MONDAY", "SUNDAY", "FRIDAY")]

# known difference: the port's number folding stops at 128 bits, Python integers do not
BEYOND_128_BITS = ["170141183460469231731687303715884105727 + 1", "99999999999999999999999999 * 99999999999999999999999999"]

STATEMENTS = [
    "SELECT * FROM t WHERE TRUE", "SELECT COUNT(*) FILTER(WHERE TRUE) FROM t", "SELECT * FROM t WHERE 1 = 1 AND TRUE", "SELECT * FROM t JOIN u ON TRUE WHERE FALSE",
    "SELECT a + 1 + 1 FROM t GROUP BY a + 1 + 1 HAVING a + 1 + 1 > 1", "SELECT * FROM t WHERE a = 1 AND b = a", "SELECT * FROM a JOIN b ON 1 = 1 JOIN c USING (x)",
    "SELECT * FROM a ASOF JOIN b MATCH_CONDITION (a.t >= b.t AND TRUE) ON a.x = b.x AND TRUE",
]


def simplified(package, sql, dialect, typed, options):
    parse = importlib.import_module(package).parse_one
    expression = parse(sql, read=dialect)
    if typed:
        select = parse("SELECT 1 FROM t", read=dialect).select(expression, append=False)
        select = importlib.import_module(f"{package}.optimizer.qualify").qualify(select, schema=SCHEMA, dialect=dialect, validate_qualify_columns=False, quote_identifiers=False)
        annotate = importlib.import_module(f"{package}.optimizer.annotate_types").annotate_types
        expression = annotate(select, schema=SCHEMA, dialect=dialect)
    result = importlib.import_module(f"{package}.optimizer.simplify").simplify(expression, dialect=dialect, **options)
    return result.sql(dialect), repr(result)


DECIMALS = [f"{a} / {b}" for a in ("1.0", "2.0", "10.0", "0.0", "1e30", "1e-30", "99999999999999999999999999999.0", "5.000000000000000000000000000") for b in ("3.0", "7", "0.1", "1e30", "2", "0.0000001")]

# trees the parser does not build
BUILT = [
    "exp.Is(this=exp.column('a'), expression=exp.null(), negate=True)", "exp.Is(this=exp.Literal.number(1), expression=exp.null(), negate=True)",
    "exp.Add(this=exp.cast(exp.Literal.string('2024-01-01'), 'date'), expression=exp.Interval(this=exp.true(), unit=exp.var('day')))",
    "exp.EQ(this=exp.Add(this=exp.column('c'), expression=exp.Interval(this=exp.Literal.string('x'), unit=exp.var('day'))), expression=exp.cast(exp.Literal.string('2024-01-01'), 'date'))",
    "exp.Add(this=exp.cast(exp.Literal.string('2024-01-01'), 'date'), expression=exp.Interval(this=exp.Literal.number(10**38), unit=exp.var('year')))",
    "exp.EQ(this=exp.TimestampTrunc(this=exp.column('c')), expression=exp.cast(exp.Literal.string('2024-01-01'), 'date'))",
    "exp.select('a').from_('t').where(exp.true()).where(exp.false(), append=False)", "exp.Select(expressions=[exp.column('a')], where=exp.Where())",
    "exp.Not(this=exp.Paren(this=exp.null()))",
    "exp.And(this=exp.Anonymous(this=1), expression=exp.column('a'))", "exp.And(this=exp.Anonymous(this=exp.column('f')), expression=exp.column('a'))",
    "exp.And(this=exp.Anonymous(this=None), expression=exp.column('a'))", "exp.And(this=exp.Anonymous(this=[1]), expression=exp.column('a'))", "exp.And(this=exp.Anonymous(this=True), expression=exp.column('a'))",
    "exp.Or(this=exp.Anonymous(this=exp.to_identifier('a\"b', quoted=True), expressions=[exp.Literal(this=10**30, is_string=False), exp.DType.INT, 1, True, []]), expression=exp.Pos(this=exp.column('a')))",
    "exp.Or(this=exp.Var(this=exp.DType.INT), expression=exp.Pos(this=exp.DataType(this=exp.DType.INT, expressions=[exp.DType.TEXT, 10**30, 'x'])))",
    "exp.Or(this=exp.Var(this=10**30), expression=exp.Var(this='a'))",
    "exp.DPipe(this=exp.Literal.string(''), expression=exp.Literal.string(''), safe=True)",
    "exp.Concat(expressions=[exp.Literal.string('a'), exp.Literal.string('b')], safe=True, coalesce=True)", "exp.Concat(expressions=[])", "exp.ConcatWs(expressions=[])",
]


class TestSimplify(unittest.TestCase, Differences):
    def test_built_and_decimals(self):
        def built(package, script, dialect):
            exp = importlib.import_module(f"{package}.expressions")
            expression = eval(script, {"exp": exp})  # noqa: S307
            result = importlib.import_module(f"{package}.optimizer.simplify").simplify(expression, dialect=dialect)
            return repr(result)

        for script in BUILT:
            for dialect in ("", "bigquery"):
                self.check((script, dialect), outcome(built, "sqlglot", script, dialect), outcome(built, "ferrosql", script, dialect))
        for sql in DECIMALS + ["DATE_TRUNC('month', c) IN (CAST('x' AS DATE), CAST('y' AS DATE))", "DATE_TRUNC('month', c) = '2024-01-01'", "c + INTERVAL '1' DAY = '2024-01-01'"]:
            case = (sql, "", False, {})
            self.check(case, outcome(simplified, "sqlglot", *case), outcome(simplified, "ferrosql", *case))
        for dialect in [d.value for d in sqlglot.dialects.Dialects]:
            for sql in ("(a.b).c", "(x).*", "(STRUCT(1 AS y)).y", "(a IS NOT NULL) AND a", "DATE_TRUNC('week', c) = CAST('2024-01-01' AS DATE)"):
                case = (sql, dialect, False, {})
                self.check(case, outcome(simplified, "sqlglot", *case), outcome(simplified, "ferrosql", *case))

    def test_random_normalize(self):
        def run(package, sql, dnf, distance):
            parse = importlib.import_module(package).parse_one
            result = importlib.import_module(f"{package}.optimizer.normalize").normalize(parse(sql), dnf=dnf, max_distance=distance)
            return result.sql()

        random = Random(7)

        def boolean(depth):
            if depth == 0 or random.random() < 0.25:
                return random.choice(["a", "b", "c", "d", "x BETWEEN 1 AND 2", "NOT a", "TRUE"])
            return f"({boolean(depth - 1)} {random.choice(['AND', 'OR'])} {boolean(depth - 1)})"

        for _ in range(300):
            case = (boolean(4), random.random() < 0.5, random.choice([1, 4, 8, 13, 20, 40, 128]))
            if random.random() < 0.3:
                case = (f"SELECT * FROM t WHERE {case[0]} AND EXISTS(SELECT 1 FROM u WHERE {boolean(3)})", *case[1:])
            self.check(case, outcome(run, "sqlglot", *case), outcome(run, "ferrosql", *case))
    def test_simplify(self):
        options = [{}, {"constant_propagation": True, "coalesce_simplification": True}]
        for sql in EXPRESSIONS + TRUNC + STATEMENTS:
            for dialect in DIALECTS if sql in EXPRESSIONS else ("", "bigquery", "postgres", "snowflake"):
                for typed, option in itertools.product((False, True), options):
                    if typed and sql in STATEMENTS:
                        continue
                    case = (sql, dialect, typed, option)
                    self.check(case, outcome(simplified, "sqlglot", *case), outcome(simplified, "ferrosql", *case))

    def test_beyond_128_bits_still_differs(self):
        for sql in BEYOND_128_BITS:
            case = (sql, "", False, {})
            self.assertNotEqual(outcome(simplified, "ferrosql", *case), outcome(simplified, "sqlglot", *case))

    def test_normalize_and_canonicalize(self):
        def run(package, function, sql, dialect, **options):
            parse = importlib.import_module(package).parse_one
            module = importlib.import_module(f"{package}.optimizer.{function}")
            expression = parse(sql, read=dialect)
            if function == "canonicalize":
                annotate = importlib.import_module(f"{package}.optimizer.annotate_types").annotate_types
                expression = annotate(expression, schema=SCHEMA, dialect=dialect)
            result = getattr(module, function)(expression, **({"dialect": dialect} if function == "canonicalize" else options))
            return result.sql(dialect), repr(result)

        boolean = [
            "(a AND b) OR (c AND d)", "(a OR b) AND (c OR d)", "NOT (a AND (b OR NOT c))", "a OR (b AND (c OR (d AND e)))",
            "SELECT * FROM t WHERE (a AND b) OR (c AND d) OR (e AND f)", "(a AND b) OR (c AND d) OR (e AND f) OR (g AND h)", "x", "SELECT 1",
            "IF((a AND b) OR c, 1, (d AND e) OR f)", "f((a AND b) OR c, ((d OR e) AND g) OR h)",
        ]
        for sql, dnf, distance in itertools.product(boolean, (False, True), (0, 3, 128)):
            case = ("normalize", sql, "", dnf, distance)
            self.check(case, outcome(run, "sqlglot", "normalize", sql, "", dnf=dnf, max_distance=distance), outcome(run, "ferrosql", "normalize", sql, "", dnf=dnf, max_distance=distance))
        values = ["a", "c", "d", "h", "g", "e", "f", "'2024-01-01'", "'2024-01-01 10:00:00'", "'x'", "1", "CURRENT_DATE", "CAST(c AS TEXT)", "NULL", "s.x", "z"]
        shapes = ["{0} + {1}", "{0} = {1}", "{0} - {1} > 0", "{0} BETWEEN {1} AND '2025-01-01'", "DATE_ADD({0}, {1}, 'day')", "DATE_TRUNC('month', {0}) = {1}",
                  "DATEDIFF({0}, {1})", "EXTRACT(HOUR FROM {0}) = {1}", "CASE WHEN {0} THEN {1} END", "IF({0}, {1}, 2)", "NOT {0}", "{0} AND {1}", "CONCAT({0}, {1})"]
        for shape, left, right, dialect in itertools.product(shapes, values, ("c", "e", "1", "'2024-01-01'", "d"), ("", "mysql")):
            sql = f"SELECT {shape.format(left, right)} FROM t WHERE {left} ORDER BY a ASC"
            case = ("canonicalize", sql, dialect)
            self.check(case, outcome(run, "sqlglot", *case), outcome(run, "ferrosql", *case))


if __name__ == "__main__":
    unittest.main()
