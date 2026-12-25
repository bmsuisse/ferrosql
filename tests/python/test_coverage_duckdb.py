"""Transpiling to DuckDB: branches of sqlglot/generators/duckdb.py that its own tests leave out."""

import importlib
import unittest

from parity import Differences, ferrosql, outcome, sqlglot

CASES = {
    "snowflake": [
        "SELECT LEVEL, name FROM emp START WITH mgr IS NULL CONNECT BY mgr = PRIOR id",
        "SELECT *, CONNECT_BY_ROOT name AS r FROM emp START WITH id = 1 CONNECT BY PRIOR id = mgr",
        "SELECT id, LEVEL AS depth FROM emp WHERE a > 1 CONNECT BY NOCYCLE PRIOR id = mgr ORDER BY id",
        "WITH c AS (SELECT 1 AS id) SELECT id FROM c START WITH id = 1 CONNECT BY PRIOR id = id",
        "SELECT LEVEL FROM emp CONNECT BY LEVEL <= 3", "SELECT id FROM a JOIN b ON 1 CONNECT BY PRIOR id = p",
        "SELECT BIT_LENGTH(x), BIT_LENGTH(X'AB'), BIT_LENGTH(TO_BINARY(x))", "SELECT COMPRESS(x, 'snappy')",
        "SELECT ENCRYPT(a, b), ENCRYPT_RAW(a, b, c), DECRYPT(a, b), DECRYPT_RAW(a, b, c)", "SELECT PARSE_URL(u), PARSE_IP(i, 'INET')",
        "SELECT DECOMPRESS_STRING(x, 'zstd'), DECOMPRESS_BINARY(x, 'zstd')", "SELECT TRY_DECRYPT(a, b)", "SELECT GET_IGNORE_CASE(o, 'k')",
        "SELECT REDUCE(a, 0, (acc, x) -> acc + x), REDUCE(a, 0, (acc, x) -> acc + x, acc -> acc)", "SELECT RTRIMMED_LENGTH(x)",
        "SELECT TO_DATE(x), TO_DATE(x, 'yyyy-mm-dd'), TRY_TO_DATE(x), TRY_TO_DATE(x, 'DD/MM/YYYY'), TO_DATE(1700000000), TO_DATE('1700000000')",
        "SELECT TO_TIME(x), TRY_TO_TIME(x, 'HH24:MI'), TO_TIMESTAMP(x, 3), TRY_TO_TIMESTAMP(x)", "SELECT TO_TIMESTAMP_TZ(x), TO_TIMESTAMP_LTZ(x), TO_TIMESTAMP_NTZ(x, 'yyyy')",
        "SELECT CAST(x AS INTERVAL HOUR), TRY_CAST(x AS INTERVAL HOUR), TRY_CAST(x AS INTERVAL HOUR TO MINUTE)",
        "SELECT SEQ1(), SEQ2(1), SEQ4(0), SEQ8() FROM t", "SELECT 1 WHERE SEQ4() > 1", "WITH c AS (SELECT SEQ4() AS s) SELECT * FROM c",
        "SELECT * FROM TABLE(GENERATOR(TIMELIMIT => 5))", "SELECT * FROM TABLE(GENERATOR())", "SELECT SEQ4() FROM TABLE(GENERATOR(ROWCOUNT => 3, TIMELIMIT => 1))",
        "SELECT RANDSTR(5, 42), RANDSTR(5, RANDOM()), UNIFORM(1, 10, RANDOM()), NORMAL(0, 1, 7), ZIPF(1.5, 10, RANDOM(3))",
        "SELECT IFF(a, 1), ZEROIFNULL(x), NULLIFZERO(x), DIV0(a, b), DIV0NULL(a, b), SQUARE(x), BOOLOR(a, b), BOOLAND(a, b), BOOLXOR(a, b), BOOLNOT(a)",
        "SELECT REGEXP_INSTR(s, p, 1, 1, 1), REGEXP_INSTR(s, p, 1, 2, 1, 'i', 1)", "SELECT DATEDIFF(day, 'a:b', d), DATEDIFF(day, '10:00:00', d), DATEDIFF(day, '10:00:00+01:00', d)",
        "SELECT REGEXP_COUNT(s, p, 1, f), REGEXP_INSTR(s, p, 1, 1, 0, f), REGEXP_COUNT(s, p, 1, 'xzq'), REGEXP_SUBSTR_ALL(s, p, 1, 1, f), REGEXP_REPLACE(s, p, r, 1, 0, 'ie')",
        "SELECT X'AB' || X'CD' || X'EF', TO_BINARY(a) || b || TO_BINARY(c)",
        "SELECT ARRAY_CONSTRUCT_COMPACT(1, NULL), ARRAY_COMPACT(a), ARRAY_INSERT(a, -1, 2), ARRAY_REMOVE_AT(a, 0), ARRAYS_ZIP(a, b), ARRAY_EXCEPT(a, b), ARRAY_INTERSECTION(a, b)",
        "SELECT MONTHS_BETWEEN(a, b), NEXT_DAY(d, 'MO'), PREVIOUS_DAY(d, 'fri'), NEXT_DAY(d, x), LAST_DAY(d, 'week'), LAST_DAY(d, 'quarter'), LAST_DAY(d, 'year')",
        "SELECT DATE_FROM_PARTS(2020, 13, -1), TIME_FROM_PARTS(25, 0, 0, 5), TIMESTAMP_FROM_PARTS(2020, 1, 1, 0, 0, 0, 1, 'UTC'), TIMESTAMP_FROM_PARTS(d, t)",
    ],
    "bigquery": [
        "SELECT PARSE_DATETIME('%Y', x), PARSE_TIMESTAMP('%Y', x, 'UTC'), SAFE.PARSE_DATE('%Y%m%d', x), PARSE_TIME('%H', x)",
        "SELECT FARM_FINGERPRINT(x), SHA512(x), MD5(x), TO_CODE_POINTS(x), CODE_POINTS_TO_STRING(a), CODE_POINTS_TO_BYTES(a)",
        "SELECT JSON_KEYS(j, 2), JSON_REMOVE(j, '$.a'), JSON_SET(j, '$.a', 1), JSON_STRIP_NULLS(j), JSON_ARRAY_APPEND(j, '$', 1)",
        "SELECT TIMESTAMP_TRUNC(t, WEEK(MONDAY), 'America/Vancouver'), DATE_TRUNC(d, ISOWEEK), DATE_DIFF(a, b, WEEK(SUNDAY)), DATE_DIFF(a, b, ISOWEEK)",
        "SELECT GENERATE_TIMESTAMP_ARRAY(a, b, INTERVAL 1 DAY), GENERATE_DATE_ARRAY(a, b), APPROX_TOP_COUNT(x, 2), APPROX_QUANTILES(x, 4)",
        "SELECT APPROX_QUANTILES(x, 57), APPROX_QUANTILES(x, 73), APPROX_QUANTILES(x, 82), APPROX_QUANTILES(x, 97)",
    ],
    "spark": [
        "SELECT MAKE_INTERVAL(1, 2), MAKE_TIMESTAMP(1, 2, 3, 4, 5, 6, 'UTC'), NEXT_DAY(d, 'TU'), FROM_UTC_TIMESTAMP(t, 'z'), SPACE(3), OVERLAY(a PLACING b FROM 2 FOR 3)",
        "SELECT ARRAY_REPEAT(x, 3), ARRAY_POSITION(a, 1), SLICE(a, -2, 1), SORT_ARRAY(a, FALSE), MAP_FROM_ARRAYS(a, b), BOOL_OR(x), URL_ENCODE(u), URL_DECODE(u), FORMAT_NUMBER(x, 2)",
    ],
    "postgres": [
        "SELECT AGE(a, b), JUSTIFY_DAYS(i), ENCODE(x, 'hex'), GENERATE_SERIES(1, 3), x ~* 'a', OVERLAY(a PLACING b FROM 2)",
        "SELECT * FROM t FOR UPDATE", "SELECT * FROM (SELECT 1) AS s FOR SHARE NOWAIT",
    ],
}


