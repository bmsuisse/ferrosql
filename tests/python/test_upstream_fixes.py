"""sqlglot's open issues fixed in ferrosql; see docs/fixes.md."""

import duckdb
import ferrosql
import pytest
from ferrosql.optimizer import optimize
from ferrosql.optimizer.annotate_types import annotate_types
from ferrosql.optimizer.eliminate_joins import eliminate_joins
from ferrosql.optimizer.qualify import qualify


def transpiled(sql, read, write):
    return ferrosql.transpile(sql, read=read, write=write)[0]


def optimized(sql, schema, dialect="duckdb"):
    return optimize(sql, schema=schema, dialect=dialect).sql(dialect)


def test_9685_parameter_like_table_name():
    query = ferrosql.parse_one('SELECT * FROM "$t"', read="snowflake")
    assert qualify(query, dialect="snowflake").sql("snowflake") == 'SELECT * FROM "$t" AS "$t"'
    assert ferrosql.exp.parse_identifier(":t", dialect="snowflake") == ferrosql.exp.to_identifier(":t")


def test_9691_drop_keeps_an_empty_argument_list():
    assert transpiled("DROP FUNCTION f()", "postgres", "postgres") == "DROP FUNCTION f ()"
    assert transpiled("DROP PROCEDURE p()", "snowflake", "snowflake") == "DROP PROCEDURE p ()"
    assert transpiled("DROP FUNCTION f", "postgres", "postgres") == "DROP FUNCTION f"
    assert transpiled("DROP FUNCTION f()", "postgres", "mysql") == "DROP FUNCTION f"


def test_9707_no_pushdown_below_a_window_in_order_by():
    sql = (
        "SELECT s.v FROM (SELECT t.v FROM t ORDER BY SUM(t.v) OVER (PARTITION BY t.p)) AS s "
        "WHERE s.v > 0 LIMIT 1"
    )
    out = optimized(sql, {"t": {"p": "INT", "v": "INT"}})
    assert out.index('OVER (PARTITION BY "t"."p")') < out.index('> 0')


def test_9706_inner_order_survives_outer_windows():
    schema = {"t": {"p": "INT", "v": "INT"}}
    inner = " FROM (SELECT t.p, t.v FROM t ORDER BY t.v DESC) AS s"
    for window in ("SUM(s.v) OVER ()", "ROW_NUMBER() OVER ()"):
        out = optimized(f"SELECT s.p, {window} AS w{inner}", schema)
        assert 'ORDER BY "t"."v" DESC) SELECT' in out, out
    out = optimized(f"SELECT s.p, SUM(s.v) OVER (ORDER BY s.p) AS w{inner}", schema)
    assert out.endswith('ORDER BY "t"."v" DESC'), out


def test_9704_from_first_join_is_kept():
    schema = {"o": {"id": "INT", "c": "INT"}, "c": {"id": "INT", "name": "TEXT"}}
    for column in ("o.id", "c.name"):
        out = optimized(f"FROM o JOIN c ON o.c = c.id SELECT {column}", schema)
        assert out == optimized(f"SELECT {column} FROM o JOIN c ON o.c = c.id", schema)


def test_9695_clickhouse_settings_are_not_columns():
    for sql, expected in (
        ("select x from t", 'SELECT "t"."x" AS "x" FROM "t" AS "t"'),
        ("create view v as select x from t", 'CREATE VIEW "v" AS SELECT "t"."x" AS "x" FROM "t" AS "t"'),
    ):
        query = ferrosql.parse_one(f"{sql} settings max_threads = 1", read="clickhouse")
        out = qualify(query, dialect="clickhouse", schema={"t": {"x": "Int64"}}).sql("clickhouse")
        assert out == f"{expected} SETTINGS max_threads = 1"


def test_9700_presto_dow_is_iso():
    sql = "SELECT EXTRACT(DOW FROM d) FROM t"
    assert transpiled(sql, "trino", "clickhouse") == "SELECT toDayOfWeek(d) FROM t"
    assert transpiled(sql, "presto", "duckdb") == "SELECT ISODOW(d) FROM t"
    assert transpiled(sql, "postgres", "clickhouse") == sql


