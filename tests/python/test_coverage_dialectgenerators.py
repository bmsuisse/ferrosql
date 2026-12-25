"""Dialect generators against sqlglot: foreign syntax transpiled, hand-built and typed trees."""

import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot
from sqlglot.errors import ErrorLevel

PACKAGES = ("sqlglot", "ferrosql")


def level_options(unsupported_level):
    return {"unsupported_level": getattr(ErrorLevel, unsupported_level)} if unsupported_level else {}


def transpile(package, sql, read, write, unsupported_level=None, **options):
    options.update(level_options(unsupported_level))
    return importlib.import_module(package).transpile(sql, read=read, write=write, **options)


def run_built(package, build, write, unsupported_level=None, **options):
    options.update(level_options(unsupported_level))
    exp = importlib.import_module(f"{package}.expressions")
    return build(exp).sql(write, **options)


def typed(package, sql, read, write, schema):
    annotate = importlib.import_module(f"{package}.optimizer.annotate_types").annotate_types
    tree = importlib.import_module(package).parse_one(sql, read=read)
    return annotate(tree, schema=schema, dialect=read).sql(write)


class Transpiled(unittest.TestCase, Differences):
    def compare(self, case, function, *args, **kwargs):
        self.check(case, outcome(function, "sqlglot", *args, **kwargs), outcome(function, "ferrosql", *args, **kwargs))

    def test_transpile(self):
        for read, write, queries in SQL:
            for sql in queries:
                for level in (None, "RAISE"):
                    self.compare((read, write, sql, level), transpile, sql, read, write, unsupported_level=level)

    def test_built(self):
        for write, builds in BUILT:
            for index, build in enumerate(builds):
                for level in (None, "RAISE"):
                    self.compare((write, index, level), run_built, build, write, unsupported_level=level)

    def test_starrocks_keeps_a_lone_primary_key(self):
        # sqlglot silently drops the key when the table has no properties
        def build(e):
            schema = e.Schema(this=e.to_table("t"), expressions=[e.PrimaryKey(expressions=[col(e)])])
            return e.Create(this=schema, kind="TABLE").sql("starrocks")

        self.assertNotIn("PRIMARY KEY", build(sqlglot.expressions))
        self.assertEqual(build(ferrosql.expressions), build(sqlglot.expressions) + " PRIMARY KEY (x)")

    def test_typed(self):
        for read, write, schema, queries in TYPED:
            for sql in queries:
                self.compare((read, write, sql), typed, sql, read, write, schema)


def typed_node(node):
    node.type = "int"
    return node


def typed_as(node, dtype):
    node.type = dtype
    return node


def col(exp, name="x"):
    return exp.column(name)


def num(exp, value):
    return exp.Literal.number(value)


def string(exp, value):
    return exp.Literal.string(value)


# (read, write, queries)
SQL = []
# (write, builders of hand-made trees)
BUILT = []
# (read, write, schema, queries)
TYPED = []


def sql(read, write, *queries):
    SQL.append((read, write, queries))


def built(write, *builds):
    BUILT.append((write, builds))


# tsql
sql("tsql", "tsql",
    "SELECT DATEPART(y)", "SELECT DATEPART(y, x)", "SELECT DATEPART(isowk, x)", "SELECT DATETRUNC(isowk, x)",
    "SELECT DATEDIFF(isowk, a, b)", "SELECT DATEADD(isowk, 1, b)",
    "SELECT * FROM t CROSS APPLY (SELECT 1) AS x", "SELECT * FROM t OUTER APPLY (SELECT 1) AS x",
    "CREATE OR ALTER VIEW a.b.c AS WITH t AS (SELECT 1 AS x) SELECT * FROM t",
    "CREATE TABLE IF NOT EXISTS #t (a INT)", "CREATE SCHEMA IF NOT EXISTS s", "CREATE SCHEMA IF NOT EXISTS [s s]",
    "SELECT * FROM t FOR SYSTEM_TIME ALL", "SELECT * FROM t FOR SYSTEM_TIME AS OF 'x'",
    "CREATE PROCEDURE p(@a INT) AS SELECT 1", "CREATE PROCEDURE p @a INT, @b INT AS SELECT 1")
sql("postgres", "tsql",
    "SELECT * FROM t, LATERAL (SELECT 1) AS x", "SELECT * FROM t LEFT JOIN LATERAL (SELECT 1) AS x ON TRUE",
    "SELECT * FROM (SELECT (SELECT 1), COUNT(*), 1 + 1, x.y.z, 'a', NULL, CAST(a AS INT), a.b FROM t) AS s",
    "WITH c AS (SELECT (SELECT 1), MAX(a), x.y.z.w, * FROM t) SELECT * FROM c",
    "SELECT * FROM (SELECT (SELECT 1), 2 UNION SELECT 3, 4) AS s",
    "SELECT * FROM (SELECT 1 UNION SELECT 2) AS s", "SELECT * FROM (SELECT * FROM t) AS s(a, b)",
    "WITH c(a) AS (SELECT 1) SELECT * FROM c", "SELECT * FROM ((SELECT 1)) AS s",
    "SELECT * FROM (SELECT (x).*, t.* FROM t) AS s", "SELECT * FROM (VALUES (1)) AS s", "SELECT * FROM (SELECT 1)",
    "CREATE INDEX IF NOT EXISTS i ON t (a)", "CREATE TABLE IF NOT EXISTS c.d.\"e\"\"f\" (a INT)",
    "CREATE TABLE IF NOT EXISTS t AS SELECT 1", "CREATE TABLE IF NOT EXISTS [a b].t LIKE u",
    "SELECT STRING_AGG(DISTINCT x, ',' ORDER BY y)")
sql("mysql", "tsql", "SELECT GROUP_CONCAT(DISTINCT x ORDER BY y SEPARATOR ';') FROM t", "SELECT SHA2(x)", "SELECT SHA2(x, 512)")
sql("bigquery", "tsql", "SELECT FORMAT_TIMESTAMP(f, x)", "SELECT FORMAT_DATE('%Q', x)", "SELECT FORMAT_DATE('', x)",
    "SELECT SPLIT_PART(x, '.', 1.5)", "SELECT DATE_DIFF(a, b, ISOWEEK)", "SELECT DATE_TRUNC(a, ISOWEEK)")
sql("snowflake", "tsql", "SELECT SPLIT_PART('a.b', '.', 1.5)", "SELECT SPLIT_PART('a.b', '.', '1')",
    "SELECT SPLIT_PART('a.b', '.', -1)", "SELECT SPLIT_PART('a.b', '.', 99999999999999999999)",
    "SELECT SPLIT_PART('a.b', '.', 1e3)",
    "SELECT SPLIT_PART('a.b', '.', 2.50)", "SELECT SPLIT_PART('a.b', '.', 3.0)", "SELECT SPLIT_PART('a.b', '.', 3.5e1)",
    "SELECT DATE_PART(isowk, x)", "SELECT x IS NOT TRUE, x IS NOT DISTINCT FROM y")
built("tsql",
    lambda e: e.TimeToStr(this=col(e)),
    lambda e: e.TimeToStr(this=col(e), format=col(e, "f")),
    lambda e: e.TimeToStr(this=col(e), format=string(e, "")),
    lambda e: e.SHA2(this=col(e)),
    lambda e: e.GroupConcat(),
    lambda e: e.GroupConcat(this=e.Distinct()),
    lambda e: e.GroupConcat(this=e.Distinct(expressions=[col(e)])),
    lambda e: e.Lateral(this=col(e)),
    lambda e: e.Extract(this=e.var("YEAR"), expression=col(e), date_part=True),
    lambda e: e.Extract(this=col(e), expression=col(e, "y"), date_part=True),
    lambda e: e.Extract(expression=col(e)),
    lambda e: e.Extract(this=e.var("DOY")),
    lambda e: e.Is(this=col(e), expression=e.true(), negate=True),
    lambda e: e.Is(this=col(e), expression=e.null(), negate=True),
    lambda e: e.Is(this=col(e), expression=col(e), negate=True),
    lambda e: e.Create(this=e.to_table("t"), kind="TABLE", exists=True),
    lambda e: e.Create(this=e.Schema(this=e.to_identifier("s")), kind="SCHEMA", exists=True),
    lambda e: e.Version(this="VERSION", kind="AS OF", expression=col(e)),
    lambda e: e.DPipe(),
    lambda e: e.DPipe(this=col(e)),
    lambda e: e.Coalesce(this=col(e), expressions=[num(e, 1)], is_null=False),
    lambda e: e.StoredProcedure(this=col(e, "p"), expressions=[col(e, "a")], wrapped=True),
    lambda e: e.SplitPart(this=string(e, "a.b"), delimiter=string(e, "."), part_index=string(e, "1")),
    lambda e: e.SplitPart(delimiter=string(e, "."), part_index=num(e, 1)),
)

# singlestore
sql("mysql", "singlestore",
    "SELECT a = 1 XOR b + 1 XOR c", "SELECT a XOR (b OR c)", "SELECT DAYOFMONTH(x), VAR_POP(x), INSTR(a, b)",
    "SELECT x = ALL (SELECT y FROM t)", "SELECT CURRENT_TIME(3), CURRENT_TIMESTAMP(6), CURRENT_TIME('x')",
    "ALTER TABLE t ALTER COLUMN c TYPE TEXT COLLATE x")
sql("bigquery", "singlestore",
    "SELECT UNIX_SECONDS(x), APPROX_COUNT_DISTINCT(x), CONTAINS_SUBSTR(a, b), JSON_EXTRACT_ARRAY(j, '$.a')",
    "SELECT CURRENT_DATE('Europe/Paris'), CURRENT_DATE('UTC'), CURRENT_TIMESTAMP('Europe/Paris'), CURRENT_TIME('UTC')",
    "SELECT JSON_VALUE(j, '$.a' RETURNING INT64)", "SELECT CAST(x AS ARRAY<INT64>)")
sql("snowflake", "singlestore", "SELECT CONTAINS(a, b), DAYOFMONTH(x), TIME_STR_TO_UNIX(x)")
sql("presto", "singlestore", "SELECT TO_UNIXTIME(x), APPROX_DISTINCT(x)", "SELECT TIME_STR_TO_UNIX(x), TIME_STR_TO_DATE(x)")
sql("postgres", "singlestore",
    "SELECT j #>> '{a,b}', j #> '{a,0}', j -> 'a', j ->> 0", "ALTER TABLE t RENAME COLUMN IF EXISTS a TO b",
    "ALTER TABLE t ALTER COLUMN c TYPE INT USING CAST(c AS INT)", "ALTER TABLE t ALTER COLUMN c DROP DEFAULT",
    "ALTER TABLE t ALTER COLUMN c TYPE TEXT COLLATE x", "ALTER TABLE t ALTER COLUMN c SET NOT NULL",
    "TRUNCATE TABLE t RESTART IDENTITY CASCADE", "TRUNCATE TABLE ONLY t")
