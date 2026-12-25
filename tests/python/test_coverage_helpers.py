"""helper.py, transforms.py and user overrides of the generator, against sqlglot."""

import copy
import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot  # noqa: F401
from test_coverage_bindings import Cases

PACKAGES = ("sqlglot", "ferrosql")

STRINGS = [
    "", "1", "-1", "+1", " 2 ", "1_000", "1__0", "1.5", "1e3", "nan", "inf", "-Infinity", "0x1", "abc", "١",
    "9" * 50, "2024-01-01", "2024-13-01", "20240101", "2024-W01", "2024-W01-1", "2024W537", "2015-W53-7",
    "2024-01-01T10", "2024-01-01 10:11", "2024-01-01T101112", "2024-01-01 10:11:12.123456789", "2024-01-01 10:11:12,5",
    "2024-01-01T10:11:12Z", "2024-01-01T10:11:12+01:00", "2024-01-01T10:11:12-0130", "2024-01-01T10:11:12+01:00:30.5",
    "2024-01-01T10:11:12+99", "2024-01-01T25:00", "2024-01-01T10:61", "2024-01-01Txx", "0000-01-01", "9999-12-31",
    "2023-02-29", "2024-0101", "202401-01", "2024-01-01T10:11:", "2024-01-01T1011:12", "2024-01-01T10:11:12+",
]

HELPERS = {
    "is_int": [(s,) for s in STRINGS],
    "is_float": [(s,) for s in STRINGS],
    "is_iso_date": [(s,) for s in STRINGS],
    "is_iso_datetime": [(s,) for s in STRINGS],
    "to_int": [(s,) for s in STRINGS],
    "find_new_name": [(["a", "a_2", "a_3"], "a"), ([], "a")],
    "split_num_words": [("a.b.c", ".", 2), ("a.b", ".", 4, False), ("a.b.c", ".", 1)],
    "merge_ranges": [([(1, 3), (2, 6), (8, 9)],), ([],), ([(1.5, 2.0), (1.0, 1.6)],), ([("a", "c"), ("b", "d")],)],
    "dict_depth": [({},), ({"a": {}},), ({"a": {"b": 1}},), (1,)],
    "tsort": [({"a": {"b"}, "b": {"c"}},), ({"a": {"b"}, "b": {"a"}},), ({},)],
    "flatten": [([[1, [2, (3, "ab")]], {4}],)],
    "is_iterable": [([1],), ("a",), (b"a",), (1,)],
}

SQL = [
    "SELECT EXPLODE(x) FROM t", "SELECT EXPLODE(x) AS y, POSEXPLODE(z) AS (p, v) FROM t", "SELECT POSEXPLODE(x), EXPLODE(y) FROM t",
    "SELECT EXPLODE_OUTER(x) FROM t", "SELECT * FROM UNNEST([1, 2]) AS t(a)", "SELECT * FROM t CROSS JOIN UNNEST(x, y) AS u(a, b)",
    "SELECT * FROM t LEFT JOIN UNNEST(x) WITH ORDINALITY AS u(a) ON TRUE", "SELECT * FROM t, UNNEST(GENERATE_SERIES(1, 3)) AS u",
    "SELECT * FROM UNNEST(GENERATE_DATE_ARRAY('2020-01-01', '2020-02-01', INTERVAL 1 WEEK)) AS d",
    "SELECT DISTINCT ON (a) a, b FROM t ORDER BY a, b", "SELECT a FROM t QUALIFY ROW_NUMBER() OVER (ORDER BY a) = 1",
    "SELECT * FROM a FULL OUTER JOIN b ON a.id = b.id", "SELECT * FROM a SEMI JOIN b ON a.id = b.id", "SELECT * FROM a ANTI JOIN b ON a.id = b.id",
    "SELECT * FROM a, b WHERE a.id = b.id (+)", "SELECT SUM(a) OVER w FROM t WINDOW w AS (PARTITION BY b)",
    "SELECT PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY x) FROM t", "SELECT PERCENTILE_CONT(x, 0.5) FROM t",
    "WITH t AS (SELECT 1 UNION ALL SELECT 2 FROM t) SELECT * FROM t", "SELECT * FROM (WITH y AS (SELECT 1) SELECT * FROM y) AS z",
    "SELECT STRUCT(x AS a, y, 1 AS b)", "SELECT CAST(a AS DECIMAL(10, 2)), CAST(b AS VARCHAR(3))", "SELECT t.a, u.b.c FROM t, u",
    "CREATE TABLE t (a INT UNIQUE, b INT, UNIQUE (b)) PARTITIONED BY (c INT)", "CREATE TABLE t (a INT, c TEXT) PARTITIONED BY (c)",
    "CREATE TEMPORARY TABLE t AS SELECT 1", "SELECT a = ANY(SELECT b FROM u), 1 = ANY(x) FROM t",
    "SELECT * FROM t PIVOT (SUM(t.a) FOR t.b IN ('x'))", "SELECT 1 WHERE a AND b = 1 OR 0", "SELECT CAST(0 AS TIMESTAMP), CAST('epoch' AS TIMESTAMP)",
    "WITH t(a) AS (SELECT 1) SELECT * FROM t", "SELECT 1",
]

