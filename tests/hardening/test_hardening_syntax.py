"""Newer Databricks and DuckDB syntax; the DuckDB outputs run on DuckDB."""

import duckdb
import pytest

import ferrosql
from ferrosql import exp
from ferrosql.errors import ErrorLevel, SqlglotError


def one(sql: str, read: str, write: str) -> str:
    return ferrosql.transpile(sql, read=read, write=write)[0]


@pytest.mark.parametrize(
    ("sql", "expected"),
    [
        ("SELECT MAP {'a': 1, 'b c': 2}", "SELECT MAP('a', 1, 'b c', 2)"),
        ("SELECT MAP {1: 'x', 2: 'y'}[1]", "SELECT MAP(1, 'x', 2, 'y')[1]"),
        ("SELECT MAP {['p']: [1]}", "SELECT MAP(ARRAY('p'), ARRAY(1))"),
        ("SELECT MAP {}", "SELECT MAP()"),
    ],
)
def test_duckdb_to_databricks(sql: str, expected: str) -> None:
    assert one(sql, "duckdb", "databricks") == expected


@pytest.mark.parametrize(
    ("sql", "rows"),
    [
        ("MERGE INTO t AS a USING s ON a.k = s.k WHEN MATCHED THEN UPDATE SET a.v = s.v "
         "WHEN NOT MATCHED THEN INSERT (a.k, a.v) VALUES (s.k, s.v)", [(1, "b"), (2, "c")]),
        ("UPDATE t AS a SET a.v = 'z' WHERE a.k = 1", [(1, "z")]),
        ("UPDATE t SET t.v = t.v || '!'", [(1, "a!")]),
    ],
)
def test_qualified_set_columns_run_on_duckdb(sql: str, rows: list) -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE t (k INT, v TEXT); CREATE TABLE s (k INT, v TEXT)")
    db.execute("INSERT INTO t VALUES (1, 'a'); INSERT INTO s VALUES (1, 'b'), (2, 'c')")
    db.execute(one(sql, "databricks", "duckdb"))
    assert db.execute("SELECT * FROM t ORDER BY k").fetchall() == rows


def test_variant_string_has_no_json_quotes() -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE t (j JSON); INSERT INTO t VALUES ('{\"a\": \"x\"}')")
    sql = one("SELECT j:a::STRING, CAST(j:a AS STRING), TRY_CAST(j:a AS STRING) FROM t", "databricks", "duckdb")
    assert db.execute(sql).fetchall() == [("x", "x", "x")]
    # Snowflake's colon is left as sqlglot writes it.
    assert "->>" not in one("SELECT CAST(j:a AS TEXT) FROM t", "snowflake", "duckdb")


@pytest.mark.parametrize("dialect", ["spark", "databricks"])
@pytest.mark.parametrize(
    ("sql", "expected"),
    [
        ("TABLE db.t", "SELECT * FROM db.t"),
        ("SELECT * FROM (TABLE t)", "SELECT * FROM (SELECT * FROM t)"),
        ("DROP TABLE IDENTIFIER(:t)", "DROP TABLE IDENTIFIER(:t)"),
        ("DROP TABLE IF EXISTS IDENTIFIER(:s || '.t')", "DROP TABLE IF EXISTS IDENTIFIER(:s || '.t')"),
        ("CREATE TABLE IDENTIFIER('a.b') (id INT)", "CREATE TABLE IDENTIFIER('a.b') (id INT)"),
        ("CREATE TABLE identifier (id INT)", "CREATE TABLE identifier (id INT)"),
        ("SELECT 'a' r'\\n' 'b'", "SELECT CONCAT('a', '\\\\n', 'b')"),
        ("SELECT r'a' 'b'", "SELECT CONCAT('a', 'b')"),
    ],
)
def test_spark_statements(dialect: str, sql: str, expected: str) -> None:
    assert one(sql, dialect, dialect) == expected


def test_table_is_still_a_name_elsewhere() -> None:
    with pytest.raises(SqlglotError):
        one("TABLE a.b", "bigquery", "bigquery")


def test_wildcard_path_stays_json() -> None:
    assert "->>" not in one("SELECT v:l[*]::STRING FROM t", "databricks", "duckdb")


@pytest.mark.parametrize(
    "sql",
    [
        "CREATE TABLE x (table STRING)",
        "CREATE TABLE x (table STRING, b INT)",
        "CREATE TABLE x (table STRING COMMENT 'c')",
        "CREATE VIEW x (table COMMENT 'c') AS SELECT 1",
        "CREATE TABLE x (a INT) PARTITIONED BY (table STRING)",
        "SELECT * FROM t WHERE (table IS NULL)",
        "SELECT * FROM t WHERE (table IN (1))",
        "SELECT * FROM t WHERE (table COLLATE UNICODE) = 'a'",
    ],
)
def test_a_column_named_table_is_no_query(sql: str) -> None:
    out = one(sql, "databricks", "databricks")
    assert "SELECT * FROM" not in out.removeprefix("SELECT * FROM t WHERE"), out


@pytest.mark.parametrize(
    "sql",
    [
        "WITH c AS (TABLE t) SELECT * FROM c",
        "SELECT * FROM (TABLE t ORDER BY a LIMIT 1)",
        "TABLE t UNION SELECT 1",
        "SELECT id FROM pub.a UNION ALL TABLE hr.sal",
        "TABLE pub.a UNION ALL TABLE hr.sal",
        "SELECT id FROM pub.a UNION BY NAME TABLE hr.sal",
        "SELECT id FROM pub.a EXCEPT DISTINCT TABLE hr.sal",
        "SELECT id FROM pub.a UNION ALL TABLE hr.sal UNION ALL TABLE hr.sal2",
    ],
)
def test_table_query_positions(sql: str) -> None:
    out = one(sql, "databricks", "databricks")
    assert "SELECT * FROM " in out, out


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT ALL table t",
        "SELECT DISTINCT table t",
    ],
)
def test_select_all_or_distinct_table_alias_is_not_table_query(sql: str) -> None:
    out = one(sql, "databricks", "databricks")
    assert "SELECT * FROM" not in out, out