sql("oracle", "singlestore",
    "SELECT STANDARD_HASH(x), STANDARD_HASH(x, 'SHA'), STANDARD_HASH(x, 'SHA1'), STANDARD_HASH(x, 'MD5')",
    "SELECT STANDARD_HASH(x, 'SHA256'), STANDARD_HASH(x, 'SHA512'), STANDARD_HASH(x, 'foo'), STANDARD_HASH(x, y)",
    "SELECT JSON_VALUE(j, '$.a' NULL ON ERROR)")
sql("singlestore", "singlestore",
    "SELECT PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY x) FROM t", "SELECT GROUP_CONCAT(x) WITHIN GROUP (ORDER BY y)",
    "SELECT CAST(x AS VECTOR(3, F32)), CAST(x AS VECTOR(3, FOO)), CAST(x AS DECIMAL(10, 2)), CAST(x AS VARBINARY)",
    "CREATE TABLE t (a INT, b AS a + 1 PERSISTED INT NOT NULL, c AS a PERSISTED AUTO)")
sql("tsql", "singlestore", "SELECT JSON_VALUE(j, '$.a'), STUFF(a, 1, 2, 'b')",
    "CREATE TABLE t (a INT, b AS a + 1, c AS a PERSISTED)", "SELECT a FROM t WHERE x > ALL (SELECT 1)")
built("singlestore",
    lambda e: e.TimeStrToDate(),
    lambda e: e.Stuff(this=col(e), expression=col(e, "y")),
    lambda e: e.IsAscii(),
    lambda e: e.JSONExtractScalar(this=col(e), expression=string(e, "a")),
    lambda e: e.JSONBExtractScalar(this=col(e), expression=string(e, "a")),
    lambda e: e.JSONExtractScalar(this=col(e), expression=string(e, "a"), json_type="STRING"),
    lambda e: e.DataType(this=e.DataType.Type.INT, kind="x", values=[num(e, 1)], nested=True),
    lambda e: e.DataType(this=e.DataType.Type.ARRAY, nested=True, expressions=[e.DataType.build("int")]),
    lambda e: e.DataType(this=e.DataType.Type.DECIMAL, expressions=[e.DataTypeParam(this=num(e, 10)), e.DataTypeParam(this=string(e, ""))]),
    lambda e: e.DataType(this=e.DataType.Type.DECIMAL, expressions=[e.DataTypeParam(this=num(e, 10))]),
    lambda e: e.WithinGroup(this=e.ArrayAgg(this=col(e)), expression=col(e)),
    lambda e: e.WithinGroup(this=col(e)),
    lambda e: e.WithinGroup(this=e.PercentileCont(this=num(e, 0.5)), expression=e.Order(expressions=[])),
    lambda e: e.CurrentDate(this=col(e)),
    lambda e: e.CurrentTime(this=col(e)),
    lambda e: e.CurrentTimestamp(this=num(e, 3), sysdate=True),
    lambda e: e.StandardHash(this=col(e), expression=col(e, "m")),
)

# sqlite
UNITS = ["DAY", "MONTH", "YEAR", "HOUR", "MINUTE", "SECOND", "MILLISECOND", "MICROSECOND", "NANOSECOND", "WEEK"]
sql("redshift", "sqlite", *(f"SELECT DATEDIFF({unit}, a, b)" for unit in UNITS))
sql("mysql", "sqlite", "SELECT BIT_AND(x), BIT_OR(x), BIT_XOR(x) FROM t", "SELECT EXTRACT(EPOCH FROM x), EXTRACT(microsecond FROM x)")
sql("snowflake", "sqlite", "SELECT * FROM t PIVOT(SUM(a) FOR b IN ('x'))", "SELECT * FROM t TABLESAMPLE (10)")
sql("sqlite", "sqlite",
    "CREATE TABLE t (a INTEGER AUTOINCREMENT, a TEXT, b INT, PRIMARY KEY (a))",
    "CREATE TABLE t (a INTEGER, PRIMARY KEY (a DESC))", "CREATE TABLE t (a INTEGER AUTOINCREMENT, PRIMARY KEY (a DESC))",
    "CREATE TABLE t (a INTEGER GENERATED BY DEFAULT AS IDENTITY, PRIMARY KEY (a ASC))",
    "CREATE TABLE t (a INTEGER, PRIMARY KEY (a COLLATE nocase))", "CREATE TABLE t (a INTEGER, b INT GENERATED ALWAYS AS (a + 1))",
    "SELECT x AT TIME ZONE 'utc', DATE(CURRENT_TIMESTAMP AT TIME ZONE 'UTC')")
sql("postgres", "sqlite",
    "SELECT DATE_PART('isodow', x), EXTRACT(quarter FROM CAST(x AS DATE)), DATE_PART('year', CAST(x AS DATE))",
    "SELECT x AT TIME ZONE 'Europe/Zurich'", "SELECT CAST(a AS DATE) + INTERVAL '1 DAY', CAST(a AS TIME) - INTERVAL '1 HOUR'",
    "SELECT CAST(a AS TIMESTAMP(6)) < CAST(b AS DATE)", "SELECT CAST(a AS TIMESTAMP(x)) = b, CAST(a AS TIMESTAMP(3)) > b")
built("sqlite",
    lambda e: e.DateAdd(expression=num(e, 1)),
    lambda e: e.Add(this=col(e)),
    lambda e: e.Create(kind="TABLE", this=e.Schema(this=e.to_table("t"), expressions=[e.PrimaryKey(expressions=[e.Ordered()])])),
    lambda e: e.ColumnDef(this=e.to_identifier("a"), kind=e.DataType.build("int"), constraints=[
        e.ColumnConstraint(kind=e.GeneratedAsIdentityColumnConstraint())]),
    lambda e: e.ComputedColumnConstraint(this=col(e), data_type=e.DataType.build("int")),
    lambda e: e.DateDiff(this=col(e), expression=col(e, "y"), unit=e.var("decade")),
)

# postgres
sql("bigquery", "postgres",
    "SELECT TO_HEX(x), TO_HEX(MD5(x)), LOWER(TO_HEX(SHA1(x)))", "SELECT UNNEST(GENERATE_DATE_ARRAY(a, b))",
    "SELECT x IN UNNEST(GENERATE_DATE_ARRAY(a, b)) FROM t", "SELECT * FROM UNNEST(GENERATE_DATE_ARRAY(a, b))",
    "SELECT DATE_DIFF(a, b, DECADE)", "SELECT PARSE_JSON(x), JSON_QUERY_ARRAY(x)")
sql("mysql", "postgres",
    "SELECT HEX(x), LOWER(HEX(x)), UPPER(HEX(MD5(x))), LOWER(HEX(MD5(x)))",
    "CREATE TABLE t (a SMALLINT AUTO_INCREMENT, b BIGINT AUTO_INCREMENT, c TEXT AUTO_INCREMENT, d INT AUTO_INCREMENT)",
    "SELECT INTERVAL x QUARTER, INTERVAL '2' QUARTER")
sql("postgres", "postgres",
    "CREATE TABLE t (a SMALLSERIAL, b BIGSERIAL, c SERIAL NOT NULL, d SERIAL GENERATED BY DEFAULT AS IDENTITY NOT NULL)",
    "SELECT * FROM JSON_ARRAY_ELEMENTS(x) AS y", "SELECT * FROM UNNEST(CAST(x AS JSON)) WITH ORDINALITY AS y(a, b)",
    "SELECT * FROM UNNEST(PARSE_JSON(x)) AS y")
sql("snowflake", "postgres",
    "SELECT REGEXP_REPLACE(a, b, c, 1, 0, x), REGEXP_REPLACE(a, b, c, 1, 1, 's'), REGEXP_REPLACE(a, b, c, 1, 0, 'cx')",
    "SELECT ARRAY_CONTAINS(x, a), DATEDIFF(decade, a, b), DAY(x)", "SELECT CAST(x AS ARRAY)")
for strategy in ("uppercase", "case_sensitive", "case_insensitive", "case_insensitive_uppercase", "case_insensitive_except_tables", "lowercase"):
    for write in ("postgres", "redshift"):
        sql("postgres", f"{write}, normalization_strategy={strategy}",
            'MERGE INTO Tbl AS Al USING s ON Al.a = s.a WHEN MATCHED THEN UPDATE SET Al.b = s.b, tbl.c = 1, "Al".d = 2',
            'MERGE INTO x.Tbl USING s ON Tbl.a = s.a WHEN NOT MATCHED THEN INSERT (Tbl.a) VALUES (s.a)')
    sql("exasol", f"exasol, normalization_strategy={strategy}",
        'SELECT a AS Foo, foo + 1 AS b, "Foo" FROM local.t WHERE FOO > 1', "SELECT a AS x, X AS y, y FROM t")
built("postgres",
    lambda e: e.ParseJSON(),
    lambda e: e.DateAdd(this=col(e)),
    lambda e: e.DateAdd(this=col(e), expression=e.Neg(this=num(e, 1)), unit=e.var("DAY")),
    lambda e: e.Day(),
    lambda e: e.Day(this=e.TsOrDsToDate()),
    lambda e: e.DateDiff(this=col(e)),
    lambda e: e.ColumnDef(this=e.to_identifier("a"), constraints=[e.ColumnConstraint(kind=e.AutoIncrementColumnConstraint())]),
    lambda e: e.UnixToTime(scale=num(e, 3)),
    lambda e: e.Round(decimals=num(e, 1)),
    lambda e: e.Left(this=col(e)),
    lambda e: e.Merge(this=e.to_table("t"), using=e.to_table("s"), on=col(e)),
    lambda e: e.Merge(this=e.to_table("t"), using=e.to_table("s"), on=col(e), whens=e.Whens(expressions=[e.When(matched=True)])),
    lambda e: e.Extract(expression=col(e), date_part=True),
    lambda e: e.Extract(this=col(e, "p"), expression=col(e), date_part=True),
    lambda e: e.ByteString(this="é€", is_bytes=True),
    lambda e: e.Hex(),
    lambda e: e.LowerHex(),
    lambda e: e.ArrayContains(this=col(e)),
    lambda e: e.RegexpReplace(this=col(e), expression=string(e, "a"), replacement=string(e, "b"), modifiers=col(e, "m")),
    lambda e: e.Interval(this=string(e, "2"), unit=e.var("QUARTER")),
    lambda e: e.Interval(this=string(e, "2")),
    lambda e: e.DataType(this=e.DataType.Type.ARRAY),
    lambda e: e.ArrayOverlaps(this=col(e)),
)

# redshift
sql("snowflake", "redshift",
    "SELECT ARRAY_CONTAINS(x, a), CONCAT_WS(',', a, b), HEX_ENCODE(x), SHA2(x), SHA2(x, 512), ARRAY_SIZE(x)",
    "SELECT OBJECT_TRANSFORM(o, 'a', 'b')", "SELECT ST_MAKEPOINT(a, b), ST_POINT(a, b)")
sql("bigquery", "redshift", "SELECT TO_HEX(x), ST_GEOGPOINT(a, b), ARRAY_LENGTH(x)", "SELECT EXPLODE(x)",
    "SELECT * FROM UNNEST(a, b)", "SELECT x IN UNNEST(y)", "SELECT UNNEST(x)", "SELECT * FROM UNNEST([1, 2]) AS t")