class TestToDuckDB(Differences, unittest.TestCase):
    def test_transpile(self):
        for read, statements in CASES.items():
            for sql in statements:
                for write in ("duckdb", read):
                    for pretty in (False, True):
                        expected = outcome(sqlglot.transpile, sql, read=read, write=write, pretty=pretty)
                        got = outcome(ferrosql.transpile, sql, read=read, write=write, pretty=pretty)
                        self.check((read, write, pretty, sql), expected, got)


def col(e, name="x"):
    return e.column(name)


def num(e, value):
    return e.Literal.number(value)


def text(e, value):
    return e.Literal.string(value)


def typed(e, to, name="x"):
    return e.cast(name, to)


def typed_node(e, node):
    node.type = e.DataType.build("binary")
    return node


# Functions DuckDB only renames, which no tested dialect parses
RENAMED = (
    "ArraySum", "ArrayMax", "ArrayMin", "ArrayFilter", "Transform", "BitwiseCount", "CosineDistance", "EuclideanDistance",
    "CurrentVersion", "DayOfMonth", "DayOfWeekIso", "DayOfYear", "WeekOfYear", "HexDecodeString", "IsInf", "IsNan",
    "JSONBExists", "JSONBObjectAgg", "LogicalOr", "LogicalAnd", "PercentileCont", "PercentileDisc", "RegexpSplit", "TimeToUnix",
    "VariancePop", "DateBin", "Explode", "ArrayUnionAgg", "ApproxTopK", "Soundex", "Collation", "ByteLength", "DayNavigation",
)

