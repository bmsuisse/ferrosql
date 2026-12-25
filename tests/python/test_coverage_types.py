"""The typing tables of every dialect (optimizer/typing) and annotate_types, node types compared against sqlglot."""

import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot  # noqa: F401

PACKAGES = ("sqlglot", "ferrosql")

DIALECTS = [d.value for d in sqlglot.dialects.Dialects]

TYPES = [
    "BOOLEAN", "TINYINT", "SMALLINT", "INT", "BIGINT", "INT128", "UTINYINT", "USMALLINT", "UINT", "UBIGINT",
    "UINT128", "UINT256", "BIGNUM", "FLOAT", "DOUBLE", "DECIMAL", "DECIMAL(10, 2)", "DECFLOAT", "MONEY", "SMALLMONEY",
    "BIT", "VARCHAR", "TEXT", "TINYTEXT", "LONGTEXT", "BINARY", "VARBINARY", "TINYBLOB", "BLOB", "DATE", "DATETIME",
    "TIMESTAMP", "TIMESTAMPTZ", "TIMESTAMPNTZ", "TIMESTAMP_S", "TIME", "TIMETZ", "INTERVAL", "JSON", "VARIANT", "ARRAY",
    "ARRAY<INT>", "ARRAY<ARRAY<TEXT>>", "ARRAY<DECIMAL(10, 2)>", "MAP<TEXT, INT>", "STRUCT<a INT>",
    "LOWCARDINALITY(INT)", "NULL", "UNKNOWN",
]
# literal and compound operands, on top of a column cast to each type
OTHERS = ["1", "-1", "- -1", "-(-9223372036854775808)", "+1", "-(+(x))", "'a'", "-0e0", "NULL", "x", "(SELECT 1)", "[1, 2]"]


def operand(package, spec):
    exp = importlib.import_module(f"{package}.expressions")
    if spec in TYPES:
        return exp.Cast(this=exp.column("x"), to=exp.DataType.build(spec))
    return importlib.import_module(package).parse_one(spec)


def node(package, name, spec, second, full):
    """A node of class `name` with its required arguments (all of them when `full`)."""
    exp = importlib.import_module(f"{package}.expressions")
    cls = getattr(exp, name)
    args = {}
    for key, required in cls.arg_types.items():
        if not (required or full or key in ("this", "expression", "expressions")):
            continue
        if key == "unit":
            args[key] = exp.var("DAY" if full else "HOUR")
        elif key in ("this", "true"):
            args[key] = operand(package, spec)
        elif key == "expressions":
            args[key] = [operand(package, spec), operand(package, second)]
        elif key == "to" or key == "target_type":
            args[key] = exp.DataType.build("DATE")
        else:
            args[key] = operand(package, second)
    return cls(**args)


def typed(package, tree, dialect, schema=None):
    annotate = importlib.import_module(f"{package}.optimizer.annotate_types").annotate_types
    tree = annotate(tree, dialect=dialect, schema=schema)
    return [(type(n).__name__, repr(n.type), n.meta.get("nonnull")) for n in tree.walk()]


def built(package, dialect, *spec):
    return typed(package, node(package, *spec), dialect)


def rules(dialect):
    """The classes this dialect types with its own function, or differently from the base dialect."""
    base = sqlglot.Dialect.get_or_raise("").EXPRESSION_METADATA
    own = sqlglot.Dialect.get_or_raise(dialect).EXPRESSION_METADATA
    return [c.__name__ for c, rule in own.items() if not dialect or rule is not base.get(c)]


KEY_SPECS = ["INT", "VARCHAR", "DOUBLE", "DATE", "ARRAY<INT>", "UBIGINT", "DECIMAL(10, 2)", "TIMESTAMP", "NULL", "1"]

def behaviour(function):
    """Equal for annotators that do the same thing."""
    code = function.__code__
    closure = tuple(repr(cell.cell_contents) for cell in function.__closure__ or ())
    return code.co_code, code.co_names, repr(code.co_consts), closure, repr(function.__defaults__)