sql("spark", "redshift", "SELECT EXPLODE(x)", "SELECT POSEXPLODE(x) FROM t", "SELECT SHA2(x, 256), HEX(x)")
sql("redshift", "redshift",
    "SELECT OBJECT_TRANSFORM(o KEEP 'a', 'b' SET 'c', 1)", "SELECT OBJECT_TRANSFORM(o)", "SELECT ST_POINT(a, b, c)",
    "SELECT ST_MAKEPOINT(a, b, c, d)", "SELECT ARRAY_CONTAINS(a, b, TRUE), PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY x) FROM t",
    "SELECT APPROXIMATE PERCENTILE_DISC(0.5) WITHIN GROUP (ORDER BY x) FROM t", "SELECT HLL(x)")
built("redshift",
    lambda e: e.StPoint(this=col(e), expression=col(e, "y"), z=col(e, "z")),
    lambda e: e.StPoint(this=col(e), expression=col(e, "y"), m=col(e, "m")),
    lambda e: e.ApproxQuantile(this=col(e)),
    lambda e: e.Unnest(expressions=[]),
    lambda e: e.Unnest(expressions=[col(e), col(e, "y")]),
    lambda e: e.Unnest(expressions=[col(e)]),
    lambda e: e.ArraySize(this=col(e), expression=num(e, 1)),
    lambda e: e.Explode(this=col(e)),
    lambda e: e.ByteString(this="ab"),
)

# hive
sql("mysql", "hive", "SELECT DATE_ADD(x, INTERVAL '1.5' QUARTER), DATE_SUB(x, INTERVAL 1.5 WEEK), DATE_SUB(x, INTERVAL y QUARTER)",
    "SELECT DATE_SUB(x, INTERVAL 'a' DAY)", "SELECT DATE_SUB(x, INTERVAL ' -3 ' DAY), DATE_SUB(x, INTERVAL 0.5 DAY)",
    "SELECT MIN(x), LEAST(x, y)", "SELECT x + INTERVAL y HOUR, DATE_ADD(x, INTERVAL NULL MINUTE)")
sql("hive", "hive", "SELECT t.* IS NULL, * IS NOT NULL, a IS NULL FROM t", "CREATE TABLE t (a INT, PRIMARY KEY (a ASC))",
    "CREATE TABLE t (a STRUCT<b INT, c: STRING>)", "ALTER TABLE t CHANGE COLUMN a a INT", "SELECT CAST(x AS FLOAT(53)), CAST(x AS FLOAT(2))")
sql("presto", "hive", "SELECT FROM_UNIXTIME(x), TRUNCATE(x), TRUNCATE(x, 2)", "ALTER TABLE t ALTER COLUMN IF EXISTS a SET DATA TYPE INT")
sql("postgres", "hive", "ALTER TABLE t ALTER COLUMN IF EXISTS a TYPE INT", "ALTER TABLE t ALTER COLUMN a DROP DEFAULT",
    "SELECT FIRST_VALUE(x) IGNORE NULLS OVER (), ARRAY_AGG(x) IGNORE NULLS, TRUNC(x, 1)")
sql("bigquery", "hive", "SELECT DATE_ADD(x, INTERVAL 1 MONTH), SAFE_CAST(x AS STRUCT<a INT64>)")
for unit in ("HOUR", "DAY"):
    built("hive",
        lambda e, unit=unit: e.DateAdd(expression=num(e, 1), unit=e.var(unit)),
        lambda e, unit=unit: e.DateAdd(this=col(e), unit=e.var(unit)),
        lambda e, unit=unit: e.DateSub(this=col(e), expression=e.Neg(this=num(e, 1)), unit=e.var(unit)),
        lambda e, unit=unit: e.DateAdd(this=col(e), expression=e.null(), unit=e.var(unit)),
    )
built("hive",
    lambda e: e.TsOrDsAdd(this=col(e), expression=num(e, 1)),
    lambda e: e.UnixToTime(this=col(e), scale=num(e, 0)),
    lambda e: e.UnixToTime(this=col(e), scale=num(e, 3)),
    lambda e: e.DataType(this=e.DataType.Type.STRUCT, nested=True, expressions=[e.ColumnDef(this=e.to_identifier("a"))]),
    lambda e: e.DataType(this=e.DataType.Type.FLOAT, expressions=[e.DataTypeParam(this=e.var("x"))]),
    lambda e: e.Trunc(),
    lambda e: e.PartitionByTruncate(this=col(e), expression=num(e, 1)),
    lambda e: e.IgnoreNulls(this=e.First(this=col(e))),
    lambda e: e.IgnoreNulls(),
    lambda e: e.If(this=col(e)),
)

# presto
sql("mysql", "presto", "SELECT DATE_SUB(x, INTERVAL 1 DAY), DATE_SUB(x, INTERVAL y DAY)", "DELETE a, b FROM a JOIN b ON 1",
    "DELETE a FROM a AS x WHERE x.y = 1", "SELECT INTERVAL '1' WEEK, INTERVAL y WEEK, SHA2(x), SHA2(x, 224), SHA2(x, 512)")
sql("snowflake", "presto", "SELECT j:x[0].y, j:a.b, GET_PATH(j, 'a[*]'), GREATEST_IGNORE_NULLS(a, b), LEAST_IGNORE_NULLS(a, b)",
    "SELECT EXTRACT(epoch_microsecond FROM x), EXTRACT(epoch_nanosecond FROM x), EXTRACT(epoch_millisecond FROM x)",
    "SELECT DATE_PART(epoch_microsecond, x), DATE_PART(epoch_nanosecond, x)", "SELECT DATEDIFF(week, a, b), DATEDIFF(month, a, b)")
sql("bigquery", "presto", "SELECT GREATEST(a, b), LEAST(a, b), DATE_DIFF(a, b, WEEK(SUNDAY)), DATE_DIFF(a, b, WEEK(MONDAY))",
    "SELECT DATE_TRUNC(a, MONTH), DATE_DIFF(a, b, ISOWEEK)", "SELECT * FROM t PIVOT(SUM(a) FOR b IN ('x'))")
sql("spark", "presto", "SELECT * FROM t LATERAL VIEW EXPLODE(x) u AS v", "SELECT * FROM t LATERAL VIEW INLINE(x) u AS a, b")
TYPED.append(("spark", "presto", {"t": {"x": "array<struct<a int, b int>>", "y": "struct<c int>"}}, [
    "SELECT u.v, t.u.v, v.a FROM t LATERAL VIEW EXPLODE(x) u AS v",
    "SELECT db.u.a, u.b, x, y.c FROM db.t LATERAL VIEW EXPLODE(x) u AS a",
    "SELECT a, b FROM t LATERAL VIEW EXPLODE(x) u AS a, b", "SELECT v.a FROM t LATERAL VIEW POSEXPLODE(x) u AS p, v",
    "SELECT u.a.b, `c`.u.a, (SELECT u.a FROM t) FROM t LATERAL VIEW EXPLODE(x) c AS u",
]))
built("presto",
    lambda e: e.Initcap(this=col(e), expression=col(e, "d")),
    lambda e: e.DateDiff(this=col(e)),
    lambda e: e.DateDiff(this=col(e), expression=col(e, "y"), date_part_boundary=True, unit=e.var("MONTH")),
    lambda e: e.DateDiff(this=col(e), expression=col(e, "y"), date_part_boundary=True, unit=e.WeekStart(this=e.var("FRIDAY"))),
    lambda e: e.DateDiff(this=col(e), expression=col(e, "y"), date_part_boundary=True, unit=e.WeekStart(this=e.var("x"))),
    lambda e: e.Greatest(this=col(e), ignore_nulls=True),
    lambda e: e.Greatest(expressions=[col(e)], ignore_nulls=True),
    lambda e: e.SHA2(this=col(e), length=string(e, "")),
    lambda e: e.Delete(),
    lambda e: e.Schema(expressions=[col(e)]),
)

# exasol
sql("mysql", "exasol", "SHOW TABLES", "SHOW DATABASES", "SHOW TABLES FROM s", "SHOW COLUMNS FROM t", "SHOW GRANTS",
    "SELECT a REGEXP b, a REGEXP 'x'", "SELECT SUBSTRING_INDEX(a, ',', 0), SUBSTRING_INDEX(a, ',', -2), SUBSTRING_INDEX(a, b, c)",
    "SELECT SUBSTRING_INDEX(a, ',', 2), SUBSTRING_INDEX(a, ',', -1)", "SELECT DATE_TRUNC('month', x)")
sql("snowflake", "exasol", "SELECT DATE_TRUNC(millennium, x), DATEADD(nanosecond, 1, x), DATEDIFF(nanosecond, a, b)",
    "SELECT DATEADD(quarter, 1, x), DATEDIFF(quarter, a, b)", "SELECT TO_TIMESTAMP('2020-01-01'), CURRENT_USER()")
sql("bigquery", "exasol", "SELECT DATETIME_TRUNC(x, MONTH), CAST('2020-01-01' AS TIMESTAMP)", "SELECT TIMESTAMP('2020-01-01 10:00:00')")
sql("exasol", "exasol",
    "SELECT a + 1 AS x, x + 2 AS y, t.x, y FROM t WHERE x > 1", "SELECT a AS x, x FROM local.t", "SELECT a AS x, x + 1 AS x, x FROM t",
    "SELECT * , 1 AS a FROM s.t", "SELECT *, a FROM t, u AS v", "SELECT * FROM (SELECT 1)", "SELECT *, b FROM \"a b\"", "SELECT *, b FROM (SELECT 1) AS \"1x\"")
built("exasol",
    lambda e: e.ConvertTimezone(),
    lambda e: e.DateTrunc(this=col(e)),
    lambda e: e.SubstringIndex(this=col(e), count=num(e, 1)),
    lambda e: e.SubstringIndex(this=col(e), delimiter=string(e, ",")),
    lambda e: e.RegexpLike(this=col(e)),
    lambda e: e.Show(this="x"),
)
sql("presto", "exasol", "SELECT CAST(x AS TIMESTAMP), DATE_TRUNC('week', x)")

# doris
sql("hive", "doris", "SELECT ADD_MONTHS(a, 1), COLLECT_SET(a), PERCENTILE(a, 0.5), a RLIKE b, FROM_UNIXTIME(x), UNIX_TIMESTAMP(x)")
sql("snowflake", "doris", "SELECT MAX_BY(a, b), MIN_BY(a, b), ARRAY_TO_STRING(a, ','), VECTOR_L2_DISTANCE(a, b), SPLIT(a, ',')",
    "SELECT CURRENT_TIMESTAMP(), TO_DATE(x), DATEADD(day, 1, x), OBJECT_CONSTRUCT(a, 1, 'b', 2)")
sql("bigquery", "doris", "SELECT REGEXP_CONTAINS(a, b), SPLIT(a), TIMESTAMP(x), ARRAY_TO_STRING(a, ',')",
    "SELECT STRUCT(1 AS a, 2), CURRENT_TIMESTAMP(), TIME_TO_UNIX(x)")
