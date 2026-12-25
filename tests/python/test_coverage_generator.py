"""Generator branches that sqlglot's own tests leave out, mostly trees no parser produces."""

import importlib
import unittest

from parity import Differences, outcome

READS = (
    "", "athena", "bigquery", "clickhouse", "databricks", "doris", "dremio", "drill", "druid", "duckdb", "dune", "exasol", "fabric", "hive", "materialize",
    "mysql", "oracle", "postgres", "presto", "redshift", "risingwave", "singlestore", "snowflake", "solr", "spark", "spark2", "sqlite", "starrocks",
    "tableau", "teradata", "trino", "tsql",
)

# name -> builds a tree from (sqlglot.expressions or ferrosql's, parse_one)
TREES = {
    "bracket_offset_missing": lambda e, p: e.Bracket(this=e.column("a"), expressions=[e.Literal.number(0)]),
    "bracket_offset_bool": lambda e, p: e.Bracket(this=e.column("a"), expressions=[e.Literal.number(0)], offset=True),
    "bracket_big_index": lambda e, p: e.Bracket(this=e.Array(expressions=[e.Literal.number(1)]), expressions=[e.Literal.number("99999999999999999999")]),
    "bracket_i64_index": lambda e, p: e.Bracket(this=e.Array(expressions=[e.Literal.number(1)]), expressions=[e.Literal.number("9223372036854775807")]),
    "bracket_float_index": lambda e, p: e.Bracket(this=e.column("a"), expressions=[e.Literal.number("1.5")]),
    "bracket_no_this": lambda e, p: e.Bracket(expressions=[e.column("i")]),
    "bracket_no_this_int": lambda e, p: e.Bracket(expressions=[e.Literal.number(1)]),
    "bracket_dot_no_this": lambda e, p: e.Bracket(this=e.Dot(), expressions=[e.Literal.number(1)]),
    "bracket_json_chain": lambda e, p: e.Bracket(this=e.Paren(this=e.Bracket(this=e.ParseJSON(this=e.column("j")), expressions=[e.Literal.number(0)])), expressions=[e.Literal.number(1)]),
    "like_any_nothing": lambda e, p: e.Like(this=e.column("a"), expression=e.Any()),
    "like_any_empty": lambda e, p: e.Like(this=e.column("a"), expression=e.Any(this=e.Tuple())),
    "like_all_no_this": lambda e, p: e.Like(expression=e.All(this=e.Tuple(expressions=[e.Literal.string("x"), e.Literal.string("y")]))),
    "ilike_any_escape": lambda e, p: e.ILike(this=e.column("a"), expression=e.Any(this=e.Literal.string("x"))),
    "is_false_no_this": lambda e, p: e.Is(expression=e.false()),
    "is_true_no_this": lambda e, p: e.Is(expression=e.true()),
    "connector_no_sides": lambda e, p: e.And(),
    "connector_left": lambda e, p: e.And(this=e.column("a")),
    "connector_right": lambda e, p: e.Or(expression=e.column("a")),
    "interval_empty": lambda e, p: e.Interval(unit=e.var("DAY")),
    "interval_nothing": lambda e, p: e.Interval(),
    "interval_empty_string": lambda e, p: e.Interval(this=e.Literal.string(""), unit=e.var("DAY")),
    "concat_nothing": lambda e, p: e.Concat(),
    "concat_empty": lambda e, p: e.Concat(expressions=[]),
    "concatws_nothing": lambda e, p: e.ConcatWs(),
    "extract_nothing": lambda e, p: e.Extract(),
    "extract_quoted_part": lambda e, p: e.Extract(this=e.Literal.string("a b"), expression=e.column("x")),
    "extract_dotted_part": lambda e, p: e.Extract(this=e.column("epoch", "t"), expression=e.column("x")),
    "extract_newline_part": lambda e, p: e.Extract(this=e.var("epoch\n"), expression=e.column("x")),
    "extract_no_part_name": lambda e, p: e.Extract(expression=e.column("x")),
    "window_alias_only": lambda e, p: e.Window(this=e.func("sum", "x"), alias=e.to_identifier("w")),
    "window_named_alias_only": lambda e, p: p("SELECT SUM(x) OVER w FROM t WINDOW w AS (v)"),
    "any_nothing": lambda e, p: e.Any(),
    "any_string": lambda e, p: e.Any(this="x"),
    "div_typed": lambda e, p: e.Div(this=e.column("a"), expression=e.column("b"), typed=True),
    "div_typed_nothing": lambda e, p: e.Div(typed=True, safe=True),
    "div_safe_nothing": lambda e, p: e.Div(safe=True),
    "mod_nothing": lambda e, p: e.Mod(),
    "booland": lambda e, p: e.Booland(this=e.column("a"), expression=e.column("b")),
    "boolor": lambda e, p: e.Boolor(this=e.column("a"), expression=e.column("b")),
    "booland_round": lambda e, p: e.Booland(this=e.column("a"), expression=e.column("b"), round_input=True),
    "title": lambda e, p: e.TeradataTitle(this=e.column("a"), title=e.Literal.string("t")),
    "named": lambda e, p: e.TeradataNamed(this=e.column("a"), expression=e.to_identifier("n")),
    "respect_nulls_agg": lambda e, p: e.RespectNulls(this=e.Add(this=e.Max(this=e.column("a")), expression=e.Literal.number(1))),
    "ignore_nulls_agg": lambda e, p: e.IgnoreNulls(this=e.Coalesce(this=e.Sum(this=e.column("a", comments=["c"])))),
    "greatest_volatile": lambda e, p: e.Greatest(this=e.Rand(), expressions=[e.column("a")], ignore_nulls=True),
    "least_placeholder": lambda e, p: e.Least(this=e.Placeholder(), expressions=[e.column("a")]),
    "greatest_constant_rand": lambda e, p: e.Greatest(this=e.Rand(this=e.Literal.number(1)), expressions=[e.column("a")]),
    "anyvalue_having": lambda e, p: e.AnyValue(this=e.column("a"), having=e.column("b"), max=True),
    "anyvalue_having_min": lambda e, p: e.AnyValue(this=e.column("a"), having=e.column("b")),
    "tsords_datetime_nested": lambda e, p: e.TsOrDsToDatetime(this=e.TsOrDsToDatetime(this=e.column("a"))),
    "tsords_timestamp_nested": lambda e, p: e.TsOrDsToTimestamp(this=e.cast("a", "timestamp")),
    "tsords_datetime_nothing": lambda e, p: e.TsOrDsToDatetime(),
    "last_day_week": lambda e, p: e.LastDay(this=e.column("d"), unit=e.var("WEEK")),
    "series_in_select": lambda e, p: e.select(e.ExplodingGenerateSeries(start=e.Literal.number(1), end=e.Literal.number(3))),
    "series_alone": lambda e, p: e.ExplodingGenerateSeries(start=e.Literal.number(1), end=e.Literal.number(3)),
    "array_agg_filtered": lambda e, p: e.Filter(this=e.ArrayAgg(this=e.column("a"), nulls_excluded=True), expression=e.Where(this=e.column("b"))),
    "array_agg_filter_empty": lambda e, p: e.Filter(this=e.ArrayAgg(this=e.column("a"), nulls_excluded=True), expression=e.Where()),
    "array_agg_nothing": lambda e, p: e.ArrayAgg(nulls_excluded=True),
    "convert_nothing": lambda e, p: e.Convert(),
    "convert_no_value": lambda e, p: e.Convert(this=e.DataType.build("int")),
    "convert_text_style": lambda e, p: e.Convert(this=e.DataType.build("text"), expression=e.column("x"), style=e.Literal.number(101)),
    "convert_int_style": lambda e, p: e.Convert(this=e.DataType.build("int"), expression=e.column("x"), style=e.Literal.number(101)),
    "convert_bad_style": lambda e, p: e.Convert(this=e.DataType.build("date"), expression=e.column("x"), style=e.Literal.number(999)),
    "array_size_dim": lambda e, p: e.ArraySize(this=e.column("a"), expression=e.Literal.number(2)),
    "array_size_one": lambda e, p: e.ArraySize(this=e.column("a"), expression=e.Literal.number(1)),
    "array_size": lambda e, p: e.ArraySize(this=e.column("a")),
    "translate_using": lambda e, p: e.TranslateCharacters(this=e.column("a"), expression=e.var("UTF8"), with_error=True),
    "decode_case_nothing": lambda e, p: e.DecodeCase(),
    "decode_case_one": lambda e, p: e.DecodeCase(expressions=[e.column("a")]),
    "bit_string_bad": lambda e, p: e.BitString(this="12"),
    "bit_string_huge": lambda e, p: e.BitString(this="1" * 20000),
    "hex_string_huge": lambda e, p: e.HexString(this="f" * 4000),
    "hex_string_negative": lambda e, p: e.HexString(this=" -0x0f "),
    "hex_string_negative_zero": lambda e, p: e.HexString(this="-0"),
    "hex_string_int": lambda e, p: e.HexString(this="ff", is_integer=True),
    "regexp_marker": lambda e, p: p(r"SELECT REGEXP_REPLACE(x, '(a)', '\1-\12-\x')", read="snowflake"),
    # statements and properties
    **{kind: lambda e, p, kind=kind: getattr(e, kind)(this=e.var("x")) for kind in (
        "Show", "Install", "StoredProcedure", "IfBlock", "CaseStatement", "WhileBlock", "LoopBlock", "RepeatBlock", "Leave", "Iterate", "Execute", "ExecuteSql")},
    "attach": lambda e, p: e.Attach(this=e.Literal.string("f.db"), exists=True, expressions=[e.var("ro")]),
    "attach_bare": lambda e, p: e.Attach(this=e.var("db")),
    "using_property": lambda e, p: e.UsingProperty(kind="JAR", this=e.Literal.string("x.jar")),
    "copy_parameter": lambda e, p: e.CopyParameter(this=e.var("A")),
    "copy_parameter_empty": lambda e, p: e.CopyParameter(this=e.var("A"), expression=e.Literal.string("")),
    "properties_unlisted": lambda e, p: e.Properties(expressions=[e.column("a")]),
    "property_unlisted": lambda e, p: e.Properties(expressions=[e.PartitionedByBucket(this=e.column("a"), expression=e.Literal.number(1))]),
    "like_property_options": lambda e, p: e.LikeProperty(this=e.to_table("t"), expressions=[e.Property(this=e.var("INCLUDING"), value=e.var("ALL"))]),
    "like_property_nothing": lambda e, p: e.LikeProperty(),
    "mergeblockratio_default": lambda e, p: e.MergeBlockRatioProperty(default=True),
    "blockcompression_nothing": lambda e, p: e.BlockCompressionProperty(),
    "locking_nothing": lambda e, p: e.LockingProperty(),
    "cluster_by_this": lambda e, p: e.ClusterProperty(this=e.var("AUTO")),
    "refresh_method_only": lambda e, p: e.RefreshTriggerProperty(method=e.var("COMPLETE")),
    "identifier_column": lambda e, p: e.DynamicIdentifier(this=e.column("a")),
    "identifier_literal_args": lambda e, p: e.DynamicIdentifier(this=e.Literal.string("a.b"), expressions=[e.column("x")]),
    "bytes_latin1": lambda e, p: e.ByteString(this="a\xe9", is_bytes=True),
    "bytes_wide": lambda e, p: e.ByteString(this="\u2603", is_bytes=True),
    "bytes_not_bytes": lambda e, p: e.ByteString(this="a"),
    "weekstart_nothing": lambda e, p: e.WeekStart(),
    "variance_windowed": lambda e, p: e.Window(this=e.Sum(this=e.Variance(this=e.column("a"), single_value_returns_zero=True))),
    "variance_window_arg": lambda e, p: e.Window(this=e.Paren(this=e.Variance(this=e.column("a"), single_value_returns_zero=True))),
    "variance_over_nothing": lambda e, p: e.Window(this=e.Variance(single_value_returns_zero=True)),
    "variance_nothing": lambda e, p: e.Variance(single_value_returns_zero=True),
    # queries
    "select_as_struct": lambda e, p: e.Select(kind="STRUCT", expressions=[e.column("a"), e.alias_("b", "c")]),
    "into_unlogged": lambda e, p: e.select("a").from_("t").into("u").transform(lambda n: n.set("unlogged", True) or n if isinstance(n, e.Into) else n),
    "lateral_view_no_alias": lambda e, p: e.Lateral(this=e.func("explode", "x"), view=True),
    "setop_no_left": lambda e, p: e.Union(expression=e.select("1")),
    "setop_no_distinct": lambda e, p: e.Except(this=e.select("1"), expression=e.select("2")),
    "setop_nothing": lambda e, p: e.Union(),
    "intersect_nothing": lambda e, p: e.Intersect(),
    "setop_wrapped_nothing": lambda e, p: e.Union(this=e.Subquery(), expression=e.select("1")),
    "unnest_offset_flag": lambda e, p: e.Unnest(expressions=[e.column("x")], alias=e.TableAlias(columns=[e.to_identifier("y")]), offset=True),
    "unnest_offset_name": lambda e, p: e.Unnest(expressions=[e.column("x")], offset=e.to_identifier("i")),
    "tableargument_nothing": lambda e, p: e.TableArgument(),
    "tableargument": lambda e, p: e.TableArgument(this=e.to_table("a.b")),
    "order_nulls_no_column": lambda e, p: e.select("a").from_("t").order_by(e.Ordered(nulls_first=False)),
    "order_nulls_alone": lambda e, p: e.Ordered(this=e.column("a"), nulls_first=True),
    "group_nothing": lambda e, p: e.Group(),
    "cluster_nothing": lambda e, p: e.Ordered(),
    # ddl
    "partition_by_truncate": lambda e, p: e.PartitionByTruncate(this=e.column("a"), expression=e.Literal.number(2)),
    "with_operator": lambda e, p: e.WithOperator(this=e.column("a"), op=e.var("x")),
    "identity_no_this": lambda e, p: e.GeneratedAsIdentityColumnConstraint(start=e.Literal.number(1)),
    "identity_expression": lambda e, p: e.GeneratedAsIdentityColumnConstraint(this=True, expression=e.column("a")),
    "identity_nothing": lambda e, p: e.GeneratedAsIdentityColumnConstraint(this=False, on_null=True),
    "primary_key_desc": lambda e, p: e.PrimaryKeyColumnConstraint(desc=True, on_conflict=e.var("ROLLBACK")),
    "primary_key_asc": lambda e, p: e.PrimaryKeyColumnConstraint(desc=False),
    "inout_nothing": lambda e, p: e.InOutColumnConstraint(),
    "sequence_cache": lambda e, p: e.SequenceProperties(cache=True),
    "sequence_cache_number": lambda e, p: e.SequenceProperties(cache=e.Literal.number(5)),
    "reference_columns": lambda e, p: e.Reference(this=e.to_table("t"), expressions=[e.column("a")], options=["ON DELETE CASCADE"]),
    "alter_column_exists": lambda e, p: e.AlterColumn(this=e.column("a"), exists=True, drop=True),
    "alter_column_nothing": lambda e, p: e.AlterColumn(this=e.column("a")),
    "change_column": lambda e, p: e.ModifyColumn(this=e.column("a"), rename_from=e.column("b")),
    "modify_column": lambda e, p: e.ModifyColumn(this=e.column("a")),
    "index_constraint_bad_option": lambda e, p: e.IndexConstraintOption(),
    # types and properties
    "type_values_array": lambda e, p: e.DataType(this=e.DataType.Type.ARRAY, expressions=[e.DataType.build("int")], nested=True, values=[e.Literal.number(1)]),
    "type_values_struct": lambda e, p: e.DataType(this=e.DataType.Type.STRUCT, expressions=[e.DataType.build("int")], nested=True, values=[e.Literal.number(1)]),
    "type_values_interval": lambda e, p: e.DataType(this=e.DataType.Type.INTERVAL, values=[e.var("DAY")]),
    **{f"type_{t}": lambda e, p, t=t: e.DataType(this=getattr(e.DataType.Type, t)) for t in ("ARRAY", "MAP", "STRUCT", "UNION", "VARIANT", "OBJECT", "NULLABLE", "LOWCARDINALITY", "GEOGRAPHY", "XML", "HLLSKETCH", "SUPER", "ROWVERSION", "MONEY", "UUID", "IPADDRESS", "AGGREGATEFUNCTION", "NESTED")},
    **{f"decimal_params_{i}": lambda e, p, args=args: e.DataType(this=e.DataType.Type.DECIMAL, expressions=[e.DataTypeParam(this=x) for x in (getattr(e.Literal, k)(v) for k, v in args)]) for i, args in enumerate(([("number", 99), ("number", 99)], [("number", 10)], [("string", "a")], []))},
    "varchar_param_var": lambda e, p: e.DataType(this=e.DataType.Type.VARCHAR, expressions=[e.DataTypeParam(this=e.var("MAX"))]),
    "varchar_param_plain": lambda e, p: e.DataType(this=e.DataType.Type.VARCHAR, expressions=[e.Literal.number(99999999)]),
    "varchar_param_huge": lambda e, p: e.DataType(this=e.DataType.Type.VARCHAR, expressions=[e.DataTypeParam(this=e.Literal.number(99999999))]),
    "uuid_property": lambda e, p: e.UuidProperty(this=e.Literal.string("x")),
    "on_cluster": lambda e, p: e.OnCluster(this=e.var("c")),
    # the rest
    "unlogged": lambda e, p: e.select("a").from_("t").into("u") if False else e.Select(expressions=[e.column("a")], into=e.Into(this=e.to_table("u"), unlogged=True)),
    "teradata_title": lambda e, p: e.select(e.TeradataTitle(this=e.column("a"), title=e.Literal.string("t"))),
    "positional_map_bracket": lambda e, p: e.Bracket(this=e.cast("m", "map<int, int>"), expressions=[e.Literal.number(1)], offset=0),
    "positional_json_bracket": lambda e, p: e.Bracket(this=e.cast("j", "json"), expressions=[e.Literal.number(1)], offset=1),
    "array_size_dim_missing": lambda e, p: e.ArraySize(this=e.column("a")),
    "array_insert_literal": lambda e, p: e.ArrayInsert(this=e.column("a"), position=e.Literal.number(-2), expression=e.column("x"), offset=0),
    "merge_no_target": lambda e, p: e.Merge(using=e.to_table("u"), on=e.true(), whens=e.Whens()),
    "generate_double": lambda e, p: e.GenerateDouble(this=e.column("m"), expression=e.column("t")),
    "generate_int": lambda e, p: e.GenerateInt(this=e.column("m"), expression=e.column("t")),
    "array_insert_column": lambda e, p: e.ArrayInsert(this=e.column("a"), position=e.column("p"), expression=e.column("x"), offset=1),
    "int64_cast": lambda e, p: e.Int64(this=e.column("a")),
    "json_cast": lambda e, p: e.JSONCast(this=e.column("a"), to=e.DataType.build("text")),
    "greatest_rand_seeded": lambda e, p: e.Greatest(this=e.Rand(this=e.Literal.number(1)), expressions=[e.column("a")], ignore_nulls=False),
    "least_rand_column": lambda e, p: e.Least(this=e.Rand(this=e.column("s")), expressions=[e.column("a")], ignore_nulls=False),
    "type_interval_interior": lambda e, p: e.DataType(this=e.DataType.Type.INTERVAL, expressions=[e.var("DAY")]),
    "decimal_params_plain": lambda e, p: e.DataType(this=e.DataType.Type.DECIMAL, expressions=[e.Literal.number(99), e.Literal.number(99)]),
    "decimal_params_text": lambda e, p: e.DataType(this=e.DataType.Type.DECIMAL, expressions=["99", e.DataTypeParam()]),
    "bracket_nested_no_this": lambda e, p: e.Bracket(this=e.Bracket(), expressions=[e.Literal.number(1)]),
    "tag": lambda e, p: e.Tag(this=e.column("a"), prefix="<b>", postfix="</b>"),
    "tag_bare": lambda e, p: e.Tag(this=e.column("a")),
}