# operand pairs and shapes the matrix above does not make
STATEMENTS = [
    f"SELECT {e} FROM t" for e in [
        "1", "-1", "2147483648", "-2147483649", "9223372036854775808", "-9223372036854775809", "170141183460469231731687303715884105728", "1.5", "-(x)", "- -5", "-(-9223372036854775808)",
        "ARRAY_CONCAT([NULL], ['a'])", "ARRAY_CONCAT([1], [NULL])", "ARRAY_CONCAT([[1]], [[2.5]])", "ARRAY_CONCAT([STRUCT(1 AS a)], [STRUCT(2 AS b)])",
        "RAND()", "RANDOM()", "CAST(1 AS INT) + u", "u + CAST(1 AS UBIGINT)", "CAST(1 AS UBIGINT) - i", "-+-x", "- + - CAST(x AS INT)",
        "SIGN(CAST(x AS SMALLMONEY))", "CEIL(CAST(x AS SMALLMONEY))", "-(CAST(x AS USMALLINT))", "-(CAST(x AS UBIGINT))", "-(CAST(x AS UINT128))", "-(CAST(x AS UINT256))", "-(unknown_column)",
        "(SELECT 1)", "((SELECT CAST(1 AS UInt8)))", "x IN ((SELECT CAST(1 AS UInt8)))", "ARRAY(SELECT AS STRUCT 1 AS a)", "ARRAY(SELECT AS STRUCT 1 AS a, z AS b)", "ARRAY(SELECT 1 AS a UNION ALL SELECT 2)",
        "ARRAY(SELECT AS STRUCT 1 AS a UNION ALL SELECT AS STRUCT 2 AS a)", "ARRAY(SELECT AS STRUCT z AS a UNION ALL SELECT AS STRUCT z AS a)", "ARRAY((SELECT 1 AS a, 2 AS b) UNION ALL SELECT 3, 4)",
        "ARRAY(SELECT z)", "ARRAY(SELECT x FROM t)", "ARRAY(STRUCT(1 AS a), STRUCT(2))", "ARRAY((SELECT AS STRUCT 1 AS a UNION ALL SELECT 2 AS a))",
        "LPAD(NULL, 2, unknown_column)", "LPAD(NULL, 2, CAST(x AS BLOB))", "LPAD(NULL, 2, 'a')", "LPAD(NULL, 2)", "CAST(x AS JSON)[0]", "CAST(x AS JSON)[0:1]", "CAST(x AS MAP<TEXT, INT>)['a']",
        "IFF(a, 1, 2)", "NVL2(1, 2)", "DECODE(x, 1, 2, 'a')", "PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY i)", "PERCENTILE_DISC(0.5) WITHIN GROUP (ORDER BY i, u)", "LISTAGG(x) WITHIN GROUP (ORDER BY i)",
        "MEDIAN(CAST(x AS DECIMAL(38, 37)))", "VAR_SAMP(CAST(x AS DECFLOAT))", "KURTOSIS(CAST(x AS DOUBLE))", "DATE_TRUNC('month', '2024-01-01')", "DATE_TRUNC(MONTH, d)", "TIMESTAMP_ADD(x, INTERVAL 1 DAY)",
        "SHA2(x, 0)", "SHA2(x, 224)", "SHA2(x, 7)", "SHA2(x, n)", "EXTRACT(EPOCH FROM d)", "DATE_PART('epoch', d)", "x::VARIANT:a", "CAST(x AS ARRAY)[0]", "CAST(x AS ARRAY<INT>)[0]",
        "TO_TIMESTAMP(x, 'YYYY')", "TIMESTAMP_FROM_PARTS(1, 2, 3, 4, 5, 6)", "MAX_BY(i, u, 3)", "FLOOR(CAST(x AS TEXT), 2)", "APPROX_QUANTILE(i, unknown_column)", "APPROX_QUANTILE(CAST(x AS TIMESTAMP_NS), 0.5)",
        "DATETIME_TRUNC('2024-01-01', MONTH)", "TIMESTAMP_TRUNC('2024-01-01', MONTH)", "CEIL(CAST(x AS DECIMAL))", "SIGN(CAST(x AS DECIMAL))",
        "QUANTILE_CONT(x, 0.5)", "x + INTERVAL 1 DAY", "INTERVAL 1 DAY + d", "d - d", "STRUCT(1 AS a, 'x')", "MAP(['a'], [1])", "i IS NULL", "EXISTS(SELECT 1)", "x.y.z", "f.a.b", "f['a'].b",
    ]
]