@pytest.mark.parametrize("dialect", ["spark", "databricks"])
def test_transform_column_named_table(dialect):
    sql = "SELECT TRANSFORM(b) USING 'cat' AS (table STRING) FROM x"
    assert ferrosql.transpile(sql, read=dialect, write=dialect) == [sql]


@pytest.mark.parametrize(
    ("dialect", "sql"),
    [
        ("databricks", "ALTER TABLE t SET EXTERNAL"),
        ("databricks", "SELECT * FROM t TABLESAMPLE SYSTEM (10 PERCENT)"),
        ("databricks", "REFRESH MATERIALIZED VIEW m SYNC"),
        ("databricks", "REFRESH MATERIALIZED VIEW m FULL"),
        ("databricks", "BEGIN TRANSACTION"),
        ("databricks", "SELECT * FROM READ_FILES('u', `databricks.connection` => 'c')"),
        ("databricks", "FSCK REPAIR TABLE t"),
        ("databricks", "REPAIR TABLE t"),
        ("databricks", "RESTORE t TO VERSION AS OF 1"),
        ("duckdb", "CHECKPOINT lake"),
        ("duckdb", "UPDATE EXTENSIONS (httpfs)"),
        ("duckdb", "EXPORT DATABASE 'dir'"),
        ("postgres, version=19", "SELECT LAG(a) IGNORE NULLS OVER (ORDER BY b) FROM t"),
        ("postgres", "REPACK t"),
        ("fabric", "CREATE TABLE dbo.t (a INT) WITH (CLUSTER BY (a))"),
    ],
)
def test_statement_is_not_rewritten(dialect: str, sql: str) -> None:
    assert one(sql, dialect, dialect) == sql


@pytest.mark.parametrize(
    "sql",
    ["CHECKPOINT lake", "UPDATE EXTENSIONS (httpfs)"],
)
def test_duckdb_runs_its_own_statements(sql: str) -> None:
    db = duckdb.connect()
    assert len(db.extract_statements(one(sql, "duckdb", "duckdb"))) == 1


@pytest.mark.parametrize(
    "sql", ["SELECT checkpoint AS x FROM t", "UPDATE extensions SET a = 1", "UPDATE extensions AS e SET a = 1"]
)
def test_statement_words_stay_names(sql: str) -> None:
    assert one(sql, "duckdb", "duckdb") == sql


@pytest.mark.parametrize(
    ("sql", "expected"),
    [
        ("SELECT * FROM t@v1", "SELECT * FROM t VERSION AS OF 1"),
        ("SELECT * FROM s.t@20240131235959123 AS a", "SELECT * FROM s.t TIMESTAMP AS OF '2024-01-31 23:59:59.123' AS a"),
    ],
)
def test_databricks_at_version(sql: str, expected: str) -> None:
    assert one(sql, "databricks", "databricks") == expected


def test_duckdb_copy_order_by_keeps_direction(tmp_path) -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE t AS SELECT * FROM range(3) AS r(a)")
    target = tmp_path / "t.csv"
    db.execute(one(f"COPY t TO '{target}' (HEADER false, ORDER_BY (a DESC NULLS LAST))", "duckdb", "duckdb"))
    # DuckDB 2.0 writes a directory for an ordered COPY
    files = sorted(target.iterdir()) if target.is_dir() else [target]
    assert [line for file in files for line in file.read_text().split()] == ["2", "1", "0"]


@pytest.mark.parametrize("read", ["tsql", "databricks", "postgres"])
def test_tsql_current_date_is_a_date(read: str) -> None:
    assert one("SELECT CURRENT_DATE", read, "tsql") == "SELECT CAST(GETDATE() AS DATE)"


@pytest.mark.parametrize(
    "sql",
    [
        "INSERT INTO t REPLACE ON t.a IS NOT DISTINCT FROM s.a SELECT * FROM s",
        "INSERT INTO t AS x REPLACE ON x.a = s.a (SELECT * FROM u) AS s",
        "INSERT INTO t AS x REPLACE ON x.a = s.a (VALUES (1)) AS s",
        "INSERT INTO t AS x REPLACE ON x.a = s.a AND x.b IN (SELECT b FROM v) SELECT * FROM s",
        "INSERT INTO t BY NAME REPLACE ON t.a = s.a SELECT * FROM (SELECT 1 AS a) AS s",
        "INSERT INTO t (a, b) AS x REPLACE ON x.a = s.a (SELECT * FROM u) AS s",
        "INSERT WITH SCHEMA EVOLUTION INTO t SELECT * FROM s",
    ],
)
def test_databricks_insert_additions(sql: str) -> None:
    assert one(sql, "databricks", "databricks") == sql


def test_insert_replace_on_null_safe_equals() -> None:
    sql = one("INSERT INTO t REPLACE ON t.a <=> s.a SELECT * FROM s", "databricks", "databricks")
    assert sql == "INSERT INTO t REPLACE ON t.a IS NOT DISTINCT FROM s.a SELECT * FROM s"


def test_insert_alias_without_as() -> None:
    sql = one("INSERT INTO t x REPLACE ON x.a = s.a SELECT * FROM s", "databricks", "databricks")
    assert sql == "INSERT INTO t AS x REPLACE ON x.a = s.a SELECT * FROM s"


