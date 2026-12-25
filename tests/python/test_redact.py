"""`ferrosql.redact` and `ferrosql.fingerprint`: no value of the SQL may be in what they give."""

import logging

import pytest

import ferrosql

DIALECTS = ["databricks", "duckdb"]

# Every value holds `zz` or `987`, which nothing else here does.
LEAKY = [
    "SELECT 'zz', 987, 9.87e5, -987, - -987, +987, .987",
    "SELECT X'987A', N'zz', R'zz', r'zz', 'zz' 'zz', U&'zz', E'zz\\n', $$zz$$, $t$zz$t$",
    "SELECT B'987', 1_987, 987BD, 987L, 987Y, \"zz\"",
    "SELECT a FROM t WHERE b IN (987, 9870) AND c IN ('zz', NULL) AND d IN (DATE '1987-01-01')",
    "SELECT a /* zz 987 */ FROM t -- zz 987",
    "SELECT /*+ BROADCAST(zz, 987) */ a FROM t",
    "SELECT INTERVAL '987 day', INTERVAL 987 MONTH, INTERVAL '98-7' YEAR TO MONTH, INTERVAL '987 zz'",
    "SELECT DATE '1987-01-01', TIMESTAMP '1987-01-01 10:00:00', DATE_ADD(d, 987)",
    "SELECT DATEDIFF('zz', a, b)",
    "SELECT date_trunc('zz', d), EXTRACT('zz' FROM d), trunc(d, 'zz')",
    "SELECT DATE_FORMAT(d, 'zz-yyyy'), strftime(d, 'zz%Y'), to_date(x, 'zz')",
    "SELECT CAST('zz' AS ENUM('zz', 'zzz')), CAST(x AS VARCHAR(987)) COLLATE 'zz'",
    "SELECT 1 AS 'zz'",
    "SELECT * FROM 's3://zz/987.csv'",
    "SELECT col:field, col:['zz'], j->>'$.zz', j->'zz', m['zz'], json_extract(j, '$.zz')",
    "SELECT {'zz': 'zz'}, [987], MAP {'zz': 987}, named_struct('zz', 987)",
    "SET a = 'zz', b = zzz",
    "SET TIME ZONE 'zz'",
    "SET @v := 'zz'",
    "SHOW TABLES LIKE 'zz*'",
    "COPY INTO t FROM 's3://zz' FILEFORMAT = CSV",
    "COPY t TO 'zz.csv' (DELIMITER ';')",
    "CREATE SECRET s (TYPE S3, KEY_ID 'zz', SECRET 'zz')",
    "ATTACH 'zz.db' AS s",
    "PRAGMA memory_limit='987GB'",
    "CALL p('zz', 987)",
    "EXPLAIN SELECT 'zz'",
    "VACUUM t RETAIN 987 HOURS",
    "CREATE TABLE t (a INT DEFAULT 987 COMMENT 'zz') USING delta LOCATION '/zz' TBLPROPERTIES ('k' = 'zz')",
    "CREATE TABLE t (a INT) OPTIONS (path 'zz', user zz)",
    "CREATE FUNCTION f() RETURNS INT LANGUAGE PYTHON AS $$ zz = 987 $$",
    "ALTER TABLE t SET TBLPROPERTIES ('comment' = 'zz')",
    "COMMENT ON TABLE t IS 'zz'",
    "INSERT OVERWRITE DIRECTORY '/zz' SELECT 987",
    "LOAD DATA INPATH '/zz' INTO TABLE t",
    "SELECT * FROM t PIVOT (SUM(a) FOR b IN ('zz' AS x, 'zzz'))",
    "SELECT * FROM t VERSION AS OF 987",
    "SELECT * FROM read_files('s3://zz', format => 'zz')",
    "SELECT 'zz",
    "SELECT (('zz' 987",
    "SELECT 'zz'; SELECT zz FROM (SELECT 987",
    "THIS IS NOT SQL 'zz' 987",
]


