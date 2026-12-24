"""Transpiling to DuckDB: branches of sqlglot/generators/duckdb.py that its own tests leave out."""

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
    ],
    "spark": [
        "SELECT MAKE_INTERVAL(1, 2), MAKE_TIMESTAMP(1, 2, 3, 4, 5, 6, 'UTC'), NEXT_DAY(d, 'TU'), FROM_UTC_TIMESTAMP(t, 'z'), SPACE(3), OVERLAY(a PLACING b FROM 2 FOR 3)",
        "SELECT ARRAY_REPEAT(x, 3), ARRAY_POSITION(a, 1), SLICE(a, -2, 1), SORT_ARRAY(a, FALSE), MAP_FROM_ARRAYS(a, b), BOOL_OR(x), URL_ENCODE(u), URL_DECODE(u), FORMAT_NUMBER(x, 2)",
    ],
    "postgres": [
        "SELECT AGE(a, b), JUSTIFY_DAYS(i), ENCODE(x, 'hex'), GENERATE_SERIES(1, 3), x ~* 'a', OVERLAY(a PLACING b FROM 2)",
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


if __name__ == "__main__":
    unittest.main()