@pytest.mark.parametrize(
    "sql",
    [
        "INSERT INTO t REPLACE ON t.a = s.a SELECT * FROM s",
        "INSERT INTO t REPLACE USING (a) SELECT * FROM s",
        "INSERT INTO t REPLACE WHERE a = 1 SELECT * FROM s",
        "INSERT OVERWRITE t SELECT * FROM s",
        "INSERT WITH SCHEMA EVOLUTION INTO t SELECT * FROM s",
    ],
)
def test_duckdb_warns_of_replacing_inserts(sql: str) -> None:
    with pytest.raises(SqlglotError):
        ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    ("sql", "tables"),
    [
        ("CREATE MATERIALIZED VIEW m SCHEDULE EVERY 1 DAY AS SELECT a FROM src", ["m", "src"]),
        ("CREATE MATERIALIZED VIEW m SCHEDULE REFRESH CRON '0 0 * * * ? *' AT TIME ZONE 'UTC' AS SELECT a FROM src",
         ["m", "src"]),
        ("CREATE MATERIALIZED VIEW m TRIGGER ON UPDATE AT MOST EVERY INTERVAL 1 MINUTE AS SELECT a FROM src",
         ["m", "src"]),
        ("CREATE MATERIALIZED VIEW m REFRESH POLICY INCREMENTAL STRICT AS SELECT a FROM src", ["m", "src"]),
        ("CREATE MATERIALIZED VIEW m WITH ROW FILTER f ON (a) AS SELECT a FROM src", ["m", "src"]),
        ("CREATE OR REFRESH STREAMING TABLE st SCHEDULE EVERY 2 HOURS AS SELECT a FROM STREAM src", ["st", "src"]),
        ("CREATE FLOW f AS INSERT INTO st BY NAME SELECT a FROM STREAM src", ["f", "st", "src"]),
        ("CREATE VIEW v DEFAULT COLLATION UTF8_BINARY AS SELECT a FROM src", ["v", "src"]),
        ("CREATE TABLE t (a INT) WITH ROW FILTER c.s.f ON (a, 'x')", ["t"]),
        ("CREATE TABLE t WITH ROW FILTER f ON () AS SELECT a FROM src", ["t", "src"]),
        ("REFRESH MATERIALIZED VIEW m FULL", ["m"]),
        ("REFRESH STREAMING TABLE st FULL", ["st"]),
    ],
)
def test_pipeline_statements_show_their_tables(sql: str, tables: list) -> None:
    expression = ferrosql.parse_one(sql, "databricks")
    assert [table.name for table in expression.find_all(exp.Table)] == tables
    assert expression.sql("databricks") == sql


def test_expectations() -> None:
    sql = (
        "CREATE MATERIALIZED VIEW m (a INT, CONSTRAINT c EXPECT (a > 0) ON VIOLATION DROP ROW, "
        "CONSTRAINT d EXPECT (a < 9) ON VIOLATION FAIL UPDATE) AS SELECT a FROM src"
    )
    written = one(sql, "databricks", "databricks")
    assert written == sql.replace("EXPECT (", "EXPECT(")
    assert one(written, "databricks", "databricks") == written
    with pytest.raises(SqlglotError):
        ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    "sql",
    [
        "CREATE TABLE st FLOW INSERT BY NAME SELECT a FROM src",
        "CREATE OR REFRESH STREAMING TABLE st COMMENT 'c' FLOW INSERT BY NAME SELECT a FROM STREAM src",
    ],
)
def test_flow_insert_by_name_stays_as_written(sql: str) -> None:
    assert one(sql, "databricks", "databricks") == sql
    assert [table.name for table in ferrosql.parse_one(sql, "databricks").find_all(exp.Table)] == ["st", "src"]
    for write in ("duckdb", "spark", "postgres"):
        assert "FLOW INSERT BY NAME" in one(sql, "databricks", write)
        with pytest.raises(SqlglotError):
            ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    "sql",
    [
        "CREATE FLOW f AS AUTO CDC INTO st FROM STREAM(src) KEYS (id) SEQUENCE BY ts",
        "CREATE FLOW f AS INSERT INTO ONCE st BY NAME SELECT a FROM src",
        "CREATE STREAMING TABLE st FLOW INSERT ONCE BY NAME SELECT a FROM src",
        "APPLY CHANGES INTO st FROM STREAM(src) KEYS (id) SEQUENCE BY ts",
    ],
)
def test_other_flows_stay_commands(sql: str) -> None:
    assert isinstance(ferrosql.parse_one(sql, "databricks"), exp.Command)
    assert one(sql, "databricks", "databricks") == sql


@pytest.mark.parametrize(
    "sql",
    [
        "CREATE TABLE p (name STRING, ssn STRING MASK mask_ssn)",
        "CREATE TABLE p (a STRING MASK f USING COLUMNS (region), region STRING)",
        "CREATE TABLE p (ssn STRING NOT NULL MASK c.s.f COMMENT 'x', mask STRING)",
        "CREATE OR REPLACE VIEW v COPY * AS SELECT 1",
        "CREATE OR REPLACE VIEW v NOCOPY * AS SELECT a FROM t",
        "UNSET TAG ON TABLE t k",
        "DESCRIBE FLOW s.f",
        "DESCRIBE flow.t",
    ],
)
def test_databricks_masks_and_view_options(sql: str) -> None:
    assert one(sql, "databricks", "databricks") == sql


@pytest.mark.parametrize(
    ("sql", "clause"),
    [
        ("CREATE TABLE p (ssn STRING MASK mask_ssn)", "MASK mask_ssn"),
        ("CREATE TABLE p (a INT) WITH ROW FILTER f ON (a)", "WITH ROW FILTER f ON (a)"),
    ],
)
def test_a_mask_or_row_filter_is_never_dropped(sql: str, clause: str) -> None:
    for write in ("duckdb", "postgres", "snowflake"):
        assert clause in one(sql, "databricks", write)
        with pytest.raises(SqlglotError):
            ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ErrorLevel.RAISE)