TRANSFORMS = [
    "any_to_exists", "ctas_with_tmp_tables_to_create_tmp_view", "eliminate_distinct_on", "eliminate_full_outer_join",
    "eliminate_join_marks", "eliminate_qualify", "eliminate_semi_and_anti_joins", "eliminate_window_clause", "ensure_bools",
    "epoch_cast_to_ts", "explode_projection_to_unnest", "inherit_struct_field_names", "move_ctes_to_top_level",
    "move_partitioned_by_to_schema_columns", "move_schema_columns_to_partitioned_by", "pushdown_alias_column_names",
    "remove_precision_parameterized_types", "remove_unique_constraints", "remove_within_group_for_percentiles",
    "struct_kv_to_alias", "unnest_generate_date_array_using_recursive_cte", "unnest_generate_series", "unnest_to_explode",
    "unnest_with_offset", "unqualify_columns", "unqualify_pivot_fields", "unqualify_unnest",
    "add_recursive_cte_column_names", "add_within_group_for_percentiles",
]


def helper(package, name, args):
    # a copy: tsort empties its argument
    result = getattr(importlib.import_module(f"{package}.helper"), name)(*copy.deepcopy(args))
    return list(result) if name == "flatten" else result


def transformed(package, name, sql, read):
    module = importlib.import_module(package)
    function = getattr(importlib.import_module(f"{package}.transforms"), name)
    if name == "explode_projection_to_unnest":
        function = function(1)
    return function(module.parse_one(sql, read=read)).sql(read)


def generator_class(package):
    module = importlib.import_module(package)
    exp = module.expressions
    base = module.Dialect

    class Custom(base):
        class Generator(base.generator_class):
            TRANSFORMS = {**base.generator_class.TRANSFORMS, exp.Column: lambda self, e: f"<{self.sql(e.this)}>"}

            def literal_sql(self, expression):
                return "[" + super().literal_sql(expression) + "]"

            def add_sql(self, e):
                return self.func("ADD", e.this, None, e.expression)

            def sub_sql(self, e):
                return self.expressions(e, sqls=[e.this, e.expression], flat=True)

            def mul_sql(self, e):
                return self.format_args(e.this, e.expression)

            def neg_sql(self, e):
                self.unsupported("no minus")
                return self.sql(None) + self.sql("x") + self.sql(e.this)

            def div_sql(self, e):
                raise ValueError("boom")

    return Custom


def custom(package, sql):
    return importlib.import_module(package).parse_one(sql).sql(dialect=generator_class(package))