sql("presto", "doris", "SELECT TIME_STR_TO_DATE(x), TO_UNIXTIME(x), FROM_UNIXTIME(x), TS_OR_DS_ADD(x, 1, 'day'), APPROX_DISTINCT(x)",
    "SELECT MIN_BY(a, b), STRING_TO_ARRAY(a, ','), EUCLIDEAN_DISTANCE(a, b)", "SELECT ARRAY_UNIQUE_AGG(x), CAST(x AS TIMESTAMP)")
sql("doris", "doris",
    "SELECT SUM(a) FILTER(WHERE b), COUNT(DISTINCT a) FILTER(WHERE b), ARRAY_AGG((a)) FILTER(WHERE b) FROM t",
    "CREATE TABLE t (a INT) PARTITION BY RANGE (a) (FROM (1) TO (10) INTERVAL 1 YEAR)",
    "CREATE TABLE t (a INT) PARTITION BY RANGE (a) (PARTITION p VALUES LESS THAN (1), PARTITION q VALUES [('1'), ('2')))",
    "CREATE TABLE t (a INT) PARTITION BY (a)", "ALTER TABLE t MODIFY COMMENT 'x'", "COMMENT ON TABLE t IS 'x'",
    "COMMENT ON TABLE t IS NULL", "COMMENT ON VIEW t IS 'x'", "COMMENT ON COLUMN t.a IS 'x'")
built("doris",
    lambda e: e.CommentColumnConstraint(this=col(e)),
    lambda e: e.CommentColumnConstraint(),
    lambda e: e.Filter(expression=e.Where(this=col(e))),
    lambda e: e.PartitionByRangeProperty(partition_expressions=[col(e)]),
    lambda e: e.PartitionByRangeProperty(partition_expressions=[col(e)], create_expressions=[e.PartitionByRangeProperty()]),
    lambda e: e.PartitionByListProperty(partition_expressions=[col(e)]),
    lambda e: e.Comment(this=col(e), kind="DATABASE", expression=string(e, "x")),
    lambda e: e.Comment(this=col(e), kind="TABLE"),
    lambda e: e.PartitionRange(this=col(e), expressions=[col(e)]),
)

# bigquery
sql("snowflake", "bigquery", "SELECT TRY_TO_GEOGRAPHY(x), ST_GEOGFROMGEOJSON(x)", "SELECT DATE_PART(week(sunday), x)")
sql("bigquery", "bigquery", "SELECT ST_GEOGFROMGEOJSON(x), ST_GEOGFROMGEOJSON(x, make_valid => TRUE), ST_GEOGFROMGEOJSON(x, TRUE)",
    "SELECT * FROM t FOR SYSTEM_TIME AS OF x", "SELECT * FROM t CLUSTER BY a", "SELECT REGEXP_EXTRACT(a, 'b')")
sql("mysql", "bigquery", "SELECT x LIKE 'a' ESCAPE '!'", "SELECT NOT a IN (SELECT b FROM t)")
sql("hive", "bigquery", "SELECT * FROM t CLUSTER BY a", "SELECT CAST(x AS TIMESTAMP)")
for offset in (0, 1, 2, -1, False, True, "x"):
    built("bigquery", lambda e, offset=offset: e.Bracket(this=col(e), expressions=[num(e, 1)], offset=offset))
built("bigquery",
    lambda e: e.StGeogFromGeoJson(this=col(e), make_valid=e.false()),
    lambda e: e.Bracket(this=col(e), expressions=[num(e, 1)], safe=True),
    lambda e: e.DateTrunc(this=col(e)),
    lambda e: e.Version(this="TIMESTAMP", kind="AS OF", expression=col(e)),
    lambda e: e.Cluster(this=col(e), expressions=[col(e)]),
    lambda e: e.Escape(this=col(e), expression=string(e, "!")),
    lambda e: e.DatetimeAdd(this=string(e, "2020-01-01"), expression=num(e, 1), unit=e.var("DAY")),
)

# clickhouse
sql("postgres", "clickhouse", "SELECT LENGTH(x), CHAR_LENGTH(x), OCTET_LENGTH(x)", "SELECT * FROM t PIVOT(SUM(a) FOR b IN ('x'))")
sql("presto", "clickhouse", "SELECT FROM_UNIXTIME(x)", "SELECT TIME_STR_TO_TIME(x), CAST(MAP(ARRAY['a'], ARRAY[1]) AS JSON)")
sql("snowflake", "clickhouse", "SELECT TO_TIMESTAMP(x, 0), TO_TIMESTAMP(x, 3), TO_TIMESTAMP(x, 6), TO_TIMESTAMP(x, 9), TO_TIMESTAMP(x, 5)",
    "SELECT LENGTH(x), REGEXP_SUBSTR(a, b, 1, 1, 'e')")
sql("clickhouse", "clickhouse", "SELECT * FROM t SETTINGS additional_table_filters = map('a', 'b')",
    "SELECT * FROM t SETTINGS x = mapFromArrays(a, b)", "SELECT match(a, b), JSONExtract(x, 'a', 'String')",
    "SELECT a FROM t WHERE NOT ((x IN (1)))", "SELECT extractAll(a, b)")
for text in ("2020-01-01 10:11:12.1+01:00", "2020-01-01 10:11:12.123-01:00", " 2020-01-01T10:11:12Z ", "2020-01-01", "20200101",
             "20200101T101112", "2020-W01-1", "2020W011", "2020-W01", "nonsense", "2020-13-01", "2020-01-01 10", "2020-01-01 10:11:12+0130",
             "2020-01-01 1.5", "1.2.3", "", "2020-01-01x10:11"):
    built("clickhouse", lambda e, text=text: e.TimeStrToTime(this=string(e, text), zone=string(e, "UTC")))
for scale in (0, 3, 6, 9, 5):
    built("clickhouse", lambda e, scale=scale: e.UnixToTime(this=col(e), scale=num(e, scale)))
built("clickhouse",
    lambda e: e.UnixToTime(this=col(e)),
    lambda e: e.UnixToTime(this=col(e), scale=col(e, "s")),
    lambda e: e.TimeStrToTime(this=col(e), zone=string(e, "UTC")),
    lambda e: e.RegexpLike(this=col(e), expression=col(e, "y"), flag=col(e, "f")),
)

# snowflake
sql("postgres", "snowflake", "SELECT LOCALTIMESTAMP, LOCALTIMESTAMP(3), x::TIMESTAMPTZ", "SELECT EXTRACT(epoch FROM x)")
sql("presto", "snowflake", "SELECT TO_UNIXTIME(x), SHA256(x), SHA512(x)")
sql("mysql", "snowflake", "SELECT SHA2(x), UNIX_TIMESTAMP(x), DATE_SUB(x, INTERVAL y DAY), DATE_SUB(x, INTERVAL (1 + 1) DAY)")
sql("bigquery", "snowflake",
    "SELECT STRUCT(t.*) FROM t", "SELECT REGEXP_CONTAINS(a, r'(?i)x')", "SELECT CAST(x AS STRING FORMAT 'YYYY')",
    "SELECT DATE_SUB(x, INTERVAL NULL DAY), DATE_SUB(x, INTERVAL '1' DAY)", "SELECT SPLIT(a)",
    "SELECT PARSE_TIMESTAMP('%Y', x), TIMESTAMP_SECONDS(x), UNIX_SECONDS(x), GENERATE_ARRAY(1, 2 + 1)",
    "SELECT TIMESTAMP_DIFF(a, b, MILLISECOND), DATETIME_ADD(x, INTERVAL 1 DAY)", "SELECT PARSE_DATETIME('%Y', x)",
    "SELECT CAST(x AS DATETIME FORMAT 'YYYY' AT TIME ZONE 'UTC'), CAST(x AS TIMESTAMP FORMAT 'YYYY')")
sql("spark", "snowflake", "SELECT SPLIT_PART(a, b, c), RLIKE(a, b), TRY_CAST(x AS TIMESTAMP)")
built("snowflake",
    lambda e: e.SHA2(this=col(e)),
    lambda e: e.DateSub(this=col(e), unit=e.var("DAY")),
    lambda e: e.DateSub(this=col(e), expression=num(e, 1)),
    lambda e: e.GenerateSeries(),
    lambda e: e.SplitPart(this=col(e)),
    lambda e: e.SplitPart(this=col(e), delimiter=string(e, ",")),
    lambda e: e.SplitPart(this=col(e), part_index=num(e, 1)),
    lambda e: e.TimeToUnix(this=col(e)),
    lambda e: e.RegexpLike(this=col(e), expression=col(e, "y"), flag=string(e, "c"), full_match=False),
    lambda e: e.ToChar(this=col(e)),
    lambda e: e.Localtimestamp(),
    lambda e: e.Localtimestamp(this=num(e, 3)),
    lambda e: e.RowAccessProperty(this=col(e), expressions=[col(e, "y")]),
)

# snowflake/unnest
sql("bigquery", "snowflake",
    "SELECT * FROM UNNEST(GENERATE_DATE_ARRAY(a, b))", "SELECT * FROM UNNEST(GENERATE_DATE_ARRAY(a, b, INTERVAL 2 DAY))",
    "SELECT d FROM t CROSS JOIN UNNEST(GENERATE_DATE_ARRAY(a, b)) AS d WHERE d > x",
    "SELECT x.* FROM UNNEST([STRUCT(1 AS a, 2 AS b)]) AS x", "SELECT a, b FROM UNNEST([STRUCT(1 AS a)]) AS s WITH OFFSET AS a",
    "SELECT y, x.z FROM t, UNNEST(t.a) AS x", "SELECT col.f FROM t, UNNEST(t.a) AS col", "SELECT (SELECT u FROM UNNEST(a) AS u) FROM t",
    "SELECT * FROM t, UNNEST([1]), UNNEST([2]) AS y", "SELECT q FROM UNNEST([1]) WITH OFFSET AS o", "SELECT GENERATE_DATE_ARRAY(a, b)",
    "UPDATE t SET a = 1 FROM s CROSS JOIN UNNEST(GENERATE_DATE_ARRAY(a, b)) AS d WHERE TRUE")


def date_series(e, **args):
    args = {"start": col(e, "a"), "end": col(e, "b"), "step": e.Interval(this=string(e, "1"), unit=e.var("DAY")), **args}
    return e.GenerateDateArray(**{key: value for key, value in args.items() if value is not None})


def from_unnest(e, *arrays, **args):
    return e.select("*").from_(e.Unnest(expressions=list(arrays), **args))


built("snowflake",
    lambda e: e.select("*").from_(e.Unnest(expressions=[date_series(e, start=None)])),
    lambda e: from_unnest(e, date_series(e, end=None)),
    lambda e: from_unnest(e, date_series(e, step=None)),
    lambda e: from_unnest(e, date_series(e, step=col(e, "s"))),
    lambda e: from_unnest(e, date_series(e, step=e.Interval(this=string(e, "1")))),
    lambda e: from_unnest(e, date_series(e), date_series(e)),
    lambda e: e.select("*").join(e.Join(this=e.Unnest(expressions=[date_series(e)]))),
    lambda e: e.Update(this=e.to_table("t"), expressions=[e.select("x").join(e.Join(this=e.Unnest(expressions=[date_series(e)])))]),
    lambda e: e.Unnest(expressions=[e.Kwarg(this=e.var("INPUT"), expression=col(e))]),
    lambda e: e.Unnest(expressions=[col(e)], alias=e.TableAlias(columns=[e.to_identifier("v")])),
    lambda e: from_unnest(e, col(e), alias=e.TableAlias(this=col(e))),
    lambda e: from_unnest(e, col(e), alias=e.TableAlias(this=string(e, "s"))),
)