def test_databricks_try_cast_after_a_json_path() -> None:
    sql = "SELECT v:a.b?::INT, x?::INT FROM t"
    assert one(sql, "databricks", "databricks") == "SELECT TRY_CAST(v:a.b AS INT), TRY_CAST(x AS INT) FROM t"
    out = one(sql, "databricks", "duckdb")
    assert duckdb.sql(f"""WITH t AS (SELECT '{{"a":{{"b":"x"}}}}'::JSON AS v, '1' AS x) {out}""").fetchall() == [(None, 1)]


@pytest.mark.parametrize(
    ("value", "flag"),
    [("123", None), ("1.5", None), ("1", True), ("0", False), ('"true"', True), ("false", False), ("null", None)],
)
def test_databricks_boolean_from_a_json_string(value: str, flag: bool | None) -> None:
    # `:` on a string gives a string, and that is cast: the examples of try_variant_get
    sql = f"""SELECT '{{"key": {value}}}':key ?::BOOLEAN"""
    assert duckdb.sql(one(sql, "databricks", "duckdb")).fetchall() == [(flag,)]


def test_databricks_boolean_from_a_json_number() -> None:
    number = """'{"key": 123}'"""
    # only what is certainly a string is read as text
    for string in (number, f"({number})", f"CAST({number} AS STRING)"):
        out = one(f"SELECT {string}:key::BOOLEAN", "databricks", "duckdb")
        with pytest.raises(duckdb.ConversionException):
            duckdb.sql(out).fetchall()
    nested = """'{"a": {"b": 123}}'"""
    assert duckdb.sql(one(f"SELECT {nested}:a:b?::BOOLEAN", "databricks", "duckdb")).fetchall() == [(None,)]
    # a number of a VARIANT is a boolean
    for variant in (f"PARSE_JSON({number})", f"(PARSE_JSON({number}))", f"CAST({number} AS VARIANT)"):
        for cast in ("::BOOLEAN", "?::BOOLEAN"):
            assert duckdb.sql(one(f"SELECT {variant}:key{cast}", "databricks", "duckdb")).fetchall() == [(True,)]


@pytest.mark.parametrize("sql", ["v:a::BOOLEAN", "v:a?::BOOLEAN", "v:a:b::BOOLEAN"])
def test_databricks_boolean_from_a_column_which_may_be_a_variant(sql: str) -> None:
    assert "->>" not in one(f"SELECT {sql} FROM t", "databricks", "duckdb")



@pytest.mark.parametrize(
    "sql",
    [
        "SELECT window, MIN(val) FROM t GROUP BY window(stamp, INTERVAL 30 SECONDS)",
        "SELECT session_window(stamp, '5 minutes'), COUNT(*) FROM t GROUP BY 1",
    ],
)
def test_spark_time_windows_are_reported(sql: str) -> None:
    for write in ("databricks", "spark", "spark2"):
        ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ErrorLevel.RAISE)
    for write in ("duckdb", "postgres", "tsql", "snowflake", "bigquery", "hive", "presto"):
        with pytest.raises(SqlglotError):
            ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT CAST(a AS GEOGRAPHY(ANY)), CAST(b AS GEOMETRY(ANY))",
        "WITH RECURSIVE t(n) MAX RECURSION LEVEL 10 AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM t WHERE n < 5) SELECT * FROM t",
    ],
)
def test_databricks_any_srid_and_recursion_level(sql: str) -> None:
    assert one(sql, "databricks", "databricks") == sql


def test_recursion_level_elsewhere() -> None:
    sql = "WITH RECURSIVE t(n) MAX RECURSION LEVEL 10 AS (SELECT 1 UNION ALL SELECT n + 1 FROM t WHERE n < 3) SELECT * FROM t"
    assert duckdb.sql(one(sql, "databricks", "duckdb")).fetchall() == [(1,), (2,), (3,)]
    with pytest.raises(SqlglotError):
        ferrosql.transpile(sql, read="databricks", write="duckdb", unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    "join",
    [
        "JOIN p EXACT NEAREST 2 BY DISTANCE ABS(q.v - p.w)",
        "JOIN p AS t APPROX NEAREST 1 BY DISTANCE ABS(q.v - t.w)",
        "LEFT JOIN p AS nearest EXACT NEAREST 1 BY SIMILARITY -ABS(q.v - nearest.w)",
    ],
)
def test_databricks_nearest_join(join: str) -> None:
    sql = f"SELECT i, j FROM q {join}"
    assert one(sql, "databricks", "databricks") == sql
    con = duckdb.connect()
    con.execute("CREATE TABLE q AS SELECT * FROM (VALUES (1, 1), (2, 9)) AS v(i, v)")
    con.execute("CREATE TABLE p AS SELECT * FROM (VALUES (10, 0), (11, 2), (12, 8), (13, 20)) AS v(j, w)")
    # DuckDB takes the Databricks text as it is
    want = sorted(con.execute(sql).fetchall())
    assert sorted(con.execute(one(sql, "databricks", "duckdb")).fetchall()) == want


def test_a_condition_before_nearest_is_not_dropped() -> None:
    sql = "SELECT * FROM q JOIN p ON q.i = p.j EXACT NEAREST 1 BY DISTANCE ABS(q.v - p.w)"
    assert "q.i = p.j" in one(sql, "databricks", "duckdb")


@pytest.mark.parametrize("join", ["EXACT NEAREST BY DISTANCE ABS(q.v - p.w)", "NEAREST BY DISTANCE ABS(q.v - p.w)"])
def test_duckdb_nearest_join_without_a_count(join: str) -> None:
    out = one(f"SELECT i, j FROM q JOIN p {join}", "duckdb", "databricks")
    assert out == "SELECT i, j FROM q JOIN p EXACT NEAREST 1 BY DISTANCE ABS(q.v - p.w)"


DIALECT_NAMES = sorted({dialect.value for dialect in ferrosql.Dialects if dialect.value})