TRANSFORM_EDGES = """
def run(name, node, dialect=""):
    fn = getattr(transforms, name)
    if name == "explode_projection_to_unnest": fn = fn(1)
    found = err(lambda: (lambda r: (repr(r), r.sql(dialect)))(fn(node)))
    return "raised" if str(found).startswith("raised") else found
def sel(sql, read="", edit=lambda x: None):
    x = p(sql, read=read)
    edit(x)
    return x
def drop(kind, key):
    return lambda x: x.find(kind).set(key, None)
def put(kind, key, value):
    return lambda x: x.find(kind).set(key, value)
series = "SELECT * FROM UNNEST(GENERATE_DATE_ARRAY('2020-01-01', '2020-02-01', INTERVAL 1 DAY)) AS d(x)"
[run("unnest_generate_date_array_using_recursive_cte", sel(series, edit=drop(e.GenerateDateArray, k))) for k in ("start", "end", "step")]
run("eliminate_qualify", sel("SELECT a, \\"b\\" FROM t QUALIFY x = 1", edit=put(e.Identifier, "quoted", None)))
run("eliminate_qualify", sel("SELECT ';', 1 FROM t QUALIFY x = 1"))
run("eliminate_distinct_on", sel("SELECT DISTINCT ON (a) \\"b\\", c FROM t", edit=put(e.Identifier, "quoted", None)))
run("eliminate_distinct_on", sel("SELECT DISTINCT ON (a) b, c FROM t", edit=lambda x: x.expressions[0].this.set("quoted", None)))
run("unqualify_unnest", sel("SELECT a.b, c FROM UNNEST(x) AS a", edit=put(e.Column, "this", None)))
run("unnest_to_explode", e.select("*").from_(e.Unnest(expressions=[])))
run("unnest_to_explode", sel("SELECT * FROM t CROSS JOIN UNNEST(x) AS u(a)", edit=drop(e.Join, "this")))
run("explode_projection_to_unnest", e.select(e.Aliases(expressions=[e.to_identifier("a"), e.to_identifier("b")])).from_("t"))
[run("explode_projection_to_unnest", sel(s)) for s in ("SELECT (SELECT EXPLODE(x)) FROM t", "SELECT POSEXPLODE(x) AS (a, b) FROM t", "SELECT 1, EXPLODE(x) AS y, 2 FROM t")]
[run("add_within_group_for_percentiles", e.select(n).from_("t")) for n in (e.PercentileCont(), e.PercentileCont(this=e.column("a")), e.PercentileCont(expression=e.column("a")))]
[run("add_recursive_cte_column_names", sel("WITH RECURSIVE t AS (SELECT 1) SELECT 2", edit=f)) for f in (drop(e.CTE, "alias"), drop(e.CTE, "this"))]
run("eliminate_full_outer_join", sel("SELECT * FROM a FULL JOIN b USING (x)"))
[run("move_ctes_to_top_level", sel(s)) for s in ("SELECT * FROM (WITH a AS (WITH b AS (SELECT 1) SELECT * FROM b) SELECT * FROM a) AS z", "WITH x AS (SELECT * FROM (WITH y AS (SELECT 1) SELECT * FROM y) AS s) SELECT * FROM x")]
ddl = "CREATE TABLE t (a INT, b INT) PARTITIONED BY (b)"
[run("move_schema_columns_to_partitioned_by", sel(ddl, "spark", f), "spark") for f in (drop(e.Create, "this"), drop(e.PartitionedByProperty, "this"))]
typed = "CREATE TABLE t (a INT) PARTITIONED BY (b STRING, c INT)"
[run("move_partitioned_by_to_schema_columns", sel(typed, "hive", f), "hive") for f in (drop(e.PartitionedByProperty, "this"), put(e.PartitionedByProperty, "this", e.Schema(expressions=[e.ColumnDef(this=e.Var(this="v"), kind=e.DataType.build("int"))])), put(e.PartitionedByProperty, "this", e.Schema(expressions=[e.ColumnDef(this="w", kind=e.DataType.build("int"))])))]
marks = "SELECT * FROM a, b WHERE a.id = b.id (+)"
[run("eliminate_join_marks", sel(s, "oracle", f), "oracle") for s, f in ((marks, drop(e.Where, "this")), (marks, lambda x: x.set("from_", None)))]
[run("eliminate_join_marks", sel(s, "oracle"), "oracle") for s in ("SELECT * FROM a, b, b WHERE a.id = b.id (+)", "SELECT * FROM a, b WHERE a.id (+) = b.id (+)", "SELECT * FROM a, b WHERE ((a.id = b.id (+))) AND a.x = 1", "SELECT * FROM a, b, c WHERE a.id = b.id (+) AND b.id = c.id (+) OR a.x = 1", "SELECT * FROM a WHERE a.id (+) = 1", "SELECT * FROM a, b WHERE a.x = b.y (+) AND NOT a.z = b.w (+)")]
run("eliminate_join_marks", sel(marks, "oracle", drop(e.Join, "this")), "oracle")
run("eliminate_join_marks", sel("SELECT * FROM a, b WHERE (a.c1 = b.c1 (+) AND a.c2 = b.c2 (+)) OR (a.c3 = b.c3 (+) AND a.c4 = b.c4 (+)) OR (a.c5 = b.c5 (+) AND a.c6 = b.c6 (+)) OR (a.c7 = b.c7 (+) AND a.c8 = b.c8 (+)) OR (a.d1 = b.d1 (+) AND a.d2 = b.d2 (+)) OR (a.d3 = b.d3 (+) AND a.d4 = b.d4 (+)) OR (a.d5 = b.d5 (+) AND a.d6 = b.d6 (+)) OR (a.d7 = b.d7 (+) AND a.d8 = b.d8 (+))", "oracle"), "oracle")
[run("eliminate_window_clause", sel("SELECT SUM(a) OVER (w) FROM t WINDOW w AS (ORDER BY b)", edit=lambda x: x.args["windows"][0].set(k, v))) for k, v in (("partition_by", []),)]
[run("inherit_struct_field_names", sel(s, "bigquery").selects[0], "bigquery") for s in ("SELECT [STRUCT(1 AS a, 2 AS b), (3, 4)]", "SELECT [STRUCT(1 AS a, 'x' AS b), (3, 'y'), STRUCT(4, 5), 6]", "SELECT [STRUCT(1 AS a), STRUCT(2)]", "SELECT [(1, 2), (3, 4)]")]
def typed_array(s):
    ann = importlib.import_module(sg.__name__ + ".optimizer.annotate_types").annotate_types
    return ann(p(s, read="bigquery"), dialect="bigquery").selects[0]
run("inherit_struct_field_names", typed_array("SELECT [STRUCT(1 AS a, 2 AS b), (3, 4)]"), "bigquery")
"""