# drill
sql("mysql", "drill", "SELECT CURRENT_TIMESTAMP(), DATE_SUB(x, INTERVAL 1 DAY), DATE_ADD(x, INTERVAL y DAY), x LIKE 'a'",
    "SELECT TS_OR_DI_TO_DI(x)")
sql("hive", "drill", "CREATE TABLE t (a INT) PARTITIONED BY (b INT)", "SELECT x = ALL (SELECT 1)")
sql("postgres", "drill", "SELECT E'a'", "SELECT x LIKE ANY(ARRAY['a'])", "SELECT x ILIKE ANY(y) ESCAPE '!'", "SELECT x ILIKE ALL (y)")
built("drill",
    lambda e: e.ByteString(this="ab"),
    lambda e: e.ByteString(this="ab", is_bytes=True),
    lambda e: e.ByteString(this="é", is_bytes=True),
    lambda e: e.ByteString(this="é€", is_bytes=True),
    lambda e: e.CurrentTimestamp(),
    lambda e: e.PartitionedByProperty(this=e.Schema(expressions=[col(e)])),
    lambda e: e.TsOrDiToDi(this=col(e)),
    lambda e: e.DateSub(this=col(e), expression=num(e, 1), unit=e.var("DAY")),
    lambda e: e.Like(this=col(e), expression=e.Any()),
)

# starrocks
sql("snowflake", "starrocks", "SELECT MAX_BY(a, b), MIN_BY(a, b), ARRAY_AGG(a), ARRAY_TO_STRING(a, ','), ARRAY_FLATTEN(a), a REGEXP b",
    "SELECT ARRAY_CONTAINS_ALL(a, b), TO_DATE(x), TO_TIMESTAMP(x, 0)", "SELECT FILTER(a, x -> x)")
sql("presto", "starrocks", "SELECT CONTAINS(a, b), TIME_STR_TO_DATE(x), FROM_UNIXTIME(x), MAP(ARRAY['a'], ARRAY[1]), ARBITRARY(x)",
    "SELECT ARRAY_JOIN(a, ','), ARRAY_FILTER(a, x -> x), FLATTEN(a), REGEXP_LIKE(a, b), ARRAY_AGG(x), MAX_BY(a, b), MIN_BY(a, b)")
sql("postgres", "starrocks", "SELECT FIRST_VALUE(x) IGNORE NULLS OVER (), SUM(x) IGNORE NULLS, a <@ b, a @> b",
    "SELECT MAP(ARRAY['a'], ARRAY[1]), STRUCT(1)", "DELETE FROM t WHERE a BETWEEN 1 AND 2", "DELETE FROM t")
sql("starrocks", "starrocks", "CREATE TABLE t (a INT) PARTITION BY a", "CREATE TABLE t (a INT) PARTITION BY (a, b)",
    "CREATE TABLE t (a INT) PARTITION BY RANGE (a) (START ('1') END ('2') EVERY (INTERVAL 1 DAY))",
    "CREATE TABLE t (a INT) CLUSTER BY a", "SELECT MAP {'a': 1}", "CREATE MATERIALIZED VIEW v PARTITION BY a AS SELECT 1")
sql("databricks", "starrocks", "CREATE TABLE t (a INT) CLUSTER BY a", "CREATE TABLE t (a INT) CLUSTER BY (a, b)")
built("starrocks",
    lambda e: e.ArrayContainsAll(this=col(e), expression=col(e, "y")),
    lambda e: e.Cluster(this=col(e), expressions=[col(e)]),
    lambda e: e.PartitionedByProperty(this=col(e)),
    lambda e: e.Delete(this=e.to_table("t")),
    lambda e: e.Delete(this=e.to_table("t"), where=e.Where(this=e.Between(this=col(e)))),
    lambda e: e.Delete(this=e.to_table("t"), where=e.Where(this=e.Between(this=col(e), low=num(e, 1)))),
    lambda e: e.ToMap(this=col(e)),
    lambda e: e.ToMap(this=e.Struct(expressions=[])),
    lambda e: e.Create(this=e.to_table("t"), kind="TABLE", properties=e.Properties(expressions=[]), expression=e.select("1")),
)

# mysql
sql("snowflake", "mysql", "SELECT * FROM t PIVOT(SUM(a) FOR b IN ('x'))", "SELECT * FROM t TABLESAMPLE (1)")
sql("postgres", "mysql", "ALTER TABLE t ALTER COLUMN IF EXISTS a TYPE INT", "SELECT INTERVAL '1 week 2 days 3 hrs 4 mins 5 secs'",
    "SELECT x + INTERVAL '2 weeks', INTERVAL '1 foo', INTERVAL '  ', INTERVAL '1 day 2', INTERVAL '1.5 hour -2 seconds 1 decades'",
    "SELECT INTERVAL '1 hour' + INTERVAL '2 minutes 1 microseconds'", "SELECT EXTRACT(epoch FROM x), EXTRACT(dow FROM x)",
    "CREATE TABLE t (a INT GENERATED ALWAYS AS (1) STORED, b INT GENERATED ALWAYS AS (a) VIRTUAL)")
built("mysql",
    lambda e: e.Interval(this=string(e, "1 day 2 weeks")),
    lambda e: e.Interval(this=string(e, "")),
    lambda e: e.ComputedColumnConstraint(),
    lambda e: e.ComputedColumnConstraint(this=col(e), persisted=True),
    lambda e: e.Extract(this=e.var("EPOCH")),
    lambda e: e.Cast(this=col(e), to=e.DataType(this=e.DataType.Type.ENUM)),
    lambda e: e.TryCast(this=col(e), to=e.DataType.build("varchar")),
    lambda e: e.StrToDate(this=col(e)),
)

# spark
sql("hive", "spark", "ALTER TABLE t ADD COLUMNS (a INT)", "SELECT CAST(x AS TIMESTAMP)")
sql("databricks", "spark", "SELECT IF x THEN 1 END", "IF x > 1 SELECT 1", "SELECT LISTAGG(a) WITHIN GROUP (ORDER BY a)",
    "SELECT * FROM read_parquet('a', 'b')", "SELECT * FROM read_parquet('a')")
sql("duckdb", "spark", "SELECT * FROM READ_PARQUET(['a', 'b'])", "SELECT * FROM READ_PARQUET(x, hive_partitioning => 1)",
    "SELECT STRING_AGG(a, ',' ORDER BY b NULLS FIRST)")
built("spark",
    lambda e: e.PartitionedByProperty(this=col(e)),
    lambda e: e.PartitionedByProperty(this=e.Schema()),
    lambda e: e.PartitionedByProperty(this=e.Schema(expressions=[string(e, "a"), col(e), e.PropertyEQ(this=col(e))])),
    lambda e: e.ReadParquet(expressions=[col(e), col(e)]),
    lambda e: e.ReadParquet(),
    lambda e: e.IfBlock(this=col(e)),
    lambda e: e.IfBlock(this=col(e), true=e.Drop(this=e.to_table("t"), kind="TABLE")),
    lambda e: e.IfBlock(this=e.Not(this=e.Is(this=e.Anonymous(this="OBJECT_ID", expressions=[string(e, "t")]), expression=e.null())),
                        true=e.Drop(this=e.to_table("t"), kind="TABLE")),
    lambda e: e.GroupConcat(this=e.Order(this=col(e), expressions=[e.Ordered(nulls_first=True)])),
    lambda e: e.AtTimeZone(this=e.CurrentTimestamp(), zone=string(e, "utc")),
)

# teradata
sql("mysql", "teradata", "SELECT GREATEST(a), MAX(a), MIN(a, b), MAX(a, b)", "SELECT DATE_ADD(x, INTERVAL y DAY), DATE_ADD(x, INTERVAL -1 DAY)",
    "SELECT DATE_SUB(x, INTERVAL '5' MONTH), DATE_ADD(x, INTERVAL (1 + 2) DAY)")
for percent in ("0", "0.5", "5", "50", "100", "150", "1.50", "0.0", "100.000", "1e1"):
    sql("snowflake", "teradata", f"SELECT * FROM t TABLESAMPLE ({percent})")
built("teradata",
    lambda e: e.DateAdd(this=col(e), unit=e.var("DAY")),
    lambda e: e.TableSample(this=col(e), percent=col(e, "p")),
    lambda e: e.TableSample(this=col(e), size=num(e, 5)),
    lambda e: e.TableSample(this=col(e), percent=string(e, "x")),
)

# trino
sql("bigquery", "trino", "SELECT 1 AS a INNER UNION ALL BY NAME SELECT 2 AS a", "SELECT 1 AS a INNER UNION DISTINCT BY NAME SELECT 2 AS a",
    "SELECT 1 AS a LEFT OUTER UNION ALL BY NAME SELECT 2 AS a", "SELECT 1 AS a INNER UNION ALL CORRESPONDING SELECT 2 AS a",
    "SELECT 1 AS a INNER UNION ALL BY NAME ON (a) SELECT 2 AS a", "SELECT ARRAY_CONCAT_AGG(x)")
sql("duckdb", "trino", "SELECT 1 AS a UNION BY NAME SELECT 2 AS a", "SELECT CONCAT_WS(',', a, b)", "SELECT ARRAY_TO_STRING(a, ',')")
sql("trino", "trino", "CREATE FUNCTION f(x INT) RETURNS INT DETERMINISTIC RETURN x", "CREATE FUNCTION f() RETURNS INT WITH (a = 1) RETURN 1")
built("trino",
    lambda e: e.ConcatWs(),
    lambda e: e.ConcatWs(expressions=[string(e, ",")]),
    lambda e: e.FunctionSpecification(this=col(e)),
)

# fabric
sql("tsql", "fabric", "SELECT CAST(x AS DATETIMEOFFSET(9)) AT TIME ZONE 'UTC'", "SELECT CAST(x AS DATETIMEOFFSET) AT TIME ZONE 'UTC'",
    "SELECT x AT TIME ZONE 'UTC'", "CREATE TABLE t (a VARCHAR, b DATETIME2(p), c TIME(9))")
sql("postgres", "fabric", "SELECT CAST(x AS TIMESTAMPTZ), CAST(x AS TIMESTAMPTZ(3)) AT TIME ZONE 'UTC'",
    "SELECT CAST(x AS TIMESTAMPTZ(n)), CAST(x AS TIMESTAMPTZ('3')) AT TIME ZONE 'UTC'")