@pytest.mark.parametrize(
    "sql",
    [
        "CREATE TABLE p WITH ROW FILTER f ON (a) AS SELECT a FROM s",
        "CREATE TABLE p (s STRING MASK mk) AS SELECT s FROM t",
        "CREATE TABLE IF NOT EXISTS p (a INT) WITH ROW FILTER f ON (a) AS SELECT a FROM s",
        "CREATE TEMPORARY TABLE p WITH ROW FILTER f ON (a) AS SELECT a FROM s",
        "CREATE TABLE p WITH ROW FILTER f ON (a) AS WITH c AS (SELECT a FROM s) SELECT * FROM c",
        "CREATE TABLE p LIKE q WITH ROW FILTER f ON (a)",
        "CREATE MATERIALIZED VIEW p (s STRING MASK mk) AS SELECT s FROM t",
        "CREATE OR REFRESH STREAMING TABLE p (s STRING MASK mk) WITH ROW FILTER f ON (a) AS SELECT s FROM STREAM(t)",
    ],
)
def test_a_rewritten_create_keeps_or_reports_masks_and_row_filters(sql: str) -> None:
    clauses = [clause for clause in ("ROW FILTER f ON (a)", "MASK mk") if clause in sql]
    for write in DIALECT_NAMES:
        out = ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ErrorLevel.IGNORE)[0]
        if not all(clause in out for clause in clauses):
            with pytest.raises(SqlglotError):
                ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    ("sql", "out"),
    [
        ("SELECT CURRENT_DATE - 1", "SELECT DATEADD(DAY, -1, CAST(GETDATE() AS DATE))"),
        ("SELECT CURRENT_DATE + 1", "SELECT DATEADD(DAY, 1, CAST(GETDATE() AS DATE))"),
        ("SELECT 1 + CURRENT_DATE", "SELECT DATEADD(DAY, 1, CAST(GETDATE() AS DATE))"),
        ("SELECT CURRENT_DATE + n FROM t", "SELECT DATEADD(DAY, n, CAST(GETDATE() AS DATE)) FROM t"),
        ("SELECT CURRENT_DATE - 1 - 2", "SELECT DATEADD(DAY, -2, DATEADD(DAY, -1, CAST(GETDATE() AS DATE)))"),
        ("SELECT CURRENT_DATE - (1 + 2)", "SELECT DATEADD(DAY, -(1 + 2), CAST(GETDATE() AS DATE))"),
        ("SELECT CURRENT_DATE - DATE '2024-01-01'",
         "SELECT DATEDIFF(DAY, CAST('2024-01-01' AS DATE), CAST(GETDATE() AS DATE))"),
        ("SELECT DATE '2024-01-01' - CURRENT_DATE",
         "SELECT DATEDIFF(DAY, CAST(GETDATE() AS DATE), CAST('2024-01-01' AS DATE))"),
    ],
)
def test_arithmetic_on_the_tsql_current_date(sql: str, out: str) -> None:
    for write in ("tsql", "fabric"):
        assert one(sql, "postgres", write) == out


@pytest.mark.parametrize(
    ("read", "sql", "out"),
    [
        # not certainly dates: written on the datetime
        ("postgres", "SELECT CURRENT_DATE - d FROM t", "SELECT GETDATE() - d FROM t"),
        ("postgres", "SELECT d - CURRENT_DATE FROM t", "SELECT d - GETDATE() FROM t"),
        ("postgres", "SELECT CURRENT_DATE - 1 - d FROM t", "SELECT GETDATE() - 1 - d FROM t"),
        ("postgres", "SELECT CURRENT_DATE - INTERVAL '1 day'", "SELECT GETDATE() - INTERVAL '1' DAY"),
        ("postgres", "SELECT COALESCE(d, CURRENT_DATE) - 1 FROM t", "SELECT COALESCE(d, GETDATE()) - 1 FROM t"),
        ("duckdb", "SELECT DATE_TRUNC('month', CURRENT_DATE) - 1", "SELECT DATETRUNC(MONTH, GETDATE()) - 1"),
        ("tsql", "SELECT DATEADD(DAY, 1, CURRENT_DATE) - 1", "SELECT DATEADD(DAY, 1, GETDATE()) - 1"),
        # nor may a `date` be handed to what does not take one
        (
            "databricks",
            "SELECT dateadd(HOUR, 1, date_trunc('MONTH', current_date()))",
            "SELECT DATEADD(HOUR, 1, DATETRUNC(MONTH, GETDATE()))",
        ),
        (
            "databricks",
            "WITH p AS (SELECT current_date() AS d) SELECT year(d - 1) FROM p",
            "WITH p AS (SELECT GETDATE() AS d) SELECT YEAR(d - 1) FROM p",
        ),
        ("snowflake", "SELECT DATEADD(HOUR, 1, CURRENT_DATE)", "SELECT DATEADD(HOUR, 1, GETDATE())"),
        ("postgres", "SELECT CAST(CURRENT_DATE - 1 AS INT)", "SELECT CAST(GETDATE() - 1 AS INTEGER)"),
        # the casts which a translation adds are not an invitation
        (
            "tsql",
            "SELECT DATEDIFF(HOUR, d, CURRENT_DATE) FROM t",
            "SELECT DATEDIFF(HOUR, CAST(d AS DATETIME2), CAST(GETDATE() AS DATETIME2)) FROM t",
        ),
        ("databricks", "SELECT current_date() IS NULL", "SELECT GETDATE() IS NULL"),
        # the days between two dates are a number
        (
            "postgres",
            "SELECT (CURRENT_DATE - CAST(d AS DATE)) / 7 + 1 FROM t",
            "SELECT (DATEDIFF(DAY, CAST(d AS DATE), CAST(GETDATE() AS DATE))) / 7 + 1 FROM t",
        ),
    ],
)
def test_tsql_date_functions_only_where_a_date_is_certain(read: str, sql: str, out: str) -> None:
    assert ferrosql.transpile(sql, read=read, write="tsql", unsupported_level=ErrorLevel.RAISE)[0] == out