# name -> a tree built from sqlglot.expressions or ferrosql's
TREES = {
    **{
        name: lambda e, name=name: getattr(e, name)(**{k: ([col(e, k)] if k == "expressions" else col(e, k)) for k in ("this", "expression") if k in getattr(e, name).arg_types})
        for name in RENAMED if name != "DayNavigation"
    },
    "regexp_flags_unknown": lambda e: e.RegexpLike(this=col(e), expression=text(e, "a"), flag=text(e, "zqi")),
    "regexp_flags_column": lambda e: e.RegexpLike(this=col(e), expression=text(e, "a"), flag=col(e, "f")),
    "byte_length_nothing": lambda e: e.ByteLength(),
    "byte_length_text": lambda e: e.ByteLength(this=typed(e, "text")),
    "octet_text": lambda e: e.ByteLength(this=text(e, "a")),
    "in_empty_unnest": lambda e: e.In(this=col(e), unnest=e.Unnest()),
    "extract_timestamptz": lambda e: e.Extract(this=e.var("hour"), expression=typed(e, "timestamptz")),
    "extract_nano_time": lambda e: e.Extract(this=e.var("nanosecond"), expression=typed(e, "time")),
    "extract_nano_timestamp": lambda e: e.Extract(this=e.var("nanosecond"), expression=typed(e, "timestamp")),
    "substring_zero_start": lambda e: e.Substring(this=col(e), start=num(e, 0), length=num(e, -1), zero_start=True),
    "collate_empty": lambda e: e.Collate(this=col(e), expression=text(e, "")),
    "collate_defaults": lambda e: e.Collate(this=col(e), expression=text(e, "cs-as")),
    "collate_specifiers": lambda e: e.Collate(this=col(e), expression=text(e, "en-ci-trim")),
    "chr_nothing": lambda e: e.Chr(),
    "chr_real": lambda e: e.Chr(expressions=[typed(e, "double")]),
    "chr_two": lambda e: e.Chr(expressions=[num(e, 1), num(e, 2)]),
    "try_cast_sized": lambda e: e.TryCast(this=col(e), to=e.DataType.build("varchar(3)"), null_on_text_overflow=True),
    "try_cast_probe_date": lambda e: e.TryCast(this=col(e), to=e.DataType.build("date"), probe_date_format=True),
    "bit_length_binary": lambda e: e.BitLength(this=typed(e, "binary")),
    "hex_case": lambda e: e.Hex(this=col(e), case=num(e, 1)),
    "generator_time_limit": lambda e: e.Generator(time_limit=num(e, 1), rowcount=num(e, 3)),
    "generator_nothing": lambda e: e.Generator(),
    "seq_in_where": lambda e: e.select("1").from_("t").where(e.GT(this=e.Seq4(), expression=num(e, 0))),
    "seq_in_window_order": lambda e: e.select(e.Window(this=e.RowNumber(), order=e.Order(expressions=[e.Ordered(this=e.Seq8())]))),
    "seq_in_select": lambda e: e.select(e.Seq1()),
    "random_str_seeded": lambda e: e.Randstr(this=num(e, 4), generator=e.Rand(this=num(e, 7))),
    "random_str_bare": lambda e: e.Randstr(this=num(e, 4)),
    "pad_binary_value": lambda e: e.Pad(this=typed(e, "binary"), expression=num(e, 5), is_left=True),
    "pad_binary_pattern": lambda e: e.Pad(this=col(e), expression=col(e, "n"), fill_pattern=typed(e, "binary", "p"), is_left=False),
    "unicode_escape": lambda e: e.UnicodeString(this="a\\0041", escape=text(e, "\\")),
    "unicode_escape_bad": lambda e: e.UnicodeString(this="!zzzz", escape=text(e, "!")),
    "arrays_zip_nothing": lambda e: e.ArraysZip(),
    "split_part_nothing": lambda e: e.SplitPart(this=col(e)),
    "rows_generator": lambda e: e.TableFromRows(this=e.Generator(rowcount=num(e, 2))),
    "rows_other": lambda e: e.TableFromRows(this=e.func("f", "x")),
    "minhash_many": lambda e: e.Minhash(this=num(e, 2), expressions=[col(e, "a"), col(e, "b")]),
    "minhash_star": lambda e: e.Minhash(this=num(e, 2), expressions=[e.Star()]),
    "explode_nano": lambda e: e.DateAdd(this=col(e), expression=e.Interval(this=num(e, 1), unit=e.var("nanosecond")), unit=e.var("nanosecond")),
    "connect_by_no_predicate": lambda e: e.select("a").from_("t").transform(lambda n: n.set("connect", e.Connect()) or n if isinstance(n, e.Select) else n),
    "initcap_default": lambda e: e.Initcap(this=col(e)),
    "round_half_away": lambda e: e.Round(this=col(e), decimals=num(e, 1), truncate=text(e, "ROUND_HALF_AWAY_FROM_ZERO")),
    "regexp_replace_times": lambda e: e.RegexpReplace(this=col(e), expression=text(e, "a"), occurrence=num(e, 3)),
    "regexp_replace_column_times": lambda e: e.RegexpReplace(this=col(e), expression=text(e, "a"), occurrence=col(e, "n")),
    "concat_ws_nothing": lambda e: e.ConcatWs(),
    "concat_ws_binary_alone": lambda e: e.ConcatWs(expressions=[typed(e, "binary")]),
    "concat_ws_binary": lambda e: e.ConcatWs(expressions=[typed(e, "binary", "s"), col(e, "a"), col(e, "b")]),
    "to_binary_unknown": lambda e: e.ToBinary(this=col(e), format=text(e, "nope")),
    "number_to_str_text": lambda e: e.NumberToStr(this=col(e), format=col(e, "f")),
    "str_to_time_tz": lambda e: e.StrToTime(this=col(e), format=text(e, "%Y"), target_type=e.DataType.build("timestamptz"), safe=True),
    "str_to_time_default_year": lambda e: e.StrToTime(this=col(e), format=col(e, "f"), default_year=num(e, 1970)),
    "time_to_time": lambda e: e.TsOrDsToTime(this=typed(e, "time")),
    "timestamp_from_parts_no_sec": lambda e: e.TimestampFromParts(year=num(e, 2020), month=num(e, 1), day=num(e, 1)),
    "timestamp_ltz_parts": lambda e: e.TimestampLtzFromParts(year=num(e, 2020), month=num(e, 1), day=num(e, 1), hour=num(e, 1), min=num(e, 1), sec=num(e, 1), nano=num(e, 5)),
    "timestamp_tz_parts": lambda e: e.TimestampTzFromParts(year=num(e, 2020), month=num(e, 1), day=num(e, 1), hour=num(e, 1), min=num(e, 1), sec=num(e, 1), nano=num(e, 5), zone=text(e, "UTC")),
    "timestamp_tz_parts_no_zone": lambda e: e.TimestampTzFromParts(year=num(e, 2020), month=num(e, 1), day=num(e, 1), hour=num(e, 1), min=num(e, 1), sec=num(e, 1)),
    "time_parts_nano": lambda e: e.TimeFromParts(hour=num(e, 1), min=num(e, 2), sec=num(e, 3), nano=num(e, 4)),
    "date_from_parts_no_year": lambda e: e.DateFromParts(month=num(e, 1), allow_overflow=True),
    "last_day_unknown": lambda e: e.LastDay(this=col(e), unit=e.var("HOUR")),
    "next_day_unknown": lambda e: e.NextDay(this=col(e), expression=text(e, "noday")),
    "array_insert_column": lambda e: e.ArrayInsert(this=col(e, "a"), position=col(e, "p"), expression=num(e, 1)),
    "array_slice_bare": lambda e: e.ArraySlice(this=col(e)),
    "argmax_distinct_nothing": lambda e: e.ArgMax(this=e.Distinct(), expression=col(e, "k"), count=num(e, 2), include_nulls=True),
    "str_to_time_no_format": lambda e: e.StrToTime(this=col(e), default_year=num(e, 1970)),
    "str_to_time_tz_strict": lambda e: e.StrToTime(this=col(e), format=text(e, "%Y"), target_type=e.DataType.build("timestamptz")),
    "time_diff_nano": lambda e: e.TimeDiff(this=col(e, "a"), expression=col(e, "b"), unit=e.var("nanosecond")),
    "datetime_diff_nano": lambda e: e.DatetimeDiff(this=col(e, "a"), expression=col(e, "b"), unit=e.var("nanosecond")),
    "add_months_current": lambda e: e.AddMonths(this=e.CurrentDate(), expression=num(e, 1)),
    "select_var_lock": lambda e: e.Select(expressions=[col(e)], locks=[e.var("nowait")]),
    "binary_concat_mixed": lambda e: typed_node(e, e.DPipe(this=e.DPipe(this=typed(e, "binary", "a"), expression=typed(e, "binary", "b")), expression=typed(e, "binary", "c"))),
    "posexplode_two_aliases": lambda e: e.select(e.alias_(e.Posexplode(this=col(e)), None, table=["p", "c"])),
    "posexplode_one_alias": lambda e: e.select(e.alias_(e.Posexplode(this=col(e)), None, table=["c"])),
    "posexplode_table_one_column": lambda e: e.select("*").from_(e.Table(this=e.Posexplode(this=col(e)), alias=e.TableAlias(this=e.to_identifier("t"), columns=[e.to_identifier("c")]))),
    "posexplode_table_no_alias": lambda e: e.Table(this=e.Posexplode(this=col(e))),
    "timestamp_diff_nano": lambda e: e.TimestampDiff(this=col(e, "a"), expression=col(e, "b"), unit=e.var("nanosecond")),
    "timestamp_diff_literals": lambda e: e.TimestampDiff(this=text(e, "2020-01-01"), expression=e.Null(), unit=e.var("hour")),
    "round_unknown_mode": lambda e: e.Round(this=col(e), decimals=num(e, 1), truncate=text(e, "foo")),
    "within_group_no_order": lambda e: e.WithinGroup(this=e.ArrayAgg(this=col(e))),
}

OPTIONS = ({}, {"pretty": True}, {"unsupported_level": "RAISE"}, {"unsupported_level": "IGNORE"})


def build(package, name, options):
    module = importlib.import_module(package)
    options = dict(options)
    if "unsupported_level" in options:
        options["unsupported_level"] = getattr(module.ErrorLevel, options["unsupported_level"])
    return TREES[name](module.expressions).sql("duckdb", **options)


def built(*args):
    try:
        return "ok", build(*args)
    except Exception as error:  # noqa: BLE001
        if type(error).__name__ == "UnsupportedError":
            return "error", str(error)
        return outcome(build, *args)


class TestDuckDBTrees(Differences, unittest.TestCase):
    def test_built_trees(self):
        for name in TREES:
            for options in OPTIONS:
                self.check((name, options), built("sqlglot", name, options), built("ferrosql", name, options))


if __name__ == "__main__":
    unittest.main()