sql("snowflake", "fabric", "SELECT TO_TIMESTAMP(x, 3), TO_TIMESTAMP(x, 0), TO_TIMESTAMP(x)")
built("fabric",
    lambda e: e.UnixToTime(),
    lambda e: e.UnixToTime(this=col(e), scale=num(e, 3)),
    lambda e: e.AtTimeZone(this=e.Cast(this=col(e), to=e.DataType.build("timestamptz")), zone=string(e, "UTC")),
    lambda e: e.AtTimeZone(this=e.Cast(to=e.DataType.build("timestamptz")), zone=string(e, "UTC")),
    lambda e: e.AtTimeZone(this=col(e), zone=string(e, "UTC")),
)

# databricks
sql("duckdb", "databricks", "SELECT REGR_AVGX(y, DISTINCT x), REGR_SXX(DISTINCT y, x), REGR_AVGY(y, x)")
built("databricks",
    lambda e: e.RegrAvgx(this=col(e, "y"), expression=e.Distinct(expressions=[col(e), col(e, "z")])),
    lambda e: e.Unnest(expressions=[]),
    lambda e: e.RegrSxx(this=col(e), expression=e.Distinct(expressions=[])),
)

# oracle
sql("snowflake", "oracle", "SELECT COALESCE(a, b), GREATEST(a, b), LEAST_IGNORE_NULLS(a, b, c), GREATEST_IGNORE_NULLS(a)",
    "SELECT * FROM t AT(TIMESTAMP => x)")
sql("duckdb", "oracle", "SELECT GREATEST(a, b, c), LEAST(a)")
sql("oracle", "oracle", "SELECT * FROM t AS OF TIMESTAMP x", "SELECT * FROM t VERSIONS BETWEEN SCN 1 AND 2")
built("oracle",
    lambda e: e.Greatest(this=col(e), expressions=[col(e, "y")], ignore_nulls=True),
    lambda e: e.Version(this="TIMESTAMP", kind="FROM", expression=col(e)),
)

# spark2
sql("hive", "spark2", "SELECT CAST(x AS TIMESTAMP), TO_DATE(x, 'yyyy-MM-dd'), TO_DATE(x, 'dd')",
    "CREATE TEMPORARY TABLE t (a INT)", "CREATE TEMPORARY TABLE t AS SELECT 1", "ALTER TABLE t ALTER COLUMN IF EXISTS a TYPE INT")
sql("snowflake", "spark2", "SELECT TO_TIMESTAMP(x, 0), TO_TIMESTAMP(x, 3), TO_TIMESTAMP(x, 6), TO_TIMESTAMP(x, 9), SHA2(x)",
    "SELECT * FROM t PIVOT(SUM(a) FOR b IN ('x')) AS p", "SELECT * FROM t PIVOT(SUM(a) FOR b IN ('x'))")
built("spark2",
    lambda e: e.From(),
    lambda e: e.From(this=e.to_table("t")),
    lambda e: e.Create(this=e.to_table("t"), kind="TABLE", properties=e.Properties(expressions=[e.TemporaryProperty()])),
    lambda e: e.SHA2(this=col(e)),
    lambda e: e.UnixToTime(this=col(e), scale=num(e, 0)),
    lambda e: e.BitwiseLeftShift(this=col(e)),
)

# materialize, dremio, dax, tableau, risingwave, athena
sql("duckdb", "materialize", "SELECT MAP {}", "SELECT MAP {'a': 1}")
built("materialize", lambda e: e.ToMap(), lambda e: e.ToMap(this=e.select("1")))
sql("snowflake", "dremio", "SELECT * FROM t AT(TIMESTAMP => x)")
built("dremio",
    lambda e: e.Version(this="VERSION", kind="AS OF", expression=col(e)),
    lambda e: e.Version(this="VERSION", kind="BETWEEN", expression=col(e)),
)

# bigquery transforms
sql("bigquery", "bigquery", "CREATE FUNCTION f() RETURNS INT64 DETERMINISTIC AS (1)", "CREATE FUNCTION f() RETURNS INT64 NOT DETERMINISTIC AS (1)")
sql("presto", "bigquery", "SELECT DATE_PARSE(x, '%Y'), CAST(x AS DATE)", "CREATE FUNCTION f(x INT) RETURNS INT DETERMINISTIC RETURN x")
sql("snowflake", "bigquery", "SELECT TO_TIMESTAMP(x, 0)", "SELECT * FROM (VALUES (1, 2))", "SELECT * FROM (VALUES (1)) AS t(a)")
sql("spark", "bigquery", "SELECT TO_DATE('2020-01-01'), CAST(x AS DATE FORMAT 'yyyy')")
built("bigquery",
    lambda e: e.StabilityProperty(this=string(e, "STABLE")),
    lambda e: e.StrToDate(this=col(e), safe=True),
    lambda e: e.StrToTime(this=col(e), safe=True),
    lambda e: e.StrToDate(this=col(e), safe=True, format=string(e, "")),
    lambda e: e.DateStrToDate(this=col(e)),
    lambda e: e.Values(expressions=[e.Tuple(expressions=[num(e, 1)])], alias=e.TableAlias(this=e.to_identifier("t"))),
    lambda e: e.ArrayToString(this=e.ArrayDistinct(), expression=string(e, ",")),
    lambda e: e.CTE(this=e.select("1")),
)

def every(write, classes, *extra):
    """Each class with a column as `this` and `expression`, one tree each."""
    built(write, *[lambda e, name=name: getattr(e, name)(this=col(e), expression=col(e, "y")) for name in classes.split()], *extra)


# doris, starrocks, singlestore, postgres, redshift, exasol: the plain renames
every("doris", "AddMonths ArgMax ArgMin ArrayToString ArrayUniqueAgg EuclideanDistance Quantile RegexpLike RegexpSplit Split"
      " StringToArray TimeStrToDate TimeToUnix UnixToTime",
    lambda e: e.TsOrDsToDatetime(this=col(e)),
    lambda e: e.PartitionByRangePropertyDynamic(start=string(e, "a"), end=string(e, "b")),
    lambda e: e.PartitionedByProperty(this=col(e)),
    lambda e: e.PartitionRange(this=col(e, "p"), expressions=[num(e, 1), num(e, 2)]),
)
every("starrocks", "ArgMax ArgMin ArrayAgg ArrayContainsAll ArrayFilter ArrayToString Flatten RegexpLike TimeStrToDate UnixToTime",
    lambda e: e.ClusterProperty(this=col(e)),
)
every("singlestore", "TimeToUnix TimeStrToUnix UnixSeconds DayOfMonth Hll ApproxDistinct VariancePop Contains")
every("postgres", "Pivot")
every("redshift", "Explode SHA2Digest")
every("exasol", "TimeStrToTime")
built("bigquery",
    lambda e: e.ClusterProperty(this=col(e)),
    lambda e: e.Extract(this=e.var("DAY"), expression=e.AtTimeZone()),
    lambda e: e.TimestampDiff(this=e.TimeStrToTime(this=string(e, "2020-01-01")), expression=col(e), unit=e.var("DAY")),
    lambda e: e.DatetimeDiff(this=e.TimeStrToTime(this=string(e, "2020-01-01")), expression=col(e), unit=e.var("DAY")),
    lambda e: e.Bracket(this=col(e), expressions=[num(e, 1)], offset=string(e, "1")),
)
for dialect in ("bigquery", "duckdb", "presto"):
    sql(dialect, "bigquery", "SELECT APPROX_QUANTILES(x, 0.0), APPROX_PERCENTILE(x, 0.50), APPROX_PERCENTILE(x, 0e0)")
sql("postgres", "bigquery", "SELECT x LIKE 'a!b' ESCAPE '!', x LIKE 'a!' ESCAPE '!'",
    "SELECT SUM(x) OVER (ORDER BY a > 1 NULLS LAST)", "SELECT SUM(x) OVER (ORDER BY NOT a DESC NULLS FIRST)")

# tsql
sql("spark", "tsql", "SELECT * FROM (SELECT TRANSFORM(a) USING 'cat' FROM t) AS s",
    "SELECT * FROM (SELECT a, TRANSFORM(a) USING 'cat', b FROM t) AS s", "SELECT * FROM (SELECT a.b.c.d.e, x.* , 1 FROM t) AS s",
    "WITH c AS (SELECT a.b.c.d.e, (SELECT 1) FROM t) SELECT * FROM c")
built("tsql",
    lambda e: e.TimeToStr(this=col(e), format=string(e, "")),
    lambda e: e.NumberToStr(this=col(e), format=string(e, "")),
    lambda e: e.CTE(alias=e.TableAlias(this=e.to_identifier("t"))),
    lambda e: e.Subquery(alias=e.TableAlias(this=e.to_identifier("t"))),
    lambda e: e.select("x").order_by("1").limit(1).union(e.select("y")).order_by(e.Ordered()),
    lambda e: e.Create(kind="TABLE", exists=True),
    lambda e: e.Create(kind="TABLE", exists=True, this=e.Schema(expressions=[])),
    lambda e: e.Create(kind="VIEW", exists=True, this=e.to_table("v"), expression=e.select("1")),
)

# snowflake
sql("snowflake", "snowflake", "SELECT {* ILIKE 'a%'}", "SELECT {t.* ILIKE 'a%'}", "SELECT OBJECT_CONSTRUCT(* ILIKE 'a%')")
built("snowflake",
    lambda e: e.RowAccessProperty(this=col(e), expressions=[col(e)]),
    lambda e: e.RowAccessProperty(),
    lambda e: e.SHA2Digest(this=col(e)),
    lambda e: e.TimestampSub(this=col(e), expression=e.Add(this=num(e, 1), expression=num(e, 2)), unit=e.var("DAY")),
    lambda e: e.TimestampSub(this=col(e), unit=e.var("DAY")),
    lambda e: e.TimestampFromParts(year=num(e, 1), milli=e.Add(this=num(e, 1), expression=num(e, 2))),
    lambda e: e.Struct(expressions=[e.ILike(this=e.Star(), expression=string(e, "a%"))]),
    lambda e: e.StrToTime(this=col(e), format=string(e, "%Y"), target_type=e.DataType.build("timestampltz", dialect="snowflake")),
    lambda e: e.StrToTime(this=col(e), format=string(e, "%Y"), target_type=e.DataType.build("timestampntz", dialect="snowflake")),
    lambda e: e.TimeToStr(this=string(e, "2020-01-01"), format=string(e, "%Y")),
    lambda e: e.Format(this=string(e, "%s"), expressions=[col(e), col(e, "y")]),
    lambda e: e.Format(this=string(e, "%s"), expressions=[col(e)]),
)

# sqlite
sql("postgres", "sqlite", "CREATE TABLE t (a INT GENERATED BY DEFAULT AS IDENTITY NOT NULL, b INT, PRIMARY KEY (a))",
    "SELECT CAST(x AS DATE) + INTERVAL '1 day' + INTERVAL '1 hour' > CAST(y AS DATE)",
    "SELECT CAST(CAST(x AS TIMESTAMP(1)) + INTERVAL '1 day' AS TIMESTAMP) > CAST(y AS DATE)",
    "SELECT CAST(CAST(d AS DATE) + INTERVAL '1 day' AS TIMESTAMP) < CAST(y AS DATE)")
