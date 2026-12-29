"""Statements from engine documentation that lost text or failed; sources in docs/fixes.md."""

import pytest

import ferrosql

duckdb = pytest.importorskip("duckdb")


def sql(statement, read, write=None):
    return ferrosql.transpile(statement, read=read, write=write or read)[0]


def run(statements):
    con = duckdb.connect()
    con.execute("SET TimeZone='UTC'")
    for statement in statements[:-1]:
        con.execute(statement)
    return con.execute(statements[-1]).fetchall()


def same(setup, statement, check=None):
    """The statement as written and as rewritten leave DuckDB in the same state."""
    rewritten = sql(statement, "duckdb")
    after = [check] if check else []
    assert run([*setup, rewritten, *after]) == run([*setup, statement, *after]), rewritten


PAIR = ["CREATE TABLE goal(k INT, v INT DEFAULT 7)", "INSERT INTO goal VALUES (1, 2)"]
FEED = ["CREATE TABLE feed(v INT, k INT)", "INSERT INTO feed VALUES (5, 1), (6, 2)"]


@pytest.mark.parametrize(
    "statement",
    [
        "UPDATE goal SET v = DEFAULT",
        "MERGE INTO goal USING feed USING (k) WHEN MATCHED THEN UPDATE BY NAME WHEN NOT MATCHED THEN INSERT BY NAME",
        "MERGE INTO goal USING feed USING (k) WHEN MATCHED THEN UPDATE BY POSITION WHEN NOT MATCHED THEN INSERT BY POSITION",
        "MERGE INTO goal USING feed USING (k) WHEN NOT MATCHED THEN INSERT DEFAULT VALUES",
    ],
)
def test_duckdb_writes(statement):
    same(PAIR + FEED, statement, "SELECT * FROM goal ORDER BY ALL")


@pytest.mark.parametrize("rename", ["RENAME pos TO spot", "RENAME box.a TO b"])
def test_duckdb_rename_without_column_keyword(rename):
    same(
        ["CREATE TABLE crate(pos INT, box STRUCT(a INT))"],
        f"ALTER TABLE crate {rename}",
        "SELECT sql FROM duckdb_tables()",
    )


@pytest.mark.parametrize(
    "statement",
    [
        "WITH RECURSIVE hop(node, far) USING KEY (node, max(far)) AS "
        "(SELECT 1, 10 UNION ALL SELECT node, far + 1 FROM hop WHERE far < 13) SELECT * FROM hop",
        "PIVOT (SELECT 2001 AS season, 3 AS goals) ON season USING sum(goals) * 100",
        "SELECT q.array[2], q.list[1] FROM (SELECT [4, 5] AS array, [6] AS list) AS q",
    ],
)
def test_duckdb_queries(statement):
    same([], statement)


CALLS = ["CREATE TABLE c(part VARCHAR, t TIMESTAMP)", "INSERT INTO c VALUES ('year', '2030-05-05')"]


@pytest.mark.parametrize(
    "statement",
    [
        "SELECT date_trunc(part, t) FROM c",
        "SELECT x::BIGINT ARRAY FROM (SELECT [1] AS x)",
        "SELECT [2]::BIGINT ARRAY",
        "SELECT time_bucket(INTERVAL 1 DAY, TIMESTAMPTZ '2030-01-01 12:00:00+00', 'Pacific/Apia')",
        "SELECT decode('a\\xff'::BLOB, 'replace')",
        "SELECT reduce([1, 2, 3], lambda x, y: x + y, 100)",
    ],
)
def test_duckdb_arguments_are_kept(statement):
    same(CALLS, statement)


def test_the_mode_of_duckdb_decode_is_no_charset_for_spark():
    assert sql("SELECT decode(b, 'replace') FROM t", "duckdb", "databricks") == "SELECT DECODE(b, 'utf-8') FROM t"


def test_postgres_date_trunc_of_a_column_unit():
    assert sql("SELECT date_trunc(part, t) FROM c", "postgres") == "SELECT DATE_TRUNC(part, t) FROM c"


@pytest.mark.parametrize("statement", ["SELECT RANDOM(1, 6)", "SELECT RANDOM(1.5, 2.5)"])
def test_postgres_random_range_keeps_both_bounds(statement):
    assert sql(statement, "postgres") == statement
    assert sql(statement, "postgres", "duckdb") == statement


def test_mysql_values_row_is_a_row():
    statement = "VALUES ROW(1, 'a'), ROW(2, 'b')"
    assert sql(statement, "mysql") == statement
    assert sql(statement, "mysql", "duckdb") == "VALUES (1, 'a'), (2, 'b')"
    assert sql("INSERT INTO t VALUES ROW(1, 2)", "mysql") == "INSERT INTO t VALUES (1, 2)"


def test_mysql_date_add_keeps_time_of_a_literal():
    out = sql("SELECT DATE_ADD('2030-05-05 23:59:59', INTERVAL 2 SECOND)", "mysql", "duckdb")
    assert str(run([out])[0][0]) == "2030-05-06 00:00:01"


def test_mysql_from_unixtime_keeps_format():
    out = sql("SELECT FROM_UNIXTIME(86400, '%Y/%m/%d')", "mysql", "duckdb")
    assert run([out]) == [("1970/01/02",)]


@pytest.mark.parametrize("read", ["databricks", "spark", "hive", "clickhouse", "duckdb", "mysql"])
@pytest.mark.parametrize("value", ["default.f(b)", "default.t.c", "default + 1"])
def test_update_value_starting_with_a_name_default(read, value):
    for statement in (
        f"UPDATE t SET a = {value}",
        f"MERGE INTO t USING s ON t.k = s.k WHEN MATCHED THEN UPDATE SET a = {value}",
    ):
        assert value.lower() in sql(statement, read).lower().replace('"', "").replace("`", "")


@pytest.mark.parametrize("read", ["databricks", "duckdb", "mysql", "postgres"])
def test_update_set_default_is_the_keyword(read):
    assert sql("UPDATE t SET a = default, b = 1", read).endswith("SET a = DEFAULT, b = 1")


@pytest.mark.parametrize("read", ["doris", "starrocks"])
def test_from_unixtime_with_a_java_format_still_gives_the_time(read):
    out = sql("SELECT FROM_UNIXTIME(86400, 'yyyy-MM-dd HH:mm:ss')", read, "duckdb")
    assert run([out])[0][0].year == 1970, out


def test_mysql_values_row_keeps_comment_and_alias():
    assert "/* c */" in sql("VALUES ROW(1, 2) /* c */", "mysql")
    assert sql("VALUES (1, 2) AS t(a, b)", "duckdb", "mysql") == "VALUES ROW(1, 2) AS t(a, b)"


def nested(call):
    expression = "x"
    for _ in range(16):
        expression = call.format(expression)
    return f"SELECT {expression}"


@pytest.mark.parametrize(
    "read, call",
    [("duckdb", "time_bucket(INTERVAL 1 DAY, {}, 'A/B')"), ("postgres", "random({}, 9)")],
)
def test_nested_calls_are_parsed_once(read, call):
    assert sql(nested(call), read)


def test_time_bucket_with_a_zone_keeps_its_type():
    node = ferrosql.parse_one("SELECT time_bucket(INTERVAL 1 DAY, t, 'A/B')", read="duckdb").selects[0]
    assert type(node).__name__ == "DateBin"
    assert node.sql("duckdb").endswith("t, 'A/B')")


def test_postgres_random_range_keeps_its_comment():
    assert "/* c */" in sql("SELECT random(1, 6) /* c */", "postgres")