@pytest.mark.parametrize("dialect", DIALECTS)
@pytest.mark.parametrize("sql", LEAKY)
def test_no_value_leaks(sql, dialect, caplog):
    caplog.set_level(logging.DEBUG)
    try:
        found = ferrosql.redact(sql, dialect)
    except ferrosql.SqlglotError as error:
        found = f"{error!r} {error.__context__!r} {error.__cause__!r}"
    for text in (found, caplog.text):
        assert "zz" not in text.lower(), text
        assert "987" not in text, text

    # The same for every expression of the tree, where the SQL parses
    try:
        trees = ferrosql.parse(sql, dialect)
    except ferrosql.SqlglotError:
        return
    caplog.clear()
    for node in (node for tree in trees if tree for node in tree.walk()):
        try:
            written = ferrosql.redact(node, dialect)
        except ferrosql.SqlglotError as error:
            written = str(error)
        # A tree keeps names written as strings (see the book), and a name is not a value
        if not any(sql.startswith(start) for start in ("SELECT 1 AS 'zz'", "SELECT * FROM 's3:")):
            assert "987" not in written, written
    assert "987" not in caplog.text


CASES = {
    "SELECT a FROM t WHERE b = 'x' AND c IN (1, 2, -3)": "SELECT a FROM t WHERE b = ? AND c IN (?)",
    "SELECT TRUE, FALSE, NULL, a IS NULL FROM t": "SELECT TRUE, FALSE, NULL, a IS NULL FROM t",
    "SELECT a FROM t WHERE b = -5 LIMIT 10": "SELECT a FROM t WHERE b = ? LIMIT ?",
    "SELECT a FROM t WHERE b IN (?, ?)": "SELECT a FROM t WHERE b IN (?)",
    "SELECT a FROM t WHERE b IN (c, 1)": "SELECT a FROM t WHERE b IN (c, ?)",
    "SELECT DATE_TRUNC('MONTH', d) FROM t": "SELECT DATE_TRUNC('MONTH', d) FROM t",
    "SELECT 'a'; SELECT 2": "SELECT ?; SELECT ?",
    "": "",
}


@pytest.mark.parametrize("dialect", DIALECTS)
@pytest.mark.parametrize("sql", CASES)
def test_redacted(sql, dialect):
    assert ferrosql.redact(sql, dialect) == CASES[sql]
    # Redacting again changes nothing
    assert ferrosql.redact(CASES[sql], dialect) == CASES[sql]


@pytest.mark.parametrize("dialect", DIALECTS)
def test_node_stays_as_it_is(dialect):
    tree = ferrosql.parse_one("SELECT a FROM t WHERE b = 'x' /* c */", dialect)
    before = tree.sql(dialect)
    assert ferrosql.redact(tree.args["where"].this, dialect) == "b = ?"
    assert tree.sql(dialect) == before


@pytest.mark.parametrize("dialect", DIALECTS)
def test_hex_number(dialect):
    # DuckDB's tokenizer here reads `0x987` as `0 AS x987`: refused, not half redacted
    try:
        assert ferrosql.redact("SELECT 0x987", dialect) == "SELECT ?"
    except ferrosql.SqlglotError:
        assert dialect == "duckdb"


def test_fingerprint():
    one = ferrosql.fingerprint("SELECT a FROM t WHERE b = 1", "duckdb")
    assert one == ferrosql.fingerprint("select a from t where b = 'two' -- three", "duckdb")
    assert hash(one) == hash(ferrosql.fingerprint("SELECT a FROM t WHERE b = 3", "duckdb"))
    # A change of this value needs a new version prefix
    assert one.digest == "v1:76fab025a066657c6f7b8037c3e0b824"
    for other in ("SELECT x FROM t WHERE b = 1", "SELECT a FROM T WHERE b = 1"):
        assert ferrosql.fingerprint(other, "duckdb").digest != one.digest
    assert ferrosql.fingerprint("SELECT a FROM t WHERE b = 1", "databricks").digest != one.digest
    node = ferrosql.parse_one("SELECT a FROM t WHERE b = 9", "duckdb")
    assert ferrosql.fingerprint(node, "duckdb") == one