@pytest.mark.parametrize(
    ("sql", "out"),
    [
        ("d = CURRENT_DATE", "d = CAST(GETDATE() AS DATE)"),
        ("d >= CURRENT_DATE - 7", "d >= DATEADD(DAY, -7, CAST(GETDATE() AS DATE))"),
        (
            "d BETWEEN DATE_TRUNC('month', CURRENT_DATE) AND (CURRENT_DATE)",
            "d BETWEEN DATETRUNC(MONTH, CAST(GETDATE() AS DATE)) AND (CAST(GETDATE() AS DATE))",
        ),
    ],
)
def test_a_compared_tsql_current_date_is_a_date(sql: str, out: str) -> None:
    assert one(f"SELECT * FROM t WHERE {sql}", "postgres", "tsql") == f"SELECT * FROM t WHERE {out}"


@pytest.mark.parametrize(
    "sql",
    [
        "CREATE TABLE p (a STRING MASK\nf) AS SELECT a FROM s",
        "CREATE TABLE p (a STRING MASK\tf) AS SELECT a FROM s",
        "CREATE TABLE p (a STRING MASK/* c */f) AS SELECT a FROM s",
        "CREATE TABLE p (a STRING MASK`f`) AS SELECT a FROM s",
        "CREATE TABLE p (a STRING MASK -- c\n f) AS SELECT a FROM s",
        "CREATE TABLE p WITH ROW/* c */FILTER f ON (a) AS SELECT a FROM s",
        "CREATE TABLE p WITH ROW\nFILTER\t`f` ON\n(a) AS SELECT a FROM s",
    ],
)
def test_a_lost_mask_is_reported_however_it_is_spaced(sql: str) -> None:
    for write in DIALECT_NAMES:
        out = ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ErrorLevel.IGNORE)[0]
        kept = ("MASK" if "MASK" in sql else "FILTER") in out.upper()
        if not kept:
            with pytest.raises(SqlglotError):
                ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ErrorLevel.RAISE)
    assert ferrosql.transpile(sql, read="databricks", write="databricks", unsupported_level=ErrorLevel.RAISE)


def test_the_days_between_two_tsql_dates_in_a_longer_sum() -> None:
    for operator in "+-":
        out = one(f"SELECT CURRENT_DATE - CURRENT_DATE {operator} 1", "postgres", "tsql")
        assert out == f"SELECT DATEDIFF(DAY, CAST(GETDATE() AS DATE), CAST(GETDATE() AS DATE)) {operator} 1"


@pytest.mark.parametrize(
    "sql", ["SELECT * FROM t USING SAMPLE 10%", "SELECT * FROM t TABLESAMPLE SYSTEM (10 PERCENT)"]
)
def test_system_sampling_is_written_only_for_databricks_input(sql: str) -> None:
    for write in ("databricks", "spark"):
        assert "SYSTEM" not in one(sql, "duckdb", write)


def test_system_sampling_of_a_databricks_pipe() -> None:
    sql = "FROM t |> TABLESAMPLE SYSTEM (10 PERCENT)"
    assert "TABLESAMPLE SYSTEM" in one(sql, "databricks", "databricks")


@pytest.mark.parametrize(
    ("sql", "out"),
    [
        ("CREATE TEMP TABLE t ON COMMIT PRESERVE ROWS AS SELECT 1 AS a", "CREATE TEMPORARY TABLE t AS SELECT 1 AS a"),
        ("CREATE TEMP TABLE t (a INT) ON COMMIT PRESERVE ROWS", "CREATE TEMPORARY TABLE t (a INT)"),
    ],
)
def test_databricks_keeps_temporary_rows_without_being_told(sql: str, out: str) -> None:
    assert ferrosql.transpile(sql, read="postgres", write="databricks, version=18.1", unsupported_level=ErrorLevel.RAISE) == [out]