SCHEMA = {"t": {"a": "boolean", "x": "text", "i": "int", "u": "ubigint", "d": "date", "n": "int", "f": "struct<a struct<b int>, m map<text, int>>"}}

QUERIES = [
    "SELECT u.v, v FROM t, UNNEST([1, 2]) AS u(v)", "SELECT * FROM UNNEST([STRUCT(1 AS a, 'x' AS b)])", "SELECT u FROM UNNEST([STRUCT(1 AS a)]) AS u", "SELECT pos, u FROM UNNEST([1.5]) AS u WITH OFFSET AS pos",
    "SELECT a, b FROM t CROSS JOIN UNNEST(GENERATE_DATE_ARRAY('2020-01-01', '2020-02-01')) AS b", "SELECT col FROM t LATERAL VIEW EXPLODE(ARRAY(1, 2)) s AS col",
    "SELECT k, v FROM t LATERAL VIEW EXPLODE(MAP('a', 1)) s AS k, v", "SELECT p, c FROM t LATERAL VIEW POSEXPLODE(ARRAY('a')) s AS p, c", "SELECT c FROM t LATERAL VIEW INLINE(ARRAY(STRUCT(1 AS c))) s AS c",
    "SELECT value FROM t, LATERAL FLATTEN(input => [1]) AS f", "SELECT * FROM t PIVOT(SUM(i) FOR x IN ('a', 'b'))", "SELECT * FROM t PIVOT(SUM(i) AS s, MAX(u) FOR x IN ('a' AS aa, 'b'))",
    "SELECT * FROM t PIVOT(SUM(i) FOR (x, a) IN (('a', TRUE)))", "SELECT * FROM t UNPIVOT(val FOR name IN (i, u))", "SELECT * FROM t PIVOT(SUM(i) FOR x IN (SELECT x FROM t))",
    "SELECT * FROM t AS p PIVOT(SUM(i) FOR x IN ('a')) AS q(c1, c2, c3)", "SELECT a FROM (SELECT 1 AS a UNION ALL SELECT 2.5) AS s", "SELECT * FROM (SELECT 1 AS a, 'x' UNION SELECT NULL, 2 UNION SELECT 2.0, NULL) AS s",
    "SELECT * FROM (SELECT 1 AS a UNION BY NAME SELECT 'x' AS b) AS s", "WITH c AS (SELECT i, d FROM t) SELECT * FROM c", "WITH c(z, w) AS (SELECT i, d FROM t) SELECT z, w, nope FROM c",
    "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r WHERE n < 3) SELECT n FROM r", "SELECT * FROM (VALUES (1, 'a'), (2.5, NULL)) AS v(x, y)",
    "SELECT (SELECT MAX(i) FROM t), t.* FROM t", "SELECT * FROM t WHERE i IN (SELECT u FROM t) AND EXISTS(SELECT 1)", "SELECT s.f.a.b, f.m['k'], t.f.a FROM t AS s, t", "SELECT STRUCT(i AS a, d) AS s, s.a FROM t",
    "SELECT COUNT(*) OVER (), SUM(i) FILTER(WHERE a) FROM t", "INSERT INTO t SELECT i FROM t", "UPDATE t SET i = 1 + 1 WHERE d > '2024-01-01'", "DELETE FROM t WHERE i = '1'", "CREATE TABLE z AS SELECT i + 1.5 FROM t",
    "SELECT * FROM t WHERE d = '2024-01-01' AND d < '2024-01-01 10:00:00' AND d + INTERVAL 1 DAY > 'x' AND i = '1'", "SELECT 1 / 2, i / u, i / 2, 2 / i, -2 / i, i / -(2) FROM t",
    "SELECT q.* FROM (SELECT * FROM t) AS q(c1, c2)", "SELECT * FROM t JOIN LATERAL (SELECT t.i + 1 AS j) AS l ON TRUE", "SELECT ARRAY(SELECT i FROM t), ARRAY_AGG(STRUCT(i)) FROM t",
]
# types every dialect parses: a schema type that does not parse raises another error in the port (optimizer/schema.rs)
FLAT = {"t": {"a": "boolean", "x": "text", "i": "int", "u": "bigint", "d": "date", "n": "int"}}