GENERATOR_EDGES = """
def gen(node, *dialects):
    # which internal error sqlglot crashes with is not copied, only that it raises
    found = [err(lambda: node().sql(d, unsupported_level=sg.ErrorLevel.IGNORE)) for d in dialects]
    return ["raised" if f.startswith("raised") else f for f in found]
def col(n): return e.column(n)
def lit(s): return e.Literal.string(s)
def arr(): return e.Array(expressions=[e.Literal.number(1)])
def concat(**kw): return lambda: e.select(e.Concat(expressions=[col("a"), lit("x"), arr(), col("b")], **kw))
many = ("", "bigquery", "clickhouse", "databricks", "doris", "drill", "duckdb", "hive", "mysql", "oracle", "postgres", "presto", "redshift", "snowflake", "spark", "sqlite", "starrocks", "teradata", "trino", "tsql")
[gen(concat(safe=s, coalesce=c), "redshift") for s in (True, False) for c in (True, False)]
gen(lambda: e.select(e.Concat(expressions=[])), "redshift"), gen(lambda: e.select(e.Bracket(this=e.Concat(expressions=[col("a"), col("b")], coalesce=True), expressions=[e.Literal.number(1)])), "redshift", "postgres")
[gen(lambda: e.select(e.ConcatWs(expressions=x)), "redshift") for x in ([], [lit(",")], [lit(","), col("a"), col("b")])]
[gen(lambda: e.select(e.Filter(this=w(e.ArrayAgg(this=col("x"))), expression=e.Where(this=col("c")))), "spark", "hive", "redshift", "mysql", "tsql", "bigquery") for w in (lambda a: a, lambda a: e.IgnoreNulls(this=a), lambda a: e.IgnoreNulls(this=e.First(this=col("x"))))]
[gen(lambda: e.select(c(this=col("a"), expressions=[col("b")])), *many) for c in (e.Max, e.Min, e.Greatest, e.Least)]
[gen(lambda: e.select(e.Trim(this=col("a"), expression=lit("x"), collation=col("c"), position=q)), "tsql", "mysql", "postgres", "hive", "clickhouse", "trino", "oracle") for q in (None, "LEADING")]
[gen(lambda: e.select(e.Timestamp(this=col("a"), zone=z)), *many) for z in (None, lit("UTC"))], gen(lambda: e.select(e.Timestamp()), "snowflake", "presto")
[gen(lambda: e.select(e.MonthsBetween(this=a, expression=b, uses_string_timezones=True)), *many) for a, b in ((lit("2020-01-01"), e.cast(col("x"), "text")), (col("a"), col("b")))]
[gen(lambda: e.select(e.ArrayFilter(this=col("a"), expression=x)), "postgres", "bigquery") for x in (e.GT(this=col("_u"), expression=e.Literal.number(1)), col("f"), e.Lambda(this=col("x"), expressions=[e.to_identifier("x")]), e.Lambda(this=col("x"), expressions=[e.var("x")]))]
[gen(lambda: e.select(e.ArrayRemove(this=col("a"), expression=x)), "postgres", "bigquery") for x in (e.Literal.number(1), col("b"))]
[gen(lambda: e.select(e.MakeInterval(year=v, day=e.Kwarg(this=e.var("day"), expression=lit("3")), hour=e.Literal.number(1))), "duckdb", "snowflake") for v in (col("y"), lit("2"))]
[gen(lambda: e.select(e.DatetimeAdd(this=lit("2020-01-01"), expression=e.Literal.number(1), unit=u)), *many) for u in (e.var("day"), col("u"), e.to_identifier("u"), e.WeekStart(this=e.var("monday")), None)]
[gen(lambda: e.select(c(this=lit("2020-01-01"), expression=e.Literal.number(1), unit=e.var("day"))), "presto", "mysql", "duckdb", "snowflake", "databricks") for c in (e.DateAdd, e.DateSub, e.TsOrDsAdd, e.TimestampAdd)]
[gen(lambda: e.select(c(this=col("a"), expression=col("b"), unit=u)), *many) for c in (e.DateDiff, e.TimestampTrunc, e.DateTrunc) for u in (e.var("day"), col("u"), e.to_identifier("month"), e.WeekStart(this=e.var("sunday")))]
[gen(lambda: e.select(e.GenerateSeries(start=e.Literal.number(1), end=col("n"), step=col("s"), is_end_exclusive=x)), "presto", "trino", "hive", "spark", "databricks") for x in (True, False)]
[gen(lambda: e.select(e.Explode(this=col("x"), alias=a)), "presto", "trino", "duckdb", "postgres") for a in (None, e.TableAlias())]
[gen(lambda: e.Lateral(this=c(this=col("x")), view=True, alias=a), "presto", "trino") for c in (e.Explode, e.Posexplode) for a in (None, e.TableAlias(this=e.to_identifier("t")), e.TableAlias(columns=[e.to_identifier("p"), e.to_identifier("v")]))]
[gen(lambda: e.select("*").from_("t").join(e.Lateral(this=e.Posexplode(this=col("x")), alias=e.TableAlias(this=e.to_identifier("u")), view=True)), "presto")]
[gen(lambda: e.select(e.TimeToStr(this=col("a"), format=lit(f))), *many) for f in ("", "%Y")]
[gen(lambda: e.select(c(this=col("a"), format=lit(""))), *many) for c in (e.StrToTime, e.StrToDate, e.UnixToStr, e.StrToUnix)]
[err(lambda: p(s, read=r).sql(w)) for r, w, s in (("redshift", "duckdb", "SELECT DATEADD(day, 1, x, 'UTC')"), ("databricks", "spark", "SELECT DATEADD(day, 1, x, 'UTC')"), ("spark", "duckdb", "SELECT date_add(x, 1, 2, 'UTC')"), ("", "", "SELECT x:a[99999999999999999999]"))]
[err(lambda: repr(p(s, read=r))) for r in ("spark", "databricks", "hive") for s in ("SELECT DATEDIFF(day, a, b, 'UTC')", "SELECT DATEADD(day, 1, x, 'UTC')", "SELECT TIMESTAMPDIFF(day, a, b, 'x')", "SELECT TIMESTAMPADD(day, 1, b, 'x')")]
[err(lambda: repr(p("SELECT DATE_TRUNC(a, " + u + ")", read=r))) for r in ("bigquery", "snowflake") for u in ("ISOWEEK", "WEEK", "WEEK(TUESDAY)", "MONTH")]
"""