@pytest.mark.parametrize(
    ("sql", "out"),
    [
        ("CREATE TEMP TABLE IF NOT EXISTS t (a INT)", "CREATE TEMPORARY TABLE t (a INT)"),
        ("CREATE TEMP TABLE IF NOT EXISTS t AS SELECT 1 AS a", "CREATE TEMPORARY TABLE t AS SELECT 1 AS a"),
        ("CREATE TEMP TABLE t (a INT) ON COMMIT DELETE ROWS", "CREATE TEMPORARY TABLE t (a INT) ON COMMIT DELETE ROWS"),
    ],
)
def test_what_databricks_temporary_tables_lack_is_reported(sql: str, out: str) -> None:
    assert one(sql, "postgres", "databricks, version=18.1") == out
    with pytest.raises(SqlglotError):
        ferrosql.transpile(sql, read="postgres", write="databricks, version=18.1", unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize("read", ["duckdb", "postgres", "snowflake"])
def test_a_temporary_ctas_is_a_view_below_the_version_which_has_the_table(read: str) -> None:
    # temporary tables need Databricks Runtime 18.1, and dedicated clusters have none
    for write in ("databricks", "databricks, version=17.3"):
        for head in ("TEMP TABLE", "OR REPLACE TEMP TABLE"):
            out = ferrosql.transpile(f"CREATE {head} x AS SELECT 1 AS a", read=read, write=write, unsupported_level=ErrorLevel.RAISE)
            assert out == [f"CREATE {head.replace('TEMP TABLE', 'TEMPORARY VIEW')} x AS SELECT 1 AS a"]
    assert one("CREATE TEMP TABLE x AS SELECT 1 AS a", read, "databricks, version=18.1") == "CREATE TEMPORARY TABLE x AS SELECT 1 AS a"


def test_a_flow_without_a_name_stays_a_command() -> None:
    sql = "CREATE FLOW drop AS SELECT 1"
    assert isinstance(ferrosql.parse_one(sql, read="databricks"), exp.Command)


@pytest.mark.parametrize(
    "sql",
    [
        "INSERT INTO t REPLACE ON t.a = s.a (SELECT a FROM src) AS s",
        "CREATE FLOW f AS INSERT INTO t BY NAME SELECT a FROM src",
    ],
)
def test_analysis_sees_the_query_of_a_replace_and_a_flow(sql: str) -> None:
    ferrosql.query_blocks(sql, dialect="databricks")
    result = ferrosql.partial_lineage(sql, dialect="databricks")
    assert [column.name for column in result.columns] == ["a"]


@pytest.mark.parametrize(
    ("read", "sql", "out"),
    [
        (
            "postgres",
            "SELECT CURRENT_DATE + n, COUNT(*) FROM t GROUP BY CURRENT_DATE + n",
            "SELECT GETDATE() + n, COUNT_BIG(*) FROM t GROUP BY GETDATE() + n",
        ),
        (
            "postgres",
            "SELECT CAST(CURRENT_DATE + n AS VARCHAR(20)) AS a FROM t GROUP BY CURRENT_DATE + n HAVING CURRENT_DATE + n > '2024-01-01'",
            "SELECT CAST(GETDATE() + n AS VARCHAR(20)) AS a FROM t GROUP BY GETDATE() + n HAVING GETDATE() + n > '2024-01-01'",
        ),
        (
            "postgres",
            "SELECT n, COUNT(*) FROM t WHERE d >= CURRENT_DATE - 7 GROUP BY n",
            "SELECT n, COUNT_BIG(*) FROM t WHERE d >= DATEADD(DAY, -7, CAST(GETDATE() AS DATE)) GROUP BY n",
        ),
        (
            "duckdb",
            "SELECT DISTINCT CURRENT_DATE + n FROM t",
            "SELECT DISTINCT GETDATE() + n FROM t",
        ),
        ("oracle", "SELECT * FROM t WHERE ts <= CURRENT_DATE", "SELECT * FROM t WHERE ts <= GETDATE()"),
        ("oracle", "SELECT CURRENT_DATE - 1 FROM t", "SELECT GETDATE() - 1 FROM t"),
    ],
)
def test_tsql_keeps_getdate_where_a_date_would_differ(read: str, sql: str, out: str) -> None:
    assert ferrosql.transpile(sql, read=read, write="tsql")[0] == out


@pytest.mark.parametrize("cluster", ["CLUSTER BY NONE", "CLUSTER BY AUTO"])
def test_a_clustering_without_columns_leaves_no_comma(cluster: str) -> None:
    for write in ("tsql", "fabric"):
        out = one(f"CREATE TABLE t (a STRING) USING DELTA {cluster}", "databricks", write)
        assert out.endswith("WITH (FORMAT=DELTA)"), out


@pytest.mark.parametrize("read", ["databricks", "postgres"])
def test_postgres_ignores_nulls_from_version_19(read: str) -> None:
    sql = "SELECT LEAD(a) IGNORE NULLS OVER (ORDER BY b) FROM t"
    for write in ("postgres", "postgres, version=16"):
        assert "IGNORE" not in one(sql, read, write)
        with pytest.raises(SqlglotError):
            ferrosql.transpile(sql, read=read, write=write, unsupported_level=ErrorLevel.RAISE)
    assert "IGNORE NULLS OVER" in ferrosql.transpile(sql, read=read, write="postgres, version=19", unsupported_level=ErrorLevel.RAISE)[0]


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT DISTINCT ON (1) ROW_NUMBER() OVER (ORDER BY a) AS r, b FROM t ORDER BY 1",
        "SELECT DISTINCT ON (r) NTILE(2) OVER (ORDER BY a) AS r, b FROM t ORDER BY r, b DESC",
        "SELECT DISTINCT ON (1) COUNT(*) OVER (PARTITION BY a) + 1 AS n, b FROM t ORDER BY 1, b LIMIT 1",
    ],
)
def test_distinct_on_a_window_computes_it_first(sql: str) -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE t AS SELECT * FROM (VALUES (1, 'x'), (1, 'y'), (2, 'z'), (3, 'w')) AS v(a, b)")
    out = one(sql, "postgres", "databricks")
    assert db.execute(out).fetchall() == db.execute(sql).fetchall()


@pytest.mark.parametrize("dialect", ["duckdb", "postgres", "snowflake"])
def test_a_function_of_the_name_of_a_time_window_is_left_alone(dialect: str) -> None:
    for name in ("window", "session_window"):
        sql = f"SELECT {name}(1)"
        out = ferrosql.transpile(sql, read=dialect, write=dialect, unsupported_level=ErrorLevel.RAISE)
        assert out == [sql.replace(name, name.upper())]


@pytest.mark.parametrize("read", ["databricks", "spark"])
def test_a_time_window_is_printed_without_a_target_dialect(read: str) -> None:
    expression = ferrosql.parse_one("SELECT session_window(a, '1 minute') FROM t", read)
    assert "SESSION_WINDOW" in expression.sql(unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    "head", ["CREATE TEMP TABLE IF NOT EXISTS t AS", "CREATE TEMP TABLE t ON COMMIT DELETE ROWS AS"]
)
def test_the_view_for_a_temporary_ctas_reports_what_it_lacks(head: str) -> None:
    sql = f"{head} SELECT 1 AS a"
    assert one(sql, "postgres", "databricks") == "CREATE TEMPORARY VIEW t AS SELECT 1 AS a"
    with pytest.raises(SqlglotError):
        ferrosql.transpile(sql, read="postgres", write="databricks", unsupported_level=ErrorLevel.RAISE)