built("sqlite",
    lambda e: e.EQ(this=e.Cast(this=e.DateAdd(this=col(e), expression=num(e, 1)), to=e.DataType.build("timestamp")),
                   expression=e.Cast(this=col(e, "y"), to=e.DataType.build("date"))),
    lambda e: e.EQ(this=e.Cast(this=e.Add(this=e.Cast(to=e.DataType.build("timestamp")), expression=e.Interval(this=string(e, "1"), unit=e.var("DAY"))), to=e.DataType.build("timestamp")),
                   expression=e.Cast(this=col(e, "y"), to=e.DataType.build("date"))),
    *[lambda e, unit=unit: e.DateDiff(this=col(e), expression=col(e, "y"), unit=e.var(unit))
      for unit in "MONTH YEAR HOUR MINUTE SECOND MILLISECOND MICROSECOND NANOSECOND DAY WEEK".split()],
)

# hive: a literal number of weeks or quarters is multiplied out
for number in ("1.5", "-1.5", "1e3", "1.5e1", "0.00000001", "1E-3", "0e1", "2", "123456789012345678901234567890.5"):
    built("hive", lambda e, number=number: e.TsOrDsAdd(this=col(e), expression=e.Literal.number(number), unit=e.var("WEEK")))
    built("spark2", lambda e, number=number: e.DateSub(this=col(e), expression=e.Literal(this=number, is_string=False), unit=e.var("QUARTER")))
built("hive", lambda e: e.Not(this=e.Is(this=e.Star(), expression=e.Null())), lambda e: e.Is(this=col(e, "t"), expression=e.Null(), negate=True),
    lambda e: e.Is(this=e.Star(), expression=e.Null(), negate=True))

# presto
built("presto",
    lambda e: typed_node(e.Select(expressions=[col(e)], laterals=[e.Lateral(this=e.Explode(this=col(e)), alias=e.TableAlias(columns=[e.to_identifier("a"), e.to_identifier("b")]))])),
    lambda e: typed_node(e.Select(expressions=[col(e)], laterals=[e.Lateral(this=e.Explode(this=col(e)), alias=e.Alias(columns=[e.to_identifier("a")]))])),
    lambda e: typed_node(e.Select(expressions=[col(e)], laterals=[e.Lateral(this=e.Posexplode(this=col(e)))])),
    lambda e: e.Group(expressions=[e.Paren()]),
    lambda e: e.select("x").group_by(e.Paren()),
)
sql("snowflake", "presto", "SELECT PARSE_JSON(x):a[0].b FROM t", "SELECT CAST(PARSE_JSON(x) AS VARIANT):a[0] FROM t")
built("presto",
    lambda e: e.JSONExtract(this=col(e), variant_extract=True, expression=e.JSONPath(expressions=[e.JSONPathRoot(), e.JSONPathKey(this="a"), e.JSONPathSubscript(this=0)])),
)

# singlestore
sql("duckdb", "singlestore", "SELECT DATE_DIFF('week', a + 1, b * 2), DATE_DIFF('quarter', a, b)")
built("singlestore",
    lambda e: e.DataType(this=e.DType.DECIMAL32, expressions=[e.Var(this="")]),
    lambda e: e.DataType(this=e.DType.DECIMAL64, expressions=[e.Var(this="")]),
)

# mysql
every_unit = "years months weeks days hours minutes mins seconds secs other"
built("mysql",
    *[lambda e, unit=unit: e.MakeInterval(year=e.Kwarg(this=e.var(unit), expression=num(e, 1))) for unit in every_unit.split()],
    lambda e: e.MakeInterval(),
    lambda e: e.MakeInterval(year=e.Kwarg(this=e.var("years"))),
    lambda e: e.MakeInterval(year=num(e, 1), day=e.Add(this=num(e, 1), expression=num(e, 2))),
    lambda e: e.Sub(this=col(e), expression=e.MakeInterval(year=num(e, 1), month=num(e, 2))),
)

# postgres
sql("duckdb", "postgres", "SELECT * FROM t, UNNEST(GENERATE_SERIES(1, 2)) WITH ORDINALITY", "SELECT REGEXP_FULL_MATCH(x, 'a')",
    "SELECT REGEXP_MATCHES(x, 'a', 'ic'), REGEXP_MATCHES(x, 'a', 's'), REGEXP_MATCHES(x, 'a', y)")
built("postgres",
    lambda e: e.RegexpFullMatch(this=col(e)),
    lambda e: e.RegexpLike(this=col(e), expression=string(e, "a"), flag=col(e, "f")),
    lambda e: e.Unnest(expressions=[e.ExplodingGenerateSeries(start=num(e, 1), end=num(e, 2))], offset=True),
    lambda e: e.JSONArray(),
    lambda e: e.ColumnDef(this=e.to_identifier("a")),
    lambda e: e.DateAdd(this=col(e), expression=e.Add(this=num(e, 1), expression=num(e, 2)), unit=e.var("DAY")),
)

# exasol
sql("duckdb", "exasol", "SELECT *, a AS x FROM (SELECT 1 AS a) AS s, (SELECT 2 AS a) AS s",
    "SELECT *, 1 AS x FROM a JOIN a USING (i)", "SELECT a AS x, x FROM t WHERE x > 1")
built("exasol",
    lambda e: e.TimestampTrunc(unit=e.var("DAY")),
    lambda e: e.DateTrunc(this=col(e)),
    lambda e: e.TimestampTrunc(this=col(e)),
    lambda e: e.Select(expressions=[e.Star(), e.alias_(num(e, 1), "x")], from_=e.From()),
    lambda e: e.Select(expressions=[e.Star(), e.alias_(num(e, 1), "x")]),
    lambda e: e.select(e.alias_(num(e, 1), "x")).where(e.Column()),
)

# spark
sql("databricks", "spark", "SELECT DATEADD(DAY, 1, x)")
built("spark",
    lambda e: e.TsOrDsAdd(this=col(e), expression=num(e, 1), unit=e.var("MONTH"), return_type=e.DataType.build("date")),
    lambda e: e.TsOrDsAdd(this=col(e), expression=num(e, 1), unit=e.var("MONTH"), return_type=e.DataType.build("timestamp")),
    lambda e: e.PartitionedByProperty(this=e.Schema(expressions=[e.Literal.string("a"), num(e, 1), col(e)])),
)

# bigquery transforms, teradata, clickhouse, fabric, spark2, redshift, trino
built("bigquery",
    lambda e: e.CollateProperty(this=string(e, "x")),
    lambda e: e.CollateProperty(this=string(e, "x"), default=True),
    lambda e: e.select("*").from_(e.Values(expressions=[e.Tuple(expressions=[num(e, 1), num(e, 2)])], alias=e.TableAlias(this=e.to_identifier("t"), columns=[e.to_identifier("a")]))),
)
built("clickhouse",
    lambda e: e.Contains(this=col(e), expression=col(e, "y")),
    lambda e: e.RegexpExtract(this=col(e), expression=string(e, "a"), parameters=col(e, "p")),
    lambda e: e.RegexpExtract(this=col(e), expression=string(e, "a"), parameters=string(e, "x")),
    lambda e: e.Properties(expressions=[e.SettingsProperty(expressions=[e.VarMap()])]),
    lambda e: e.select("1").limit(1),
)
sql("clickhouse", "clickhouse", "SELECT 1 SETTINGS a = map('k', 'v')", "SELECT 1 SETTINGS a = map(x, y)")
built("fabric",
    lambda e: e.AtTimeZone(this=e.Cast(this=col(e), to=e.DataType.build("timestamptz")), zone=string(e, "UTC")).this,
)
sql("hive", "spark2", "SELECT TO_DATE(x, 'yyyy-MM-dd')")
built("spark2", lambda e: e.StrToDate(this=col(e), format=string(e, "%Y-%m-%d")),
    lambda e: e.From(this=e.Table(this=e.to_identifier("t"), pivots=[e.Pivot(alias="p")])))
built("redshift", lambda e: e.SHA2(this=col(e)))

# the branches a first pass of the cases above did not reach
built("spark",
    lambda e: e.PartitionedByProperty(this=e.Schema(expressions=["a", "b"])),
    *[lambda e, first=first: e.GroupConcat(this=e.Order(this=col(e), expressions=[e.Ordered(nulls_first=first)]), separator=string(e, ","))
      for first in (True, False)],
)
built("presto, variant_extract_is_json_extract=false",
    lambda e: e.JSONExtract(this=col(e), variant_extract=True, expression=e.JSONPath(expressions=[e.JSONPathRoot(), e.JSONPathSubscript(this=0), e.JSONPathKey(this="a")])),
)
built("presto", lambda e: e.SHA2(this=e.Paren()), lambda e: e.MD5(this=e.Paren()))
sql("snowflake", "singlestore", "SELECT SPLIT_PART(x, ',', a * b)", "SELECT SPLIT_PART(x, ',', a + b)", "SELECT SPLIT_PART(x, ',', a - b)")
built("tsql", lambda e: e.TimeToStr(this=col(e), format=e.Var(this="")))
built("bigquery",
    lambda e: e.DateDiff(this=e.CurrentDatetime(), expression=e.CurrentTimestamp(), unit=e.var("MONTH")),
    lambda e: e.DateDiff(this=e.Paren(), expression=e.CurrentTimestamp(), unit=e.var("MONTH")),
)
sql("postgres", "bigquery", "SELECT LAST_VALUE(x) OVER (ORDER BY a > 1 NULLS LAST)", "SELECT FIRST_VALUE(x) OVER (ORDER BY NOT a DESC NULLS FIRST)")
sql("postgres", "sqlite", "SELECT CAST(x AS TIMESTAMP) + INTERVAL '1 day' > CAST(y AS TIMESTAMP)",
    "SELECT CAST(CAST(x AS DATE) + INTERVAL '1 day' AS TIMESTAMP) + INTERVAL '1 day' > CAST(y AS DATE)",
    "SELECT CAST(CAST(x AS TIME) + INTERVAL '1 hour' AS TIMESTAMP) > CAST(y AS DATE)")
