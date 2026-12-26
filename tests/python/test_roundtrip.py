"""DuckDB to Databricks, checked without Databricks: parity cannot see what sqlglot gets wrong too.

Each case pins the Databricks SQL, written after the Databricks SQL reference, and runs it back
through DuckDB to compare rows.
"""

import duckdb
import ferrosql
import pytest

ROWS = (
    "WITH t AS (SELECT * FROM (VALUES "
    "('ab', DATE '2024-01-31', DATE '2024-05-01', 1.5, [1, 2], [3]), "
    "('é', DATE '2023-12-31', DATE '2024-01-01', 2.5, NULL, [4, 5]), "
    "(NULL, NULL, NULL, 10.0, [], [6])) AS v(s, a, b, x, l, m)) "
)

CASES = {
    "quantile_cont(x, 0.25)": "PERCENTILE_CONT(0.25) WITHIN GROUP (ORDER BY x)",
    "quantile_disc(x, 0.5)": "PERCENTILE_DISC(0.5) WITHIN GROUP (ORDER BY x)",
    "quantile_cont(x, [0.25, 0.5])": "PERCENTILE_CONT(ARRAY(0.25, 0.5)) WITHIN GROUP (ORDER BY x)",
    "list_zip(l, m)": "ARRAYS_ZIP(COALESCE(l, ARRAY()), COALESCE(m, ARRAY()))",
    "list_zip([1], [2, 3], false)": "ARRAYS_ZIP(ARRAY(1), ARRAY(2, 3))",
    "prefix(s, 'a')": "STARTSWITH(s, 'a')",
    "suffix(s, 'b')": "ENDSWITH(s, 'b')",
    "strlen(s)": "OCTET_LENGTH(s)",
    "log(x)": "LOG10(x)",
    "date_part('dow', a)": "(DAYOFWEEK(a) - 1)",
    "date_part('isodow', a)": "DATE_PART('DOW_ISO', a)",
    "date_add(a, INTERVAL 1 MONTH)": "a + INTERVAL '1' MONTH",
    "date_diff('month', a, b)": "DATEDIFF(MONTH, DATE_TRUNC('MONTH', a), DATE_TRUNC('MONTH', b))",
    "date_diff('year', a, b)": "DATEDIFF(YEAR, DATE_TRUNC('YEAR', a), DATE_TRUNC('YEAR', b))",
    "date_diff('d', a, b)": "DATEDIFF(DAY, DATE_TRUNC('DAY', a), DATE_TRUNC('DAY', b))",
    "date_diff('mons', a, b)": "DATEDIFF(MONTH, DATE_TRUNC('MONTH', a), DATE_TRUNC('MONTH', b))",
    "date_diff('years', a, b)": "DATEDIFF(YEAR, DATE_TRUNC('YEAR', a), DATE_TRUNC('YEAR', b))",
    "quantile(x, 0.5)": "PERCENTILE_DISC(0.5) WITHIN GROUP (ORDER BY x)",
    "list_concat(l, m)": "CONCAT(COALESCE(l, ARRAY()), COALESCE(m, ARRAY()))",
    "list_distinct(l)": "ARRAY_COMPACT(ARRAY_DISTINCT(l))",
    "array_position(l, 7)": "NULLIF(ARRAY_POSITION(l, 7), 0)",
    "generate_series(len(l), 1)": "CASE WHEN LENGTH(l) > 1 THEN ARRAY() ELSE SEQUENCE(LENGTH(l), 1) END",
    "isnan(x)": "CASE WHEN NOT x IS NULL THEN ISNAN(x) END",
    "epoch(a)": "UNIX_MICROS(CAST(a AS TIMESTAMP)) / 1000000",
    "to_timestamp(x)": "TIMESTAMP_SECONDS(CAST(x AS DOUBLE))",
    "to_binary(len(l))": "BIN(LENGTH(l))",
    "arg_max(s, x, 2)": "MAX_BY(s, CASE WHEN NOT s IS NULL THEN x END, 2)",
    "arg_min(s, x, 2)": "MIN_BY(s, CASE WHEN NOT s IS NULL THEN x END, 2)",
    "arg_max(x > 2 OR s = 'ab', x)": "MAX_BY(x > 2 OR s = 'ab', CASE WHEN NOT (x > 2 OR s = 'ab') IS NULL THEN x END)",
    "arg_min(s = 'ab', x)": "MIN_BY(s = 'ab', CASE WHEN NOT (s = 'ab') IS NULL THEN x END)",
}
# Not readable back: DuckDB's OCTET_LENGTH takes only a BLOB, and it has no DOW_ISO
# or TIMESTAMP_SECONDS.
ONE_WAY = {"strlen(s)", "date_part('isodow', a)", "to_timestamp(x)"}