ISO_AND_SETTINGS = """
import random
r = random.Random(0)
heads = ("2024", "0001", "9999", "0000")
dates = ["-01-02", "0102", "-W01-1", "W011", "-W01", "W01", "-W53-7", "W537", "-13-01", "-02-30", "-W011", "-W0110", "W0111", "W01111", "-W01-11"]
times = ["", "T10", "T10:11", "T10:11:12", "T101112", "T1011", " 10:11:12.5", "T10:11:12,123456789", "T10:11:12.1234567x", "T101112123", "T10:11:12:123"]
zones = ["", "Z", "+01", "+01:00", "-0100", "+010000", "+01:00:00", "+01:00:00.5", "+0100005", "+01:00:00:5", "+24:00", "+01x", "+0100x", "+01:0000", "Z0", "+", "+01\\x00", "+01.5"]
texts = [h + d + t + z for h in heads[:1] for d in dates for t in times for z in zones]
texts += [h + d for h in heads for d in dates]
texts += ["".join(r.choice("0123456789-W:T.,+Z é\\x00") for _ in range(r.randint(6, 24))) for _ in range(4000)]
texts += [(lambda s, i: s[:i] + r.choice("0123456789-W:T.,+Z é\\x00") + s[i + r.randint(0, 1):])(r.choice(texts[:2000]), r.randint(0, 20)) for _ in range(6000)]
"".join("01"[helper.is_iso_datetime(s)] for s in texts)
"".join("01"[helper.is_iso_date(s)] for s in texts)
def message(f):
    try:
        return str(f())
    except Exception as error:
        return "raised " + str(error)
[message(lambda: type(sg.Dialect.get_or_raise(s)).__name__) for s in ("tsq", "postgre", "spark3", "bigquer", "duck", "presot", "sql", "x" * 250, "mysql, normalisation_strategy=x", "snowflake, versio=1")]
settings = ("mysql, normalization_strategy=a=b", "mysql, normalization_strategy=a, normalization_strategy=case_sensitive", "databricks, variant_extract_is_json_extract=a=b", "databricks, variant_extract_is_json_extract=abc", "databricks, variant_extract_is_json_extract=false", "databricks")
[err(lambda: sg.Dialect.get_or_raise(s).settings) for s in settings]
[err(lambda: p("SELECT c:a.b, CAST(c:d AS STRING)", read=s).sql(s)) for s in settings if s.startswith("databricks")]
[message(lambda: sg.parse_one("SELECT (", into=k)) for k in ([e.Select, e.From], (e.Select, e.From))]
[err(lambda: sg.parse_one(s).sql()) for s in ("", ";", "SELECT 1; SELECT 2")]
"""


