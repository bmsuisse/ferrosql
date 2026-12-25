"""qualify, qualify_columns, qualify_tables and their helpers, against sqlglot: the SQL and the tree."""

import importlib
import unittest

from parity import Differences

PACKAGES = ("sqlglot", "ferrosql")

STRUCT = "STRUCT<a INT, b STRUCT<c INT, d TEXT>>"
SCHEMA = {
    "t": {"a": "INT", "b": "INT", "c": "TEXT", "s": STRUCT, "arr": "ARRAY<STRUCT<f INT, g INT>>"},
    "u": {"a": "INT", "d": "INT"},
    "v": {"k": "TEXT", "v": "INT", "w": "INT"},
    "x": {"x": "INT", "y": "INT"},
    "cased": {"Ab": "INT", "a_c": "INT", "a%d": "INT", "abc": "INT"},
}
ERRORS = ("OptimizeError", "SchemaError", "ParseError", "ValueError")

# (sql, dialect, qualify keyword arguments)
CASES = [
    # positions in ROLLUP, CUBE and GROUPING SETS
    *[(f"SELECT a, b, COUNT(*) FROM t GROUP BY {group}", dialect, {}) for dialect in ("", "bigquery") for group in (
        "ROLLUP (1, 2)", "CUBE (1, 2)", "GROUPING SETS ((1), (2), (1, 2), ())", "GROUPING SETS (1, (2))",
        "1, ROLLUP (2)", "ROLLUP (a, 2)", "ROLLUP (1, 1)", "ROLLUP (1, 3)", "ROLLUP (0)", "ROLLUP (9)",
        "ROLLUP ((1, 2))", "GROUPING SETS (((1)))", "1, 2", "ALL", "ROLLUP (1), CUBE (2)",
    )],
    ("SELECT a, a AS z, b FROM t GROUP BY ROLLUP (1, 2)", "", {}),
    ("SELECT a, 1 AS one FROM t GROUP BY ROLLUP (1, 2)", "", {}),
    ("SELECT *, b FROM u GROUP BY ROLLUP (1, 2)", "", {}),
    ("SELECT a FROM t GROUP BY ROLLUP (1)", "tsql", {}),
    # HAVING and grouped names
    *[(sql, dialect, {}) for dialect in ("", "bigquery", "mysql", "snowflake", "clickhouse") for sql in (
        "SELECT a AS b, SUM(c) AS a FROM t GROUP BY 1 HAVING a > 1",
        "SELECT a + 1 AS a, COUNT(*) AS n FROM t GROUP BY a HAVING a > 1 AND n > 1",
        "SELECT SUM(a) AS a FROM t GROUP BY b HAVING a > 1",
        "SELECT a AS x, COUNT(*) FROM t GROUP BY ROLLUP (x) HAVING x > 1",
    )],
    # an alias which names its own input
    ("SELECT (SELECT x + 1 AS x FROM u) FROM x", "", {}),
    ("SELECT (SELECT x + 1 AS x, x AS y FROM u) FROM x", "", {}),
    ("SELECT x + 1 AS x, x * 2 AS y FROM x", "snowflake", {}),
    ("SELECT x + 1 AS x, y + x AS y FROM x", "redshift", {}),
    ("SELECT y AS x, x AS y FROM x", "snowflake", {}),
    ("SELECT x + 1 AS x, x + 1 AS z FROM unknown", "snowflake", {}),
    ("SELECT a + 1 AS b, b + 1 AS a FROM t", "snowflake", {}),
    ("SELECT z + 1 AS y, y + 1 AS z FROM x", "snowflake", {}),
    ("SELECT x + x AS x, x + x AS y, y + y AS z FROM x", "snowflake", {"max_nodes": 10}),
    # positions
    *[(sql, dialect, {}) for dialect in ("", "bigquery") for sql in (
        "SELECT a, b FROM t ORDER BY 1, 2", "SELECT a AS a FROM t ORDER BY 2", "SELECT a FROM t GROUP BY 5",
        "SELECT * FROM unknown ORDER BY 1", "SELECT a, COUNT(*) FROM t GROUP BY 2",
        "SELECT a AS t FROM t GROUP BY 1", "SELECT a + 1 AS a, b FROM t GROUP BY 1, 2", "SELECT 1 AS x FROM t GROUP BY 1",
        "SELECT a FROM t UNION SELECT a FROM u ORDER BY 1", "SELECT DISTINCT ON (1) a, b FROM t ORDER BY 2",
        "(SELECT a FROM t) ORDER BY 1",
    )],
    # comprehensions
    ("SELECT [x.f FOR x IN arr] FROM t", "duckdb", {}),
    ("SELECT [x.f FOR x IN t.arr IF x.g > 0] FROM t", "duckdb", {}),
    ("SELECT [t.a FOR t IN arr] FROM t", "duckdb", {}),
    ("SELECT [t.zz FOR t IN arr] FROM t", "duckdb", {}),
    ("SELECT [y + i + a FOR y, i IN [1, 2]] FROM t", "duckdb", {}),
    ("SELECT [u.d.e FOR u IN arr] FROM t, u", "duckdb", {}),
    ("SELECT [x FOR x IN [1]] AS l, x FROM x", "duckdb", {}),
    # dotted paths and struct stars
    *[(sql, dialect, {}) for dialect in ("bigquery", "risingwave", "duckdb", "") for sql in (
        "SELECT s.* FROM t", "SELECT t.s.* FROM t", "SELECT t.s.b.* FROM t", "SELECT (t.s).* FROM t",
        "SELECT (t.s).b.* FROM t", "SELECT ((t.s)).* FROM t", "SELECT t.a.* FROM t", "SELECT t.s.zz.* FROM t",
        "SELECT t.s.* EXCEPT (a) FROM t", "SELECT t.s.* REPLACE (1 AS a) FROM t", "SELECT nope.s.* FROM t",
        "SELECT STRUCT(1 AS a).* FROM t", "SELECT q.* FROM (SELECT s AS q FROM t) AS z",
        "SELECT z.q.* FROM (SELECT s AS q FROM t) AS z", "SELECT t.s.b.c, s.a FROM t",
        "SELECT (SELECT t.s.b.c FROM u) FROM t", "SELECT (SELECT t.* FROM u) FROM t",
        "SELECT (SELECT s.* FROM u) FROM t", "SELECT (SELECT nope.* FROM u) FROM t",
        "SELECT (SELECT nope.* FROM unknown) FROM t", "SELECT (SELECT (SELECT nope.* FROM u) FROM unknown) FROM t",
        "SELECT (SELECT (SELECT t.* FROM u) FROM u) FROM t", "SELECT nope.* FROM unknown",
        "SELECT a FROM t WHERE EXISTS(SELECT t.* FROM u)",
    )],
    # positional columns
    *[(sql, "snowflake", kwargs) for kwargs in ({}, {"allow_partial_qualification": True}) for sql in (
        "SELECT $1, $2 FROM t", "SELECT t.$1 FROM t", "SELECT $9 FROM t", "SELECT $0 FROM t",
        "SELECT $1 FROM unknown", "SELECT v.$1 FROM unknown AS v(p, q)", "SELECT v.$3 FROM unknown AS v(p, q)",
        "SELECT $1 FROM (SELECT a AS p, b AS p FROM t)", "SELECT $1, $2 FROM (SELECT a, b + 1 FROM t)",
        "SELECT $1 FROM (SELECT 1 UNION SELECT 2)", "SELECT $1 FROM (VALUES (1, 2)) AS w(p, q)",
        "SELECT $1 FROM @stage", "SELECT $1 FROM t, u", "SELECT u.$1 FROM t",
        "SELECT $1 FROM v PIVOT (SUM(v) FOR k IN ('p')) AS piv", "SELECT $2 FROM (SELECT * FROM unknown)",
    )],
    # table names used as columns, pseudocolumns
    *[(sql, dialect, {}) for dialect in ("bigquery", "postgres", "redshift", "snowflake", "oracle", "mysql") for sql in (
        "SELECT t FROM t", "SELECT TO_JSON_STRING(t) FROM t", "SELECT u FROM t, u", "SELECT (SELECT t FROM u) FROM t",
        "SELECT ROWID, ROWNUM, LEVEL, SYSDATE FROM t", "SELECT LEVEL FROM t CONNECT BY PRIOR a = b",
        'SELECT "ROWID" FROM t', "SELECT zz FROM unknown", "SELECT _PARTITIONTIME, _TABLE_SUFFIX FROM t",
        "SELECT unknown FROM unknown", "SELECT * FROM t WHERE ROWNUM < 3",
    )],
    # joined USING and stars with modifiers
    *[(sql, dialect, {}) for dialect in ("", "snowflake", "bigquery", "mysql") for sql in (
        "SELECT * FROM t JOIN u USING (a)", "SELECT * FROM t FULL JOIN u USING (a)",
        "SELECT a, t.a FROM t RIGHT JOIN u USING (a) WHERE a > 1", "SELECT * FROM t NATURAL JOIN u",
        "SELECT * FROM t LEFT JOIN u USING (a) JOIN x ON x.x = a", "SELECT * FROM unknown JOIN u USING (a)",
        "SELECT * FROM u JOIN unknown USING (a)", "SELECT * FROM t JOIN u USING (zz)",
        "SELECT * EXCEPT (a) FROM t JOIN u USING (a)", "SELECT * REPLACE (b + 1 AS b) FROM t",
        "SELECT * RENAME (a AS z) FROM t", "SELECT t.* EXCEPT (a, t.b) FROM t", "SELECT * EXCEPT (u.a) FROM t, u",
        "SELECT * EXCLUDE (zz) FROM u", "SELECT t.* REPLACE (1 AS a), u.* RENAME (a AS y) FROM t, u",
        "SELECT * FROM (SELECT 1 AS p, 2 AS p)", "SELECT * FROM (SELECT * FROM unknown)",
    )],
    # ILIKE stars
    *[(sql, dialect, {}) for dialect in ("snowflake", "duckdb") for sql in (
        "SELECT * ILIKE 'a%' FROM cased", "SELECT * ILIKE 'A_C' FROM cased", "SELECT * ILIKE 'a\\\\_c' FROM cased",
        "SELECT * ILIKE 'a\\\\%d' FROM cased", "SELECT * ILIKE '%c' FROM cased", "SELECT * ILIKE '%' FROM cased",
        "SELECT * ILIKE 'nothing' FROM cased", "SELECT cased.* ILIKE '%b%' FROM cased", "SELECT * ILIKE 'a\\\\' FROM cased",
        "SELECT * ILIKE a FROM cased", "SELECT cased.* ILIKE a FROM cased", "SELECT * ILIKE '%' || 'a' FROM cased",
    )],
    # pivots
    *[(sql, dialect, {}) for dialect in ("", "bigquery", "snowflake", "spark") for sql in (
        "SELECT * FROM v PIVOT (SUM(v) FOR k IN ('p', 'q'))", "SELECT * FROM v PIVOT (SUM(v) FOR k IN ('p')) AS piv",
        "SELECT w, p FROM v PIVOT (SUM(v) FOR k IN ('p')) AS piv", "SELECT piv.* FROM v PIVOT (SUM(v) FOR k IN ('p')) AS piv",
        "SELECT * FROM v PIVOT (SUM(v) FOR k IN (ANY))", "SELECT * FROM v PIVOT (SUM(v) FOR k IN (SELECT 'p'))",
        "SELECT * FROM v PIVOT (SUM(v) FOR k IN (ANY)) AS piv(m, n)", "SELECT * FROM unknown PIVOT (SUM(v) FOR k IN ('p'))",
        "SELECT * FROM v UNPIVOT (val FOR name IN (v, w))", "SELECT name, val, k FROM v UNPIVOT (val FOR name IN (v, w)) AS un",
        "SELECT * FROM v PIVOT (SUM(v) FOR k IN ('p', 'q')) UNPIVOT (val FOR name IN (p, q))",
        "SELECT * FROM v UNPIVOT (val FOR name IN (v)) PIVOT (MAX(val) FOR name IN ('v')) AS z",
        "SELECT * FROM v, u PIVOT (SUM(d) FOR a IN (1, 2))", "SELECT x.* FROM x, v PIVOT (SUM(v) FOR k IN ('p'))",
        "SELECT p FROM v AS v1, v AS v2 PIVOT (SUM(v1.v) FOR v2.k IN ('p'))",
        "WITH c AS (SELECT k, v FROM v) SELECT * FROM c PIVOT (SUM(v) FOR k IN ('p'))",
        "SELECT v.p FROM v PIVOT (SUM(v) FOR k IN ('p'))",
    )],
    # errors, with and without the SQL to highlight
    *[(sql, "", kwargs) for sql in (
        "SELECT zz FROM t", "SELECT t.zz FROM t", "SELECT a FROM t, u", "SELECT nope.a FROM t",
        "SELECT zz FROM x",
    ) for kwargs in ({}, {"sql": True}, {"validate_qualify_columns": False}, {"allow_partial_qualification": True})],
    # outputs
    ("WITH c(p, q) AS (SELECT a, b + 1 FROM t) SELECT * FROM c", "", {}),
    ("WITH c(p) AS (SELECT a AS z, b FROM t) SELECT * FROM c", "", {}),
    ("SELECT * FROM (SELECT a, b FROM t) AS s(p)", "", {}),
    ("SELECT (SELECT 1), (SELECT a FROM u) FROM t", "", {}),
    ("SELECT TRANSFORM(a, b) USING 'cat' FROM t", "spark", {}),
    ("SELECT (a), t.s.a, \"A\", CURRENT_DATE, 1 + 1, COUNT(*) FROM t", "snowflake", {}),
    ("SELECT CURRENT_DATE, COUNT(*), EXPLODE(arr) AS (p, q) FROM t", "spark", {}),
    ("CREATE TABLE z AS SELECT a FROM t", "", {}),
    ("INSERT INTO z SELECT a FROM t", "", {}),
    ("UPDATE t SET a = 1", "", {}),
    ("DELETE FROM t WHERE a IN (SELECT a FROM u)", "", {}),
    # expand_stars and expand_alias_refs off
    ("SELECT * FROM t", "", {"expand_stars": False}),
    ("SELECT a AS z FROM t WHERE z > 1", "", {"expand_alias_refs": False}),
    # tables
    ("SELECT 1 FROM t, u", "", {"db": "d", "catalog": "c", "canonicalize_table_aliases": True}),
    ("SELECT * FROM (t JOIN u ON t.a = u.a) AS j", "", {}),
    ("SELECT * FROM (t AS p)", "", {}),
    ("SELECT * FROM ((SELECT 1 AS q))", "", {}),
    ("SELECT * FROM t, LATERAL (SELECT t.a) AS l", "postgres", {}),
    ("SELECT * FROM t, LATERAL FLATTEN(input => t.arr)", "snowflake", {}),
    ("SELECT * FROM t LATERAL VIEW EXPLODE(arr) e AS el", "spark", {}),
    ("SELECT * FROM t CROSS JOIN UNNEST(t.arr)", "bigquery", {}),
    ("SELECT * FROM t CROSS JOIN UNNEST(t.arr) AS e", "bigquery", {}),
    ("SELECT f, g FROM t, UNNEST(arr)", "bigquery", {}),
    ("SELECT * FROM UNNEST([STRUCT(1 AS f, 2 AS g)])", "bigquery", {}),
    ("SELECT * FROM GENERATE_SERIES(1, 2)", "postgres", {}),
    ("SELECT * FROM (VALUES (1)) PIVOT (SUM(1) FOR 1 IN (1))", "", {}),
    ("SELECT * FROM t PIVOT (SUM(a) FOR b IN (1)), u PIVOT (SUM(d) FOR a IN (1))", "", {}),
    ("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r WHERE n < 3) SELECT * FROM r", "", {}),
    ("WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r) SELECT * FROM r", "", {}),
    ("SELECT a FROM t UNION SELECT d FROM u", "", {}),
    ("SELECT a, b FROM t UNION BY NAME SELECT d, a FROM u", "duckdb", {}),
    ("SELECT * FROM (SELECT a, b FROM t UNION BY NAME SELECT d, a FROM u)", "duckdb", {}),
    ("SELECT * FROM (SELECT a FROM t LEFT UNION ALL BY NAME SELECT a, d FROM u)", "bigquery", {}),
    ("SELECT * FROM (SELECT a FROM t INNER UNION ALL BY NAME SELECT a, d FROM u)", "bigquery", {}),
    ("SELECT * FROM (SELECT a FROM t FULL OUTER UNION ALL BY NAME SELECT a, d FROM u)", "bigquery", {}),
]