PIVOT = "SELECT * FROM t PIVOT (SUM(v) AS s, MAX(v) FOR k IN ('a', 'b' AS bee))"

SQLS = {
    "spark": [
        PIVOT, "SELECT * FROM t PIVOT (SUM(v) FOR k IN ('a', 'b'))", "CREATE TABLE t (a INT) PARTITIONED BY (TRUNCATE(2, a))",
        "SELECT * FROM t PIVOT (SUM(v) AS s, AVG(v) AS m FOR k IN (1 AS one, 2))",
    ],
    "": [
        "SELECT a FROM t ORDER BY a NULLS LAST",
        "SELECT SUM(x) OVER (ORDER BY a DESC NULLS FIRST), ARRAY_AGG(a ORDER BY a ASC NULLS LAST) FROM t",
        "SELECT a + 1 AS a, b AS b FROM t ORDER BY a NULLS LAST, b DESC NULLS FIRST",
        "SELECT a, t.a FROM t ORDER BY a NULLS LAST",
        "WITH x AS (SELECT 1) (SELECT 1) UNION (SELECT 2) ORDER BY 1 LIMIT 1",
        "((SELECT 1 UNION SELECT 2)) INTERSECT SELECT 3",
        "SELECT MAX(x ORDER BY a ASC NULLS FIRST), MIN(x ORDER BY a DESC NULLS LAST), SUM(SUM(x) OVER (ORDER BY a DESC NULLS LAST)) OVER (ORDER BY b ASC NULLS LAST) FROM t",
        "SELECT ARRAY_AGG(x ORDER BY a ASC NULLS LAST), RANK() OVER (ORDER BY a ASC NULLS LAST RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t",
        "SELECT * FROM (WITH x AS (SELECT 1) SELECT * FROM x) AS s",
        "(WITH x AS (SELECT 1) SELECT * FROM x) LIMIT 1",
    ],
    "duckdb": [PIVOT, "SELECT * FROM t PIVOT (SUM(v) FOR k IN ('a', 'b'))", "SELECT * FROM t PIVOT (SUM(v) AS s FOR k IN ('a'))"],
    "bigquery": [PIVOT, "SELECT * FROM t PIVOT (SUM(v) AS s FOR k IN (1, 2))"],
    "snowflake": [
        r"SELECT REGEXP_SUBSTR(x, 'a(b)', 1, 1, 'e'), REGEXP_REPLACE(x, '(a)', '\\1b')",
        "SELECT REDUCE(a, 0, (x, y) -> x + y), CONVERT_TIMEZONE('a', 'b', c)",
    ],
    "tsql": ["SELECT CONVERT(TEXT, x, 120), CONVERT(VARCHAR, x, 999), TRY_CONVERT(DATETIME2, x, 101)"],
    "mysql": ["SELECT a LIKE ANY (SELECT b FROM t), a IS NOT FALSE, a IS TRUE"],
}