SHAPES = """
def run(name, node, dialect=""):
    found = err(lambda: getattr(transforms, name)(node))
    return found if str(found).startswith("raised") else err(lambda: (repr(found), found.sql(dialect)))
def lit(n): return exp.Literal.number(n)
def tree(sql, read="", kind=None, key=None, value=None):
    x = p(sql, read=read)
    if kind: x.find(kind).set(key, value)
    return x
run("unnest_generate_series", exp.Alias(this=exp.GenerateSeries(start=lit(1), end=lit(2)), alias=exp.to_identifier("a")))
run("eliminate_distinct_on", tree("SELECT DISTINCT ON (a) b FROM t", "postgres", exp.Distinct, "on", exp.column("a")))
run("remove_within_group_for_percentiles", exp.WithinGroup(this=exp.PercentileCont(this=lit(0.5))))
run("remove_within_group_for_percentiles", exp.WithinGroup(this=exp.PercentileCont(), expression=exp.Order(expressions=[exp.Ordered(this=exp.column("a"))])))
run("eliminate_semi_and_anti_joins", exp.select("a").from_("t").join(exp.Join(kind="semi", on=exp.true())))
run("move_ctes_to_top_level", exp.Select(expressions=[exp.Exists(this=exp.CTE(this=p("WITH a AS (WITH b AS (SELECT 1) SELECT * FROM b) SELECT * FROM a"), alias=exp.TableAlias(this=exp.to_identifier("z"))))]))
run("unnest_to_explode", exp.select(exp.Explode(this=exp.cast("x", "map<int, int>"))))
run("explode_projection_to_unnest", exp.select("1"))
[run("eliminate_join_marks", tree(s, "oracle"), "oracle") for s in ("SELECT * FROM a, b, c CROSS JOIN d WHERE a.x = b.x (+) AND c.y = 1", "SELECT * FROM a, b WHERE (a.x = b.x (+)) AND (a.y = b.y (+))", "SELECT * FROM a, b WHERE a.x = b.x (+) OR a.y = 1", "SELECT * FROM a, b WHERE NOT a.x = b.x (+)", "SELECT * FROM a, b WHERE a.x = b.x (+) AND ((a.y = b.y (+)))")]
[run("eliminate_window_clause", tree(s)) for s in ("SELECT SUM(a) OVER (w ORDER BY b) FROM t WINDOW v AS (PARTITION BY c)", "SELECT SUM(a) OVER (w ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t WINDOW w AS (PARTITION BY c ORDER BY d)")]
[run("struct_kv_to_alias", tree(s, "bigquery"), "bigquery") for s in ("SELECT CAST(STRUCT(1, 2) AS STRUCT<a INT64>)", "SELECT STRUCT(1 AS a, 2)")]
[helper.merge_ranges(r) for r in ([(0, 5), (1, 2)], [(1, 2), (0, 5)], [(0, 1), (1, 1)])]
[helper.is_iso_datetime(s) for s in ("2023", "2023-W01-", "2023-W01", "2023-W0")], [helper.is_iso_date(s) for s in ("2023", "2023-W01-")]
[err(lambda: sorted(sg.Dialect.get_or_raise(s).settings.items())) for s in ("presto, variant_extract_is_json_extract=a, variant_extract_is_json_extract=b", "mysql, version=1, version=2")]
[p("SELECT x:y", read="snowflake").sql("presto, variant_extract_is_json_extract" + v) for v in ("", "=true", "=false", "=1", "=x")]
"""