def test_the_target_version_decides_over_databricks_input() -> None:
    sql = "CREATE TEMPORARY TABLE t AS SELECT 1 AS a"
    view = "CREATE TEMPORARY VIEW t AS SELECT 1 AS a"
    assert one(sql, "databricks", "databricks, version=17.3") == view
    for write in ("databricks", "databricks, version=18.1"):
        assert one(sql, "databricks", write) == sql


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT DISTINCT ON (a) a, ROW_NUMBER() OVER (PARTITION BY a ORDER BY b DESC) AS rn, b FROM t ORDER BY a, rn",
        "SELECT DISTINCT ON (a) a, b FROM t ORDER BY a, ROW_NUMBER() OVER (PARTITION BY a ORDER BY b DESC)",
        "SELECT DISTINCT ON (ROW_NUMBER() OVER (PARTITION BY a ORDER BY b)) a, b FROM t "
        "ORDER BY ROW_NUMBER() OVER (PARTITION BY a ORDER BY b), b",
        "SELECT DISTINCT ON (COUNT(*) OVER (PARTITION BY a)) a, b FROM t ORDER BY COUNT(*) OVER (PARTITION BY a), b",
    ],
)
def test_distinct_on_holds_no_window_in_a_window(sql: str) -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE t AS SELECT * FROM (VALUES (1, 10), (1, 20), (2, 5)) AS v(a, b)")
    out = one(sql, "postgres", "databricks")
    assert db.execute(out).fetchall() == db.execute(sql).fetchall()


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT DISTINCT ON (r) *, RANK() OVER (ORDER BY a) AS r FROM t ORDER BY r, b",
        "SELECT DISTINCT ON (a) * FROM t ORDER BY a, ROW_NUMBER() OVER (ORDER BY b)",
    ],
)
def test_a_window_in_a_window_under_a_star_is_reported(sql: str) -> None:
    with pytest.raises(SqlglotError):
        ferrosql.transpile(sql, read="postgres", write="databricks", unsupported_level=ErrorLevel.RAISE)


def test_distinct_on_a_column_beside_a_quoted_alias() -> None:
    db = duckdb.connect()
    db.execute("CREATE TABLE t AS SELECT * FROM (VALUES (1), (2)) AS v(r)")
    out = one('SELECT DISTINCT ON (r) COUNT(*) OVER () AS "R" FROM t', "postgres", "databricks")
    assert db.execute(out).fetchall() == [(2,), (2,)]


@pytest.mark.parametrize("write", ["bigquery", "fabric", "mysql", "oracle", "postgres", "redshift", "sqlite", "tsql"])
def test_a_lambda_is_reported_where_there_are_none(write: str) -> None:
    sql = "SELECT TRANSFORM(xs, x -> x + 1), TRANSFORM(ys, (left, right) -> left - right) AS x FROM t"
    with pytest.raises(SqlglotError) as error:
        ferrosql.transpile(sql, read="databricks", write=write, unsupported_level=ErrorLevel.RAISE)
    assert str(error.value).count("Lambda expressions are not supported") == 1
    # the two cases of #23
    for case in ("SELECT TRANSFORM(xs, x -> x + 1)", "SELECT ARRAY_SORT(xs, (left, right) -> left - right)"):
        with pytest.raises(SqlglotError):
            ferrosql.transpile(case, read="databricks", write=write, unsupported_level=ErrorLevel.RAISE)


@pytest.mark.parametrize(
    ("read", "sql"),
    [
        ("postgres", "SELECT COALESCE(j -> 'a', '{}'), f(j -> 0, 1) FROM t"),
        ("mysql", "SELECT COALESCE(j -> '$.a', 1) FROM t"),
        ("duckdb", "SELECT COALESCE(j -> '$.a' ->> 'b', 'x') FROM t"),
        (None, "SELECT f(j -> 'a')"),
        ("postgres", "SELECT f(a => 1)"),
        ("duckdb", "SELECT [x + 1 FOR x IN xs] FROM t"),
    ],
)
def test_a_json_arrow_and_a_named_argument_are_no_lambda(read: str | None, sql: str) -> None:
    for write in ("postgres", "tsql", "bigquery"):
        try:
            ferrosql.transpile(sql, read=read, write=write, unsupported_level=ErrorLevel.RAISE)
        except SqlglotError as error:
            assert "Lambda" not in str(error)


# The token after `->` does not decide: the function, the parameters or the body do
@pytest.mark.parametrize(
    ("read", "write", "sql", "lambda_"),
    [
        ("duckdb", "postgres", "SELECT COALESCE(j -> 0, j) FROM t", False),
        ("singlestore", "mysql", "SELECT f(j -> 'a') FROM t", False),
        ("materialize", "postgres", "SELECT j -> 'a' FROM t", False),
        ("duckdb", "postgres", "SELECT j -> 0 FROM t", False),
        ("duckdb", "postgres", "SELECT ARRAY_SORT(j -> 'a') FROM t", False),
        ("duckdb", "postgres", "SELECT LIST_TRANSFORM(xs, x -> 'a') FROM t", True),
        ("duckdb", "postgres", "SELECT LIST_TRANSFORM(['x'], s -> 'a' || s)", True),
        ("databricks", "postgres", "SELECT TRANSFORM(xs, x -> TRUE) FROM t", True),
        ("databricks", "postgres", "SELECT my_fn(a, x -> x + 1) FROM t", True),
        ("databricks", "postgres", "SELECT my_fn(a, (x, y) -> 1) FROM t", True),
    ],
)
def test_what_tells_a_lambda_from_a_json_arrow(read: str, write: str, sql: str, lambda_: bool) -> None:
    try:
        ferrosql.transpile(sql, read=read, write=write, unsupported_level=ErrorLevel.RAISE)
        message = ""
    except SqlglotError as error:
        message = str(error)
    assert ("Lambda" in message) == lambda_, message


@pytest.mark.parametrize("write", ["databricks", "duckdb", "snowflake", "trino", "spark", "hive", "risingwave", ""])
def test_a_lambda_is_not_reported_elsewhere(write: str) -> None:
    ferrosql.transpile("SELECT TRANSFORM(xs, x -> x + 1)", read="databricks", write=write, unsupported_level=ErrorLevel.RAISE)