def test_9698_clickhouse_percentiles():
    for sql, expected in (
        ("PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY x)", "quantileExactInclusive(0.5)(x)"),
        ("PERCENTILE_CONT(0.25) WITHIN GROUP (ORDER BY x DESC)", "quantileExactInclusive(1 - 0.25)(x)"),
        ("PERCENTILE_DISC(0.5) WITHIN GROUP (ORDER BY x)", "quantileExactWeighted(0.5)(x, 1)"),
    ):
        assert transpiled(f"SELECT {sql} FROM t", "postgres", "clickhouse") == f"SELECT {expected} FROM t"
    out = transpiled("SELECT QUANTILE_CONT(x, 0.5) FROM t", "duckdb", "clickhouse")
    assert out == "SELECT quantileExactInclusive(0.5)(x) FROM t"


def test_9709_replacement_group_references():
    sql = "SELECT REGEXP_REPLACE('ab', '(a)', '<$1>')"
    for write in ("duckdb", "postgres"):
        assert "'<\\1>'" in transpiled(sql, "spark", write)
    assert transpiled(sql, "spark", "trino") == sql
    back = transpiled(r"SELECT REGEXP_REPLACE('ab', '(a)', '<\1> $')", "duckdb", "spark")
    assert r"'<$1> \\$'" in back, back
    # A backslash before anything but a group keeps what follows: `\a` stays, `\\\1` ends in a group.
    for replacement, spark in ((r"\a", r"\\\\a"), (r"\\\1", r"\\\\$1"), (r"x\\1", r"x\\\\1")):
        out = transpiled(f"SELECT REGEXP_REPLACE(s, '(b)', '{replacement}')", "duckdb", "spark")
        assert out.endswith(f"'{spark}')"), out


def test_9708_nested_bitwise_functions_stay_grouped():
    for sql, expected in (
        ("BITAND(1, BITOR(1, 2))", "1 & (1 | 2)"),
        ("BITNOT(BITOR(0, 1))", "~(0 | 1)"),
        ("BITAND(BITOR(a, b), c)", "(a | b) & c"),
    ):
        assert transpiled(f"SELECT {sql}", "snowflake", "sqlite") == f"SELECT {expected}"
    assert transpiled("SELECT a & b | c", "sqlite", "sqlite") == "SELECT a & b | c"


@pytest.mark.parametrize(
    "condition",
    [
        "(a.k < 3 AND u.k > 1) OR (a.k = u.k AND a.k > 0)",
        "(a.k = u.k AND a.k > 0) OR (a.k < 3 AND u.k > 1) OR (a.k = u.k AND a.k < 9)",
        "(NOT a.k = u.k) OR (a.k = u.k AND a.k > 0)",
        "(a.k = u.k) IS NULL OR (a.k = u.k AND a.k > 0)",
        "COALESCE(a.k = u.k, TRUE) OR (a.k = u.k AND a.k > 0)",
        "(a.k = u.k) = FALSE OR (a.k = u.k AND a.k > 0)",
        "(a.k = u.k) IS DISTINCT FROM TRUE OR (a.k = u.k AND a.k > 0)",
    ],
)
def test_9710_a_left_join_is_kept_unless_every_or_branch_equates_the_keys(condition):
    sql = f"SELECT a.k FROM a LEFT JOIN (SELECT DISTINCT b.k FROM b) AS u ON {condition}"
    out = eliminate_joins(ferrosql.parse_one(sql)).sql("duckdb")
    assert "LEFT JOIN" in out
    db = duckdb.connect()
    db.execute("CREATE TABLE a AS SELECT 1 AS k; CREATE TABLE b (k INT); INSERT INTO b VALUES (1), (2), (NULL)")
    rows = db.execute(sql).fetchall()
    assert len(rows) > 1 and db.execute(out).fetchall() == rows


@pytest.mark.parametrize("dialect", ["spark", "databricks"])
def test_time_and_instr_occurrence_are_kept(dialect):
    sql = "SELECT INSTR(a, b, 1, 2), CAST(b AS TIME) FROM t"
    assert ferrosql.transpile(sql, read=dialect, write=dialect) == [sql]