built("postgres",
    lambda e: e.Unnest(expressions=[e.Cast(this=col(e), to=e.DataType.build("json[]", dialect="postgres"))], offset=True),
    lambda e: e.From(this=e.Unnest(expressions=[e.GenerateDateArray(start=col(e), end=col(e, "y"))], alias=e.TableAlias(this=e.to_identifier("t")))),
)
built("clickhouse",
    lambda e: e.RegexpCount(this=col(e), expression=string(e, "a"), parameters=col(e, "p")),
    lambda e: e.RegexpCount(this=col(e), expression=string(e, "a"), parameters=string(e, "x")),
    lambda e: e.Map(keys=col(e), values=col(e, "y")),
    lambda e: e.Select(expressions=[num(e, 1)], settings=[e.VarMap()]),
)
built("exasol", lambda e: e.TimestampTrunc(this=col(e), unit=e.var("")), lambda e: e.DateTrunc(this=col(e), unit=e.Var(this="")))
sql("tsql", "fabric", "CREATE VIEW v AS SELECT CAST(a AS VARCHAR) FROM t")
built("mysql", lambda e: e.MakeInterval(year="1", day=num(e, 2)))
built("singlestore",
    lambda e: e.Stuff(this=col(e), start=e.Mul(this=col(e, "a"), expression=col(e, "b")), length=num(e, 2), expression=string(e, "q")),
)
sql("postgres", "sqlite", "SELECT CAST(CAST(x AS TIMESTAMP) + INTERVAL '1 day' AS TIMESTAMP) > CAST(y AS TIMESTAMP)")
built("sqlite",
    *[lambda e, dtype=dtype: e.GT(
        this=e.Cast(this=typed_as(e.DateAdd(this=col(e), expression=num(e, 1), unit=e.var("DAY")), dtype), to=e.DataType.build("timestamp")),
        expression=e.Cast(this=col(e, "y"), to=e.DataType.build("date")),
    ) for dtype in ("date", "time")],
)
built("clickhouse",
    *[lambda e, keys=keys: e.Select(expressions=[num(e, 1)], settings=[e.EQ(this=e.var("a"), expression=e.Map(**keys(e)))])
      for keys in (lambda e: {}, lambda e: {"keys": col(e, "k"), "values": col(e, "v")})],
)

def custom(package, base, transforms=None, **settings):
    """A user dialect over `base`; `transforms` is given the package's `expressions`."""
    module = importlib.import_module(package)
    parent = module.Dialect.get_or_raise(base).__class__
    exp = module.expressions
    table = {**parent.generator_class.TRANSFORMS, **(transforms(module, exp) if transforms else {})}
    generator = type("Generator", (parent.generator_class,), {"TRANSFORMS": table})
    return type("Custom", (parent,), {"Generator": generator, **settings})


def run_custom(package, base, build, unsupported_level=None, transforms=None, **settings):
    exp = importlib.import_module(f"{package}.expressions")
    dialect = custom(package, base, transforms, **settings)
    return build(exp).sql(dialect, **level_options(unsupported_level))


def calls_method(name, build):
    """`Column` renders through the class's own `<key>_sql`, which its TRANSFORMS shadow."""

    def transforms(module, exp):
        return {exp.Column: lambda self, e: getattr(self, name)(build(exp))}

    return transforms


def refuses(node_type):
    def transforms(module, exp):
        def fail(self, e):
            raise getattr(module, "errors", module).UnsupportedError("not here")

        return {getattr(exp, node_type): fail}

    return transforms


def bracket(offset, safe=None):
    return lambda exp: exp.Bracket(this=col(exp), expressions=[num(exp, 1)], offset=offset, safe=safe)


def sample(value):
    return lambda exp: exp.TableSample(percent=num(exp, value))


def date_add(kind, unit, amount, literal="number"):
    def build(exp):
        increment = getattr(exp.Literal, literal)(amount)
        return getattr(exp, kind)(this=col(exp), expression=increment, unit=exp.var(unit))

    return build


BIG = str(2**130)

SECOND_PASS_BUILT = [
    (
        "bigquery",
        [
            bracket(offset, safe)
            for offset in (0.0, -0.0, 1.0, 1.5, 2**70, "a", True, [], 2)
            for safe in (None, True)
        ],
    ),
    (
        "teradata",
        [sample(value) for value in ("1_000", "-5", "-500", "-0", "-0.5", "Infinity", "-Infinity", "5E+2")]
        + [lambda exp: exp.TableSample(percent=exp.Neg(this=num(exp, 5)))],
    ),
    (
        "hive",
        [
            date_add(kind, unit, amount)
            for kind in ("DateAdd", "DateSub")
            for unit in ("DAY", "WEEK", "QUARTER")
            for amount in (BIG, BIG + ".5", "1e40", "-0.0", "1_000", "Infinity", "-Infinity", "NaN", "25.50")
        ]
        + [date_add("DateAdd", "WEEK", text, "string") for text in (BIG, " +1_000 ", "-0", "1.5")],
    ),
    ("tsql", [lambda exp: exp.TimeStrToTime()]),
    ("bigquery", [lambda exp: exp.TimeStrToTime(), lambda exp: exp.DateAdd()]),
    ("presto", [lambda exp: exp.Lateral(this=col(exp))]),
    (
        "exasol",
        [
            lambda exp: exp.DateTrunc(this=col(exp)),
            lambda exp: exp.DateTrunc(this=col(exp), unit=string(exp, "")),
            lambda exp: exp.TimestampTrunc(this=col(exp)),
            lambda exp: exp.select(exp.Alias(this=col(exp)), "y AS z"),
            lambda exp: exp.select(exp.Alias(alias=exp.to_identifier("a")), "a"),
        ],
    ),
    (
        "singlestore",
        [
            lambda exp: exp.JSONValue(this=col(exp), path=string(exp, "$.a")),
            lambda exp: exp.DataType(this=exp.DType.VECTOR, expressions=[exp.DataTypeParam(this=num(exp, 3))]),
            lambda exp: exp.UnicodeString(this="a\\zz\\0061", escape=string(exp, "\\")),
        ],
    ),
    (
        "snowflake",
        [
            lambda exp: exp.RegexpILike(this=col(exp), expression=string(exp, "a"), flag=string(exp, "i")),
        ],
    ),
    (
        "postgres",
        [lambda exp: exp.Interval(this=string(exp, "2"), unit="quarter")],
    ),
    (
        "databricks",
        [
            lambda exp: exp.Lateral(this=exp.Unnest(expressions=[col(exp)]), view=True),
            lambda exp: exp.DataType(this=exp.DType.TIMESTAMP, expressions=[exp.DataTypeParam()]),
        ],
    ),
    (
        "doris",
        [
            lambda exp: exp.Struct(expressions=[exp.PropertyEQ(this="a", expression=num(exp, 1))]),
            lambda exp: exp.Struct(expressions=[exp.PropertyEQ(expression=num(exp, 1))]),
        ],
    ),
    ("spark", [lambda exp: exp.PartitionedByProperty()]),
    ("bigquery", [lambda exp: exp.ArraySort(this=exp.ArraySort(this=exp.ArrayAgg(this=col(exp))))]),
    (
        "clickhouse",
        [
            lambda exp: exp.Cast(
                this=exp.JSONExtract(this=col(exp), expression=string(exp, "$.a"), requires_json=True),
                to=exp.DataType.build("int"),
            )
        ],
    ),
    (
        "singlestore",
        [
            lambda exp: exp.DataType(this=exp.DType.VECTOR, expressions=[exp.var("F32"), num(exp, 3)]),
            lambda exp: exp.DataType(this=exp.DType.VECTOR, expressions=[exp.DataType.build("float"), num(exp, 3)]),
        ],
    ),
]

SECOND_PASS_SQL = [
    ("bigquery", "snowflake", ["SELECT * FROM (t CROSS JOIN UNNEST(GENERATE_DATE_ARRAY('2020-01-01', '2020-02-01')) AS d)"]),
    ("bigquery", "doris", ["SELECT DATE_DIFF(a, b, WEEK(MONDAY))", "SELECT DATE_DIFF(a, b, WEEK(SUNDAY))"]),
    ("bigquery", "presto", ["SELECT ARRAY_AGG(ARRAY_SORT(ARRAY_SORT(x)))"]),
    ("bigquery", "postgres", ["SELECT ARRAY_AGG(ARRAY_SORT(ARRAY_SORT(x)))"]),
    ("clickhouse", "clickhouse", ["SELECT CAST(JSONExtractString(x, 'a') AS Int32)"]),
    ("spark", "presto", ["SELECT INITCAP(x, '_')"]),
    ("mysql", "starrocks", ["SELECT x ->> '$.a'", "SELECT JSON_EXTRACT(x, '$.a')"]),
    ("bigquery", "spark2", ["SELECT DATE_SUB(x, INTERVAL 1 DAY)", "SELECT DATE_SUB(x, INTERVAL '1' WEEK)"]),
    ("bigquery", "spark", ["SELECT DATE_SUB(x, INTERVAL 1 DAY)", "SELECT DATE_SUB(x, INTERVAL '1' WEEK)"]),
    ("tsql", "spark", ["IF OBJECT_ID('t') IS NOT NULL BEGIN SELECT 1 END"]),
    (
        "tsql",
        "tsql",
        [
            "WITH c AS (SELECT a, 1, (SELECT 2), b.\"C\" FROM b UNION SELECT 1, 2, 3, 4) SELECT * FROM c",
            "SELECT * FROM (SELECT A, a + 1, t.*, CURRENT_USER FROM t) AS s",
        ],
    ),
    (
        "doris",
        "doris",
        ["ALTER TABLE t MODIFY COMMENT 'a\\\\ \"b\" c'", "ALTER TABLE t MODIFY COMMENT 'it''s \"x\"'"],
    ),
]

# (base, build, settings)
SECOND_PASS_CUSTOM = [
    (
        "redshift",
        col,
        {"transforms": calls_method("explode_sql", lambda exp: exp.Explode(this=exp.var("v")))},
    ),
    (
        "snowflake",
        col,
        {
            "transforms": calls_method(
                "rowaccessproperty_sql",
                lambda exp: exp.RowAccessProperty(this=exp.var("v"), expressions=[exp.var("w")]),
            )
        },
    ),
    (
        "snowflake",
        lambda exp: exp.Unnest(expressions=[col(exp)]),
        {"transforms": lambda module, exp: {exp.TableAlias: lambda self, e: ""}},
    ),
    (
        "mysql",
        lambda exp: exp.MakeInterval(day=num(exp, 1), hour=num(exp, 2)),
        {"transforms": refuses("Literal")},
    ),
    (
        "bigquery",
        lambda exp: exp.StrToTime(this=col(exp), format=string(exp, "%Y"), safe=True),
        {"INVERSE_FORMAT_MAPPING": {}},
    ),
]


class SecondPass(unittest.TestCase, Differences):
    def compare(self, case, function, *args, **kwargs):
        self.check(case, outcome(function, "sqlglot", *args, **kwargs), outcome(function, "ferrosql", *args, **kwargs))

    def test_built(self):
        for write, builds in SECOND_PASS_BUILT:
            for index, build in enumerate(builds):
                for level in (None, "RAISE"):
                    self.compare((write, index, level), run_built, build, write, unsupported_level=level)

    def test_transpile(self):
        for read, write, queries in SECOND_PASS_SQL:
            for sql in queries:
                for level in (None, "RAISE"):
                    self.compare((read, write, sql, level), transpile, sql, read, write, unsupported_level=level)

    def test_custom(self):
        for index, (base, build, settings) in enumerate(SECOND_PASS_CUSTOM):
            for level in (None, "RAISE"):
                self.compare((base, index, level), run_custom, base, build, unsupported_level=level, **settings)

    def test_initcap_default_delimiters(self):
        for write in ("presto", "trino"):
            default = sqlglot.Dialect.get_or_raise(write).INITCAP_DEFAULT_DELIMITER_CHARS
            build = lambda exp: exp.Initcap(this=col(exp), expression=string(exp, default))  # noqa: E731
            self.compare((write, default), run_built, build, write, unsupported_level="RAISE")


if __name__ == "__main__":
    unittest.main()