def call(function):
    try:
        return "ok", function()
    except Exception as e:  # noqa: BLE001
        name = type(e).__name__
        return ("error", name, str(e)) if name in ERRORS else ("error", "other")


def run(package, rule, sql, dialect, kwargs):
    glot = importlib.import_module(package)
    module = importlib.import_module(f"{package}.optimizer.{rule}")
    kwargs = dict(kwargs)
    highlight = kwargs.pop("sql", False)

    def apply():
        tree = glot.parse_one(sql, dialect=dialect)
        if rule == "qualify":
            extra = {"sql": sql} if highlight else {}
            found = module.qualify(tree, dialect=dialect, schema=SCHEMA, **kwargs, **extra)
        elif rule == "qualify_columns":
            tree = importlib.import_module(f"{package}.optimizer.qualify_tables").qualify_tables(tree, dialect=dialect)
            found = module.qualify_columns(tree, SCHEMA, dialect=dialect, **kwargs)
        else:
            found = module.qualify_tables(tree, dialect=dialect, **kwargs)
        return found.sql(dialect=dialect), repr(found)

    return call(apply)


class TestQualify(Differences, unittest.TestCase):
    def compare(self, rule, cases):
        for sql, dialect, kwargs in cases:
            expected, got = (run(package, rule, sql, dialect, kwargs) for package in PACKAGES)
            self.check((sql, dialect, kwargs), expected, got)

    def test_qualify(self):
        self.compare("qualify", CASES)

    def test_qualify_columns(self):
        keys = {"expand_alias_refs", "expand_stars", "allow_partial_qualification", "max_nodes"}
        self.compare("qualify_columns", [case for case in CASES if set(case[2]) <= keys])

    def test_qualify_tables(self):
        options = ({}, {"db": "d"}, {"catalog": "c", "db": "d"}, {"canonicalize_table_aliases": True})
        self.compare("qualify_tables", [(sql, dialect, kwargs) for sql, dialect, _ in CASES[-30:] for kwargs in options])

    def test_helpers(self):
        for sql in ("SELECT a, b + 1, *, (SELECT 1) FROM t", "WITH c(p, q) AS (SELECT 1, 2 AS z) SELECT p FROM c",
                    "WITH c(p) AS (SELECT 1 UNION SELECT 2) SELECT 1", "VALUES (1)", "DROP TABLE t", "SELECT zz",
                    "SELECT t.zz FROM t", 'SELECT "A", `B` FROM t'):
            for dialect in ("", "snowflake"):
                for helper in ("qualify_outputs", "validate_qualify_columns", "pushdown_cte_alias_columns",
                               "quote_identifiers", "quote_unsafe"):
                    results = []
                    for package in PACKAGES:
                        glot = importlib.import_module(package)
                        columns = importlib.import_module(f"{package}.optimizer.qualify_columns")
                        scope = importlib.import_module(f"{package}.optimizer.scope")

                        def apply(helper=helper, sql=sql, dialect=dialect):
                            tree = glot.parse_one(sql)
                            if helper == "qualify_outputs":
                                columns.qualify_outputs(tree, dialect=dialect)
                            elif helper == "validate_qualify_columns":
                                columns.validate_qualify_columns(tree, sql=sql)
                            elif helper == "pushdown_cte_alias_columns":
                                columns.pushdown_cte_alias_columns(scope.build_scope(tree))
                            else:
                                columns.quote_identifiers(tree, dialect=dialect, identify=helper == "quote_identifiers")
                            return tree.sql(dialect=dialect), repr(tree)

                        results.append(call(apply))
                    self.check((helper, sql, dialect), *results)


if __name__ == "__main__":
    unittest.main()