class TestHelpers(Differences, unittest.TestCase):
    def test_iso_dates_and_settings(self):
        Cases.check_all(self, ISO_AND_SETTINGS)


    def test_generator_edges(self):
        Cases.check_all(self, GENERATOR_EDGES)


    def test_transform_edges(self):
        Cases.check_all(self, TRANSFORM_EDGES)

    def test_shapes(self):
        Cases.check_all(self, SHAPES)


    def test_helper(self):
        for name, calls in HELPERS.items():
            for args in calls:
                expected, got = outcome(helper, "sqlglot", name, args), outcome(helper, "ferrosql", name, args)
                self.check((name, args), expected, got)

    def test_transforms(self):
        for name in TRANSFORMS:
            for sql in SQL:
                for read in ("", "hive", "presto"):
                    expected = outcome(transformed, "sqlglot", name, sql, read)
                    got = outcome(transformed, "ferrosql", name, sql, read)
                    self.check((name, sql, read), expected, got)

    def test_custom_generator(self):
        for sql in ("SELECT a, 1, 'x'", "SELECT a + b", "SELECT a / b", "SELECT a * b", "SELECT -a", "SELECT a - b"):
            expected, got = outcome(custom, "sqlglot", sql), outcome(custom, "ferrosql", sql)
            self.check(sql, expected, got)


class TestWhereSqlglotCrashes(unittest.TestCase):
    """Inputs sqlglot answers with an internal error: ferrosql must still return or raise."""

    def test_transforms_return_a_tree(self):
        parse, exp, transforms = ferrosql.parse_one, ferrosql.expressions, ferrosql.transforms
        qualified = parse("SELECT a FROM t QUALIFY x = 1")
        for value in ("x", True):
            tree = qualified.copy()
            tree.set("qualify", value)
            self.assertIsInstance(transforms.eliminate_qualify(tree), exp.Select)
        for kind, key, name, sql in (
            (exp.Qualify, "this", "eliminate_qualify", "SELECT a FROM t QUALIFY x = 1"),
            (exp.Any, "this", "any_to_exists", "SELECT x = ANY(y) FROM t"),
        ):
            tree = parse(sql)
            tree.find(kind).set(key, None)
            self.assertIsInstance(getattr(transforms, name)(tree), exp.Select)
        tree = parse("SELECT EXPLODE(x) FROM t")
        tree.find(exp.Explode).set("this", None)
        self.assertIsInstance(transforms.explode_projection_to_unnest()(tree), exp.Select)
        tree = parse("SELECT * FROM a FULL JOIN b USING (x)")
        tree.set("from_", None)
        self.assertIsInstance(transforms.eliminate_full_outer_join(tree), exp.Select)

    def test_generator_raises(self):
        exp = ferrosql.expressions
        column = exp.column("a")
        lateral = exp.Lateral(this=exp.Posexplode(this=column.copy()), view=True, alias=exp.TableAlias())
        for node, dialect in (
            (exp.select(exp.Concat(expressions=[])), "redshift"),
            (exp.select(exp.ConcatWs(expressions=[])), "redshift"),
            (lateral, "presto"),
        ):
            with self.subTest(node=repr(node)), self.assertRaises(ValueError):
                node.sql(dialect)

    def test_interval_parts_that_are_not_nodes(self):
        exp = ferrosql.expressions
        interval = exp.MakeInterval(year=5, day=exp.Kwarg(this=exp.var("day")), hour=exp.Literal.number(1))
        self.assertEqual(exp.select(interval).sql("duckdb"), "SELECT INTERVAL '1 hour'")


if __name__ == "__main__":
    unittest.main()