def rows(sql):
    def plain(value):
        # ARRAYS_ZIP names its struct fields, LIST_ZIP does not; DATE + INTERVAL is a TIMESTAMP
        if isinstance(value, dict):
            value = tuple(value.values())
        if isinstance(value, (list, tuple)):
            return type(value)(map(plain, value))
        return str(value).removesuffix(" 00:00:00")

    return sorted(repr(plain(row)) for row in duckdb.sql(sql).fetchall())


@pytest.mark.parametrize("expression", CASES)
def test_duckdb_to_databricks(expression):
    source = f"{ROWS}SELECT {expression} AS r FROM t"
    there = ferrosql.transpile(source, read="duckdb", write="databricks")[0]
    assert there.endswith(f"SELECT {CASES[expression]} AS r FROM t")
    if expression in ONE_WAY:
        return
    back = ferrosql.transpile(there, read="databricks", write="duckdb")[0]
    assert rows(back) == rows(source)


def test_cast_of_a_typed_literal_casts_the_typed_value():
    sql = "SELECT DATE '2025-04-29'::TIMESTAMP"
    assert ferrosql.transpile(sql, read="duckdb", write="duckdb") == [
        "SELECT CAST(CAST('2025-04-29' AS DATE) AS TIMESTAMP)"
    ]


# An argument written twice keeps its own rewrite both times.
@pytest.mark.parametrize(
    "expression",
    [
        "generate_series(1, list_max(list(x)))",
        "isnan(list_max(list(x)))",
        "isnan(corr(x, x))",
        "isnan(list_max(list(x) OVER ()))",
        "generate_series(1, list_max(list(x) FILTER (WHERE x > 0)))",
        "json_array_length(array_to_string(list(x), ','))",
        "arg_max(json_keys(s), x)",
        "arg_max(generate_series(x, 1), x)",
    ],
)
def test_nested_rewrites_are_written_alike(expression):
    there = ferrosql.transpile(f"SELECT {expression} FROM t", read="duckdb", write="databricks")[0]
    assert there.count("COLLECT_LIST(") == there.count("COLLECT_LIST(STRUCT(")
    for plain, rewritten in (("SEQUENCE(", "THEN ARRAY() ELSE SEQUENCE("), ("JSON_OBJECT_KEYS(", "COALESCE(JSON_OBJECT_KEYS(")):
        assert there.count(plain) == there.count(rewritten)
    assert there.count("CORR(") == there.count("REGR_COUNT(")


@pytest.mark.parametrize(
    ("sql", "expected"),
    [
        ("SELECT avg(x) // 2 FROM t", "SELECT AVG(x) DIV 2 FROM t"),
        ("SELECT e // 60 FROM (SELECT epoch(x) AS e FROM t) AS u", "SELECT e DIV 60 FROM (SELECT UNIX_TIMESTAMP(x) AS e FROM t) AS u"),
        ("SELECT quantile(x, 0.5) OVER (ORDER BY y) FROM t", "SELECT PERCENTILE(x, 0.5) OVER (ORDER BY y NULLS LAST) FROM t"),
        (
            "SELECT quantile(x, 0.5) OVER w FROM t WINDOW w AS (ORDER BY y)",
            "SELECT PERCENTILE(x, 0.5) OVER w FROM t WINDOW w AS (ORDER BY y NULLS LAST)",
        ),
        ("SELECT quantile(DISTINCT x, 0.5) FROM t", "SELECT PERCENTILE(DISTINCT x, 0.5) FROM t"),
        ("SELECT isnan(random()) FROM t", "SELECT ISNAN(RAND()) FROM t"),
        ("SELECT list_concat(NULL, NULL)", "SELECT CONCAT(NULL, NULL)"),
    ],
)
def test_what_cannot_be_rewritten_safely_stays(sql, expected):
    there = ferrosql.transpile(sql, read="duckdb", write="databricks", unsupported_level=ferrosql.ErrorLevel.IGNORE)
    assert there == [expected]