def test_9600_every_division_of_a_chain_is_translated():
    for write in ("databricks", "duckdb"):
        assert transpiled("SELECT a / b / c", "mysql", write) == "SELECT a / NULLIF(b, 0) / NULLIF(c, 0)"
    out = transpiled("SELECT 1 / 2 / CAST(3 AS DOUBLE)", "databricks", "postgres")
    assert out == "SELECT CAST(1 AS DOUBLE PRECISION) / 2 / CAST(3 AS DOUBLE PRECISION)"
    sql = "SELECT CAST(7 AS INT) / CAST(2 AS INT) / 2.0"
    assert transpiled(sql, "postgres", "databricks") == "SELECT CAST(7 AS INT) DIV CAST(2 AS INT) / 2.0"
    assert duckdb.sql(transpiled(sql, "postgres", "duckdb")).fetchall() == [(1.5,)]
    assert duckdb.sql(transpiled("SELECT 8 / 0 / 2", "mysql", "duckdb")).fetchall() == [(None,)]


def test_9595_zero_based_array_position():
    sql = "SELECT ARRAY_POSITION(2, a), 10 - ARRAY_POSITION(2, a)"
    assert transpiled(sql, "snowflake", "snowflake") == sql
    out = transpiled(sql, "snowflake", "databricks")
    assert out == "SELECT NULLIF(ARRAY_POSITION(a, 2), 0) - 1, 10 - (NULLIF(ARRAY_POSITION(a, 2), 0) - 1)"
    out = transpiled(sql.replace("a)", "[1, 2])"), "snowflake", "duckdb")
    assert duckdb.sql(out).fetchall() == [(1, 9)]
    # PostgreSQL's start position has no equivalent in DuckDB
    with pytest.raises(ferrosql.UnsupportedError):
        ferrosql.transpile("SELECT ARRAY_POSITION(a, 2, 3)", "postgres", "duckdb", unsupported_level=ferrosql.ErrorLevel.RAISE)


def test_9595_decimal_array_index():
    sql = "SELECT [5, 6][1::NUMBER(38, 0)]"
    assert duckdb.sql(transpiled(sql, "snowflake", "duckdb")).fetchall() == [(6,)]
    out = transpiled(sql, "snowflake", "databricks")
    assert out == "SELECT ARRAY(5, 6)[CAST(CAST(1 AS DECIMAL(38, 0)) AS BIGINT)]"
    # a column may be a map with DECIMAL keys
    assert "BIGINT" not in transpiled("SELECT a[1::NUMBER(38, 0)]", "snowflake", "databricks")


def test_9694_decimal_literals_keep_their_scale():
    sql = "SELECT DECIMAL '1.2345', DECIMAL '-1_2.5', DECIMAL '7'"
    expected = "SELECT CAST('1.2345' AS DECIMAL(5, 4)), CAST('-12.5' AS DECIMAL(3, 1)), CAST('7' AS DECIMAL(1, 0))"
    for read in ("trino", "presto", "athena"):
        for write in (read, "databricks", "duckdb"):
            assert transpiled(sql, read, write) == expected
    assert [str(value) for value in duckdb.sql(expected).fetchall()[0]] == ["1.2345", "-12.5", "7"]
    assert transpiled("SELECT DECIMAL 'x'", "trino", "trino") == "SELECT CAST('x' AS DECIMAL)"


def test_9540_joined_match_recognize_is_wrapped():
    match = "MATCH_RECOGNIZE (PARTITION BY k PATTERN (A+) DEFINE A AS v > 0) r"
    sql = f"SELECT * FROM u JOIN t {match} ON u.k = r.k"
    wrapped = f"SELECT * FROM u JOIN (t {match}) ON u.k = r.k"
    assert transpiled(sql, "snowflake", "databricks") == wrapped
    assert transpiled(wrapped, "databricks", "databricks") == wrapped
    assert transpiled(sql, "snowflake", "snowflake") == sql


def test_9600_postgres_sum_of_bigint_is_numeric():
    query = qualify(
        ferrosql.parse_one("SELECT SUM(x) / 2 AS a, SUM(y) / 2 AS b FROM t", read="postgres"),
        schema={"t": {"x": "BIGINT", "y": "INT"}},
        dialect="postgres",
    )
    query = annotate_types(query, schema={"t": {"x": "BIGINT", "y": "INT"}}, dialect="postgres")
    duckdb.sql("CREATE OR REPLACE TEMP TABLE t AS SELECT 7::BIGINT AS x, 7 AS y")
    assert duckdb.sql(query.sql("duckdb")).fetchall() == [(3.5, 3)]