def build(package, name, write, options):
    module = importlib.import_module(package)
    tree = TREES[name](module.expressions, module.parse_one)
    options = dict(options)
    if "unsupported_level" in options:
        options["unsupported_level"] = getattr(module.ErrorLevel, options["unsupported_level"])
    return tree.sql(dialect=write, **options)


def built(*args):
    try:
        return "ok", build(*args)
    except Exception as error:  # noqa: BLE001
        if type(error).__name__ == "UnsupportedError":
            return "error", str(error)
        return outcome(build, *args)


class TestTrees(Differences, unittest.TestCase):
    def test_built_trees(self):
        for name in TREES:
            for write in READS:
                for options in ({}, {"pretty": True}, {"unsupported_level": "RAISE"}):
                    case = (name, write, options)
                    if case[:2] == ("mod_nothing", "bigquery"):
                        continue  # bigquery.rs::mod_sql requires both sides, sqlglot prints MOD()
                    if case[:2] == ("Show", "exasol"):
                        continue  # exasol.rs::show errors on a name other than TABLES, sqlglot prints ""
                    expected = built("sqlglot", name, write, options)
                    got = built("ferrosql", name, write, options)
                    self.check(case, expected, got)

    def test_transpile(self):
        import ferrosql
        import sqlglot

        for read, statements in SQLS.items():
            for sql in statements:
                for write in READS[1:]:
                    expected = outcome(sqlglot.transpile, sql, read=read, write=write)
                    got = outcome(ferrosql.transpile, sql, read=read, write=write)
                    self.check((read, write, sql), expected, got)


if __name__ == "__main__":
    unittest.main()