class TestTypingTables(unittest.TestCase, Differences):
    def test_coercion_table(self):
        def table(package):
            annotator = importlib.import_module(f"{package}.optimizer.annotate_types").TypeAnnotator
            return sorted((left.value, right.value) for left, right in annotator.BINARY_COERCIONS)

        self.assertEqual(table("ferrosql"), table("sqlglot"))

    def test_rules(self):
        # test_every_rule_in_every_dialect checks each class; here each distinct annotator runs over every type once
        ran = set()
        for dialect in DIALECTS:
            metadata = sqlglot.Dialect.get_or_raise(dialect).EXPRESSION_METADATA
            for cls, rule in metadata.items():
                name = cls.__name__
                annotator = rule.get("annotator")
                if annotator is None or behaviour(annotator) in ran or name not in rules(dialect):
                    continue
                ran.add(behaviour(annotator))
                seen = set()
                for i, spec in enumerate(TYPES + OTHERS):
                    for second, full in ((spec, True), ("INT", False), (TYPES[i % 7 + 3], True)):
                        case = (name, spec, second, full)
                        want = outcome(built, "sqlglot", dialect, *case)
                        # the same failure for every type says nothing more
                        if want[0] == "error" and want[1] in seen:
                            continue
                        seen.add(want[1] if want[0] == "error" else None)
                        self.check((dialect, *case), want, outcome(built, "ferrosql", dialect, *case))

    def test_every_rule_in_every_dialect(self):
        for dialect in DIALECTS:
            for cls in sqlglot.Dialect.get_or_raise(dialect).EXPRESSION_METADATA:
                # a rule that returns one type whatever the operand needs one operand
                for spec in ("INT", "VARCHAR")[: 1 if "returns" in sqlglot.Dialect.get_or_raise(dialect).EXPRESSION_METADATA[cls] else 2]:
                    case = (cls.__name__, spec, spec, True)
                    self.check((dialect, *case), outcome(built, "sqlglot", dialect, *case), outcome(built, "ferrosql", dialect, *case))

    def test_statements(self):
        def statement(package, sql, dialect):
            tree = importlib.import_module(package).parse_one(sql, read=dialect)
            return typed(package, tree, dialect, SCHEMA)

        for dialect in DIALECTS:
            for sql in STATEMENTS:
                self.check((sql, dialect), outcome(statement, "sqlglot", sql, dialect), outcome(statement, "ferrosql", sql, dialect))

        def query(package, sql, dialect, schema, qualified):
            tree = importlib.import_module(package).parse_one(sql, read=dialect)
            if qualified:
                tree = importlib.import_module(f"{package}.optimizer.qualify").qualify(tree, schema=schema, dialect=dialect, validate_qualify_columns=False)
            return typed(package, tree, dialect, schema)

        for dialect in DIALECTS:
            for sql in QUERIES:
                for qualified in (False, True):
                    for schema in (FLAT, None):
                        case = (sql, dialect, schema, qualified)
                        self.check(case, outcome(query, "sqlglot", *case), outcome(query, "ferrosql", *case))

        # versions change some answers
        for dialect in ("postgres, version=10", "duckdb, version=1.0", "duckdb, version=2.1"):
            for sql in ("SELECT EXTRACT(YEAR FROM d) FROM t", "SELECT APPROX_QUANTILE(CAST(x AS TIMESTAMP_S), 0.5) FROM t"):
                self.check((sql, dialect), outcome(statement, "sqlglot", sql, dialect), outcome(statement, "ferrosql", sql, dialect))


if __name__ == "__main__":
    unittest.main()
