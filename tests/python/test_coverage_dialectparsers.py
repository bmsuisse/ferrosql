"""The dialect parsers, against sqlglot: trees, SQL written back and errors."""

import re
import unittest

from parity import SQLGLOT_ERRORS, Differences, ferrosql, sqlglot

# dialects every case is also written to, besides its own
WRITES = ("", "duckdb", "spark", "tsql")

def calls(name, count=4, args=("a", "'b'", "3", "4", "5")):
    """A function with every number of arguments."""
    return [f"SELECT {name}({', '.join(args[:n])})" for n in range(count + 1)]


CASES = {
    "snowflake": [
        "SELECT * FROM DIRECTORY(@s) x", "SELECT * FROM @s:a", "SELECT * FROM @~/a(x)", "CREATE TABLE t (a INT) WITH MASKING", "ALTER TABLE t SET MASKING", "CREATE TABLE t (a DECIMAL, b CHAR)", "SELECT NOT x", "COPY INTO DIRECTORY 1", "CREATE TABLE t (a INT) MATERIALIZED x", "PUT a @s x",
        "SELECT DATE_PART()", "SELECT DATE_PART(,)", "SELECT TRY_CAST(x AS BOOLEAN)", "SELECT * FROM @s (FILE_FORMAT => 'a' foo)", "SELECT * FROM @\"s\"/a-b.c, t", "SELECT * FROM SEMANTIC_VIEW(v METRICS a WHERE b WHERE c)",
        "SELECT * FROM SEMANTIC_VIEW(v WHERE a x", "SELECT * FROM t WHERE x NOT LIKE ALL ('a')", "COPY INTO DIRECTORY", "COPY INTO DIRECTORY a.b FROM t", "SELECT FLATTEN(a, b, c, d, e, f, g)", "SELECT GENERATOR(1, 2, 3)", "SELECT FLATTEN(INPUT => 1, FOO => 2)",
        "SELECT GET_PATH(x, 'a]')", "SELECT CAST(x AS INT), CAST(x AS VARCHAR)", "SELECT LISTAGG(x) OVER ()", "ALTER TABLE t SWAP WITH u", "SHOW TERSE FOO", "CREATE TABLE t (a INT) WITH x = 1",
        "ALTER SESSION SET a = 1, b = 2", "CREATE TABLE t (a INT) IGNORE x", "CREATE VIEW v COPY GRANTS IGNORE NULLS", "CREATE TABLE t (a INT) SECURE", "CREATE TEMP VIEW v AS SELECT 1", "CREATE TABLE t (a INT PROJECTION POLICY 'x')",
        "CREATE TABLE t (a INT) ROW FORMAT SERDE 'x'", "CREATE TABLE t (a INT) WITH ROW ACCESS POLICY p ON a", "SELECT $1, $a, #x", "SELECT * FROM t WHERE a = $x.y", "SELECT POSITION(a, b)", "SELECT SUBSTRING()", "SET x", "SET (a) = 1", "UNSET a",
        "SHOW TABLES IN ACCOUNT", "SHOW TABLES IN SCHEMA", "SHOW TABLES IN CLASS a.b", "SHOW TABLES IN x.y.z STARTS WITH 'a'", "SELECT IFF(a, 1, 2), {'a': 1}, [1]",
        "ALTER SESSION SET a = 1", "ALTER SESSION UNSET a, b", "ALTER SESSION SET x", "ALTER TABLE t UNSET TAG a, b",
        "SELECT @stage/x", "SELECT * FROM @s/a.csv (PATTERN => 'x')", "SELECT * FROM @s (FILE_FORMAT => 'f', PATTERN => '.*')",
        "SELECT * FROM 'file://x' (FILE_FORMAT => f)", "LIST @s", "LS @s/path PATTERN = 'x'", "LIST", "LS s",
        "SELECT x NOT REGEXP 'a'", "SELECT x RLIKE 'a'", "SELECT x NOT ILIKE ANY ('a')", "SELECT x NOT IN (1)", "SELECT x NOT BETWEEN 1 AND 2", "SELECT x NOT IS NULL",
        "SELECT DATE_PART(YEAR, x)", "SELECT DATE_PART('yy' FROM x)", "SELECT DATE_PART(x)", "SELECT DATE_PART(foo, x)", "SELECT DATE_PART(TIMEZONE_HOUR, x::TIMESTAMP_TZ)",
        "COPY INTO DIRECTORY 'a' FROM t", "SELECT * FROM DIRECTORY(@s)", "SELECT * FROM DIRECTORY(s)", "SELECT * FROM @s", "SELECT * FROM x.@s",
        "SELECT * FROM IDENTIFIER('t')", "SELECT * FROM IDENTIFIER($v) AS a",
        "UNDROP TABLE t", "UNDROP DYNAMIC TABLE t", "UNDROP EXTERNAL VOLUME v", "UNDROP ICEBERG TABLE t", "UNDROP DATABASE d", "UNDROP FOO x", "UNDROP",
        "SELECT * FROM SEMANTIC_VIEW(v METRICS a DIMENSIONS b WHERE c > 1)", "SELECT * FROM SEMANTIC_VIEW(v METRICS a FOO b)", "SELECT * FROM SEMANTIC_VIEW(v FACTS a METRICS b FACTS c)",
        "SELECT * FROM SEMANTIC_VIEW(v)", "SELECT * FROM SEMANTIC_VIEW(v DIMENSIONS a, b WHERE)",
        "SELECT SUBSTRING(x, 0)", "SELECT SUBSTR(x, 1, 2)", "SELECT SUBSTRING(x FROM 1 FOR 2)",
        "SELECT CAST(x AS BOOLEAN), TRY_TO_BOOLEAN(x), TO_BOOLEAN(x)", "SELECT TRY_CAST(x AS VARCHAR(2)), CAST(x AS CHAR(1) ON NULL)",
        "SELECT CAST('a' AS DATE FORMAT 'x')", "SELECT CAST(x AS VARCHAR NOT NULL)", "SELECT CAST('2020' AS DATE), CAST(x AS DATE)",
        "SELECT * EXCLUDE a FROM t",
        *calls("BIT_SHIFTLEFT"), *calls("BIT_SHIFTRIGHT"), *calls("BITSHIFTLEFT"), *calls("UNICODE"), *calls("STRTOK_TO_ARRAY"),
        *calls("BITAND"), *calls("BITORAGG"), *calls("SEARCH"), *calls("SEARCH_IP"), *calls("REGEXP_SUBSTR", 5),
        "SELECT SEARCH((a, b), 'x', ANALYZER => 'y', SEARCH_MODE => 'z')", "SELECT SEARCH(a, 'x', foo => 'y')", "SELECT SEARCH(a, 'x', 'y', 'z', 'w')",
        "SELECT SEARCH(a, 'x', SEARCH_MODE => 'z', 'y')", "SELECT SEARCH(a, 'x', ANALYZER => 'y', ANALYZER => 'z')",
        "SELECT GENERATOR(ROWCOUNT => 1, TIMELIMIT => 2)", "SELECT GENERATOR(1, 2)", "SELECT GENERATOR(ROWCOUNT => 1, ROWCOUNT => 2)", "SELECT GENERATOR(1, ROWCOUNT => 2)",
        "SELECT FLATTEN(INPUT => x, PATH => 'a', OUTER => TRUE, RECURSIVE => FALSE, MODE => 'BOTH')", "SELECT FLATTEN(x, 'a', TRUE, FALSE, 'o', 6)", "SELECT FLATTEN(foo => 1, x)",
        "SELECT RANDSTR(1, 2)", "SELECT STRTOK(x)", "SELECT STRTOK(x, ',', 1, 2)",
        "SELECT DATE_TRUNC('day', CAST(x AS TIME))", "SELECT DATE_TRUNC(x, CAST(y AS TIME))", "SELECT DATE_TRUNC(1, x::TIME)", "SELECT DATE_TRUNC('week', x::TIMESTAMP)",
        "SELECT DATE_TRUNC('day')", "SELECT DATE_TRUNC()",
        "SELECT x:a[0].b, x:\"a b\", x['1'], GET_PATH(x, 'a[0]'), GET_PATH(x, 1)", "SELECT x:1", "SELECT GET_PATH(x, 1.5)", "SELECT GET_PATH(x, '[')", "SELECT GET_PATH(x, y)", "SELECT GET_PATH(x)",
        "SELECT CAST(x AS NUMBER), CAST(x AS DECIMAL(10)), CAST(x AS FLOAT), CAST(x AS NUMERIC(10, 2)), CAST(x AS BIGINT)", "SELECT '1'::NUMBER", "SELECT DECIMAL '1'",
        "SELECT LISTAGG(x, ',') WITHIN GROUP (ORDER BY y)", "SELECT LISTAGG(x)", "SELECT LISTAGG()",
        "SHOW TABLES", "SHOW FOO", "SHOW", "SHOW PRIMARY KEYS IN SCHEMA a.b", "SHOW TERSE SCHEMAS IN DATABASE d", "SHOW OBJECTS IN x", "SHOW COLUMNS IN VIEW v",
        "SHOW TABLES IN a.b", "SHOW TABLES IN DATABASE", "SHOW USERS LIKE 'a' LIMIT 1 FROM 'b'", "SHOW TABLES WITH PRIVILEGES a, b",
        "CREATE TABLE t WITH MASKING POLICY p (a INT)", "CREATE TABLE t (a INT) MASKING POLICY p", "CREATE TABLE t (a INT) ROW ACCESS POLICY p ON (a)",
        "CREATE TABLE t (a INT) ROW FORMAT DELIMITED", "CREATE TABLE t (a INT) ROW x", "CREATE SECURITY INTEGRATION i TYPE = SAML2", "CREATE TABLE t (a INT) SECURITY INTEGRATION",
        "CREATE TABLE t (a INT) SECURITY x", "CREATE TABLE t (a INT) MATERIALIZED", "CREATE TABLE t (a INT) NETWORK", "CREATE TABLE t (a INT) MASKING", "CREATE TABLE t (a INT) ICEBERG",
        "ALTER SESSION SET @v = 1", "SET (a, b) = (1, 2)", "SET a = 1, b = 2", "SELECT POSITION('a' IN x), POSITION('a', x, 2), CHARINDEX('a', x)",
        "CREATE VIEW v COPY GRANTS AS SELECT 1", "CREATE VIEW v COPY x AS SELECT 1", "CREATE TABLE t (a INT) COPY", "CREATE OR REPLACE TABLE t COPY GRANTS AS SELECT 1",
        "CREATE TEMP TABLE t (a INT)", "CREATE TABLE t (a INT) TEMPORARY", "CREATE TABLE t (a INT) TEMP x", "CREATE TABLE t (a INT) TEMPLATE", "CREATE TABLE t (a INT) USING TEMPLATE (SELECT 1)",
        "CREATE TABLE t (a INT) USING x", "CREATE TABLE t (a INT) TEMPLATE x",
        "CREATE TABLE t (a INT) WITH ROW ACCESS POLICY a.b ON (a)", "CREATE TABLE t (a INT) AGGREGATION POLICY p", "CREATE TABLE t (a INT WITH MASKING POLICY a.b USING (a))",
        "CREATE TABLE t (a INT PROJECTION POLICY a.b.c)", "CREATE TABLE t (a INT PROJECTION POLICY p)", "CREATE TABLE t (a INT WITH TAG (k='v'))", "CREATE TABLE t (a INT WITH x)", "CREATE TABLE t (a INT WITH)",
        "CREATE TABLE t (a INT) WITH TAG (k = 'v')",
        "PUT 'file://a' @s", "PUT file://a @s OVERWRITE = TRUE", "PUT a b", "PUT @x", "PUT", "GET @s 'file://a'",
        "ALTER SESSION SET \"a\" = 'b', c = d", "ALTER SESSION UNSET \"a\"", "ALTER SESSION UNSET 1",
    ],
    "clickhouse": [
        "SELECT a ?", "SELECT a FROM t ORDER BY a WITH", "SELECT x IN", "SELECT x GLOBAL IN", "SELECT countIf()", "ALTER TABLE t REPLACE PARTITION", "SELECT * FROM t FINAL SAMPLE 1", "SELECT a FROM t ORDER BY (+1)", "SELECT a FROM t ORDER BY +0",
        "CREATE TABLE t ON CLUSTER (a INT)", "CREATE TABLE t ON CLUSTER", "CREATE MATERIALIZED VIEW v REFRESH EVERY 1 HOUR RANDOMIZE FOR x TO t AS SELECT 1", "CREATE MATERIALIZED VIEW v REFRESH EVERY 1 HOUR DEPENDS ON TO t AS SELECT 1",
        "ALTER TABLE t MODIFY )", "SELECT {a:", "SELECT splitByChar('ab', x)", "SELECT splitByChar(x, y)", "INSERT INTO t VALUES",
        "CREATE TABLE t (a INT, INDEX i a TYPE minmax GRANULARITY 1) ENGINE=MergeTree", "ALTER TABLE t MODIFY x", "ALTER TABLE t MODIFY COLUMN a INT",
        "ALTER TABLE t MODIFY TTL d + INTERVAL 1 DAY", "ALTER TABLE t MODIFY", "ALTER TABLE t MODIFY ORDER BY a", "ALTER TABLE t MODIFY SQL SECURITY INVOKER",
        "ALTER TABLE t REPLACE PARTITION '1' FROM u", "ALTER TABLE t REPLACE PARTITION '1'", "ALTER TABLE t REPLACE x", "ALTER TABLE t REPLACE",
        "SELECT * FROM view(SELECT 1)", "SELECT * FROM t INTO OUTFILE 'a' FORMAT CSV", "SELECT 1 FORMAT Null", "SELECT 1 SETTINGS a = 1 FORMAT TabSeparated",
        *calls("REGEXP_EXTRACT"), *calls("REGEXPEXTRACT", 3), *calls("REGEXP_SUBSTR", 3), *calls("LENGTH", 2), *calls("LENGTHUTF8", 2),
        *calls("toStartOfMicrosecond", 2, ("x", "'UTC'")), *calls("toStartOfMillisecond", 2, ("x", "'UTC'")), *calls("toStartOfMinute", 2, ("x", "'UTC'")),
        *calls("toStartOfHour", 2, ("x", "'UTC'")), *calls("toStartOfQuarter", 2, ("x", "'UTC'")), *calls("toStartOfSecond", 2, ("x", "'UTC'")), *calls("toStartOfFoo", 1),
        *calls("DATE_DIFF", 4, ("'day'", "a", "b", "'UTC'")), *calls("DATEDIFF", 2, ("'day'", "a")),
        *calls("splitByChar"), *calls("splitByChar", 3, ("','", "x", "2")), *calls("splitByString", 3, ("'ab'", "x", "2")), *calls("splitByRegexp", 3, ("'a'", "x", "2")),
        *calls("positive", 2), *calls("positiveModulo", 2), *calls("splitByWhitespace", 2), *calls("visitParamExtractInt", 3),
        "SELECT +1", "SELECT +x", "SELECT +(1)", "SELECT +-1",
        "SELECT a FROM t ORDER BY a WITH FILL", "SELECT a FROM t ORDER BY a DESC WITH FILL FROM 1 TO 2 STEP 3", "SELECT a FROM t ORDER BY 1 DESC, -1, +1 WITH FILL STALENESS 1",
        "SELECT a FROM t ORDER BY", "SELECT a FROM t ORDER BY a, ", "SELECT ORDER BY",
        "SELECT a ? b : c", "SELECT a ? b", "SELECT {x: UInt32}", "SELECT {x: UInt32", "SELECT {x UInt32}", "SELECT {'x': Int}", "SELECT {a: 1}",
        "SELECT map(a, b)", "SELECT map()", "SELECT map(a)", "SELECT STRUCT(1)",
        "SELECT x GLOBAL IN (1)", "SELECT x GLOBAL NOT IN t", "SELECT x GLOBAL y", "SELECT x GLOBAL", "SELECT x GLOBAL NOT y",
        *calls("and"), *calls("or"), *calls("xor"),
        "SELECT quantiles(0.5)(x)", "SELECT countIf(DISTINCT a, b)", "SELECT argMax(DISTINCT a, b, c)", "SELECT sum(DISTINCT a)",
        "CREATE TABLE t ON CLUSTER c (a INT)", "CREATE TABLE t ON x (a INT)", "DROP TABLE t ON CLUSTER '{c}'", "DROP TABLE t ON",
        "CREATE MATERIALIZED VIEW v REFRESH EVERY 1 HOUR OFFSET 5 MINUTE RANDOMIZE FOR 1 SECOND DEPENDS ON a, b APPEND TO t AS SELECT 1",
        "CREATE MATERIALIZED VIEW v REFRESH AFTER 1 HOUR TO t AS SELECT 1", "CREATE MATERIALIZED VIEW v REFRESH EVERY TO t AS SELECT 1",
        "CREATE MATERIALIZED VIEW v REFRESH EVERY 1 HOUR OFFSET TO t AS SELECT 1", "CREATE MATERIALIZED VIEW v REFRESH EVERY 1 HOUR RANDOMIZE FOR TO t AS SELECT 1",
        "CREATE MATERIALIZED VIEW v REFRESH EVERY 1 HOUR DEPENDS ON", "CREATE MATERIALIZED VIEW v REFRESH 1 HOUR AS SELECT 1",
        "CREATE TABLE t (a INT, INDEX i a TYPE bloom_filter(0.1) GRANULARITY 2)", "CREATE TABLE t (a INT, INDEX i (a) TYPE minmax)", "CREATE TABLE t (a INT, INDEX i a)",
        "CREATE TABLE t (a INT, INDEX i a GRANULARITY 1)",
        "INSERT INTO t VALUES (1), (2)", "INSERT INTO t VALUES ()", "SELECT * FROM VALUES (1, 2, 3)", "SELECT * FROM VALUES ()", "SELECT * FROM t, VALUES ()", "INSERT INTO t VALUES",
        "DETACH TABLE t", "DETACH t", "DETACH DATABASE IF EXISTS d ON CLUSTER c PERMANENTLY SYNC", "DETACH FOO x", "DETACH",
    ],
    "tsql": [
        "SELECT x::y.z", "SELECT a FOR UPDATE OF b", "CREATE PROCEDURE a.b.c AS x", "CREATE FUNCTION a.b() RETURNS INT",
        "SELECT x::[a]", "SELECT x::'a'", "EXEC @p", "EXEC @p x", "SELECT a OPTION (OPTIMIZE FOR UNKNOWN, TABLE HINT(a), FAST 1)", "SELECT a FOR XML RAW, TYPE, BINARY BASE64", "SELECT a FOR JSON PATH x", "CREATE PROCEDURE p WITH x AS SELECT 1",
        "CREATE FUNCTION f AS x", "CREATE PROC p(@a INT)", "CREATE TABLE t (a INT) WITH (x = 1) TEXTIMAGE_ON y", "CREATE TEMPORARY TABLE t (a INT)", "CREATE TEMPORARY TABLE t (a INT) WITH (x = 1)", "CREATE TABLE t (a INT UNIQUE (b))",
        "CREATE TABLE t (CONSTRAINT c UNIQUE (a) WITH (x = 1) ON y)", "SELECT FORMAT(x, y, z, w)", "SELECT DATEDIFF(day, -1, x)", "SELECT DATENAME()", "SELECT CONVERT(x)", "SELECT ISNULL(a)",
        "SELECT JSON_ARRAYAGG(a ORDER BY b NULL ON NULL)", "SELECT a OPTION (RECOMPILE)", "SELECT a FOR XML PATH('x'), ELEMENTS", "SELECT a::b",
        "SELECT x::f(1)", "SELECT x::y", "SELECT geography::Point(1, 2)", "SELECT x::1", "SELECT CAST(a AS INT)::b", "SELECT x::",
        "EXEC p @a = 1, @b = DEFAULT", "EXEC p @a", "EXEC p @a + 1", "EXEC @r = p 1, 'a' OUTPUT", "EXECUTE p WITH RECOMPILE", "EXEC sp_executesql N'SELECT 1'",
        "SELECT DATEPART(yy, x)", "SELECT DATEPART('x', y)", "SELECT DATEPART([day], y)", "SELECT DATEPART(1, y)", "SELECT DATEPART(y)", "SELECT DATEPART(y, x, z)",
        "SELECT NEXT VALUE FOR s", "SELECT NEXT VALUE FOR s OVER (ORDER BY a)", "SELECT next FROM t", "SELECT NEXT value",
        ";WITH a AS (SELECT 1) /* c */ MERGE t USING a ON 1 = 1 WHEN MATCHED THEN DELETE;", "/* c */ MERGE INTO t USING s ON t.a = s.a WHEN MATCHED THEN DELETE",
        "SELECT a OPTION(FOO)", "SELECT a OPTION(HASH JOIN, MAXDOP 2, )", "SELECT a OPTION()", "SELECT a OPTION",
        "SELECT a FOR BROWSE", "SELECT a FOR XML", "SELECT a FOR JSON AUTO, ROOT('r')", "SELECT a FOR UPDATE", "SELECT a FOR x", "SELECT a FOR",
        "CREATE PROCEDURE p AS SELECT 1", "CREATE PROC dbo.p (@a INT) AS SELECT 1", "CREATE FUNCTION f(@a INT) RETURNS INT AS BEGIN RETURN 1 END",
        "CREATE PROCEDURE [p] @a INT, @b INT = 1 OUTPUT AS SELECT 1", "CREATE FUNCTION dbo.f() RETURNS TABLE AS RETURN SELECT 1",
        "CREATE TABLE #t (a INT)", "SELECT a INTO #t FROM u", "SELECT a INTO ##t FROM u", "CREATE TABLE ##t (a INT) WITH (x = 1)",
        "CREATE TABLE t (a INT, CONSTRAINT c PRIMARY KEY CLUSTERED (a))", "CREATE TABLE t (a INT, CONSTRAINT c UNIQUE NONCLUSTERED (a DESC))",
        "CREATE TABLE t (a INT, CONSTRAINT c CLUSTERED (a))", "CREATE TABLE t (a INT, CONSTRAINT c INDEX x (a))", "CREATE TABLE t (a INT, CONSTRAINT c CHECK (a > 1))",
        "CREATE TABLE t (a INT, CONSTRAINT c (a))", "CREATE TABLE t (a INT, CONSTRAINT c x (a))",
        "UPDATE t SET a = 1 OPTION (LOOP JOIN)", "UPDATE t SET a = 1", "UPDATE t WITH PARTITIONS (1)",
        "TRUNCATE TABLE t WITH (PARTITIONS (1, 2 TO 3))", "TRUNCATE TABLE t WITH x",
        "CREATE TABLE t (a INT NOT NULL, b INT NULL, c AS (a + 1) PERSISTED NOT NULL, d AS a, e INT NOT FOR REPLICATION)",
        "CREATE TABLE t (c AS a PERSISTED NULL)", "CREATE TABLE t (c AS a NOT NULL)",
        *calls("TIMEFROMPARTS", 5), *calls("YEAR", 2), *calls("MONTH", 2), *calls("DATETIMEFROMPARTS", 5), *calls("HASHBYTES", 3), *calls("HASHBYTES", 3, ("'SHA1'", "x", "y")),
        *calls("HASHBYTES", 3, ("'md5'", "x", "y")), *calls("HASHBYTES", 3, ("'SHA2_256'", "x", "y")), *calls("HASHBYTES", 3, ("'SHA2_512'", "x", "y")), *calls("HASHBYTES", 3, ("a", "x", "y")),
        *calls("FORMAT", 3, ("x", "'yyyy'", "'en'")), *calls("FORMAT", 3, ("x", "'d'", "'en'")), *calls("FORMAT", 3, ("x", "'N2'", "'en'")), *calls("FORMAT", 3, ("x", "y", "'en'")),
        *calls("FORMAT", 2, ("x", "1")), "SELECT FORMAT(1.5, 'c', 'de-de')",
        *calls("EOMONTH", 3, ("a", "1", "2")), *calls("SUSER_NAME", 1), *calls("STRING_AGG", 3, ("a", "','")),
        *calls("DATEADD", 4, ("day", "1", "x")), *calls("DATEDIFF", 4, ("day", "a", "b")),
        "SELECT DATEDIFF(day, 0, x)", "SELECT DATEDIFF(day, 100000000, x)", "SELECT DATEDIFF(day, -100000000, x)", "SELECT DATEDIFF(day, 1.5, x)", "SELECT DATEDIFF(day, '0', x)",
        "SELECT DATEDIFF(foo, a, b)", "SELECT DATEDIFF('day', a, b)", "SELECT DATEDIFF([day], a, b)", "SELECT DATEDIFF(a.b, a, b)", "SELECT DATEDIFF(1, a, b)", "SELECT DATENAME(mm, x)", "SELECT DATENAME(x)",
        "SELECT DATEDIFF_BIG(day, 99999999999999999999, x)",
        "SELECT PARSENAME('a.b.c', 1)", "SELECT PARSENAME('a.b', 0)", "SELECT PARSENAME('a.b', 3)", "SELECT PARSENAME('a', -1)", "SELECT PARSENAME(x, 1)", "SELECT PARSENAME('a.b', x)",
        "SELECT PARSENAME('a.b', '1')", "SELECT PARSENAME('a.b', 1.5)", "SELECT PARSENAME('a.b', 99999999999999999999)", "SELECT PARSENAME('a.b.c.d.e', 1)", "SELECT PARSENAME('a')", "SELECT PARSENAME('a', 1, 2)",
    ],
    "sqlite": [
        "SELECT * FROM t WHERE a MATCH 'b'", "SELECT IF(a, b, c)", "SELECT STRING_AGG(a)", "CREATE TABLE t (a INT) WITHOUT ROWID, STRICT", "SELECT x IS DISTINCT", "SELECT x IS 1 + 2", "CREATE TABLE t (a, b, PRIMARY KEY (a COLLATE x COLLATE y))", "CREATE TABLE t (a INT ON CONFLICT ROLLBACK)",
        "SELECT a MATCH 'b'", "SELECT a NOT MATCH b", *calls("EDITDIST3"), *calls("JSON_GROUP_ARRAY"), *calls("SQLITE_VERSION"), *calls("LEVENSHTEIN"),
        "SELECT x IS y", "SELECT x IS NOT y", "SELECT x IS NOT NULL", "SELECT x IS DISTINCT FROM y", "SELECT x IS", "SELECT x IS NOT",
        "CREATE TABLE t (a TEXT, PRIMARY KEY (a COLLATE nocase))", "CREATE TABLE t (a TEXT, PRIMARY KEY (a COLLATE 'nocase' DESC))", "CREATE TABLE t (a TEXT, PRIMARY KEY (a ASC, b))",
        "CREATE TABLE t (a TEXT, PRIMARY KEY (a COLLATE))", "SELECT IF(a, b)", "SELECT IF a THEN b END", "SELECT GROUP_CONCAT(a)", "SELECT STRING_AGG(a, ',')", "SELECT STRING_AGG()",
        "CREATE TRIGGER x BEFORE INSERT ON t BEGIN SELECT 1; SELECT 2; END", "CREATE TEMP TRIGGER x AFTER DELETE ON t BEGIN DELETE FROM u; END; SELECT 1", "CREATE TEMPORARY TRIGGER x BEGIN SELECT 1; END",
        "EXPLAIN QUERY PLAN CREATE TRIGGER x BEGIN SELECT 1; END", "EXPLAIN CREATE TRIGGER x BEGIN SELECT 1; END", "SELECT 1; ; CREATE TRIGGER x BEGIN SELECT 1; END",
        "SELECT 0x1F, x'ff'", "SELECT 0XaB", "SELECT 0x1_F", "SELECT 0xffffffffffffffffffffffffffffffffff",
        "CREATE TABLE t (a INT PRIMARY KEY ON CONFLICT REPLACE)", "CREATE TABLE t (a INT UNIQUE ON CONFLICT foo)", "CREATE TABLE t (a INT) WITHOUT ROWID", "CREATE TABLE t (a INT) WITHOUT x", "CREATE TABLE t (a INT) WITHOUT",
    ],
    "spark2": [
        "SET a = b", "SET a = `b`", "SELECT DATE_TRUNC(x)",
        "SELECT AND(a, b)", "SELECT OR(a, b, c)", "SELECT AND()", "SELECT OR()", "SELECT AND(a)",
        *calls("to_utc_timestamp", 3, ("x", "'UTC'")), *calls("from_utc_timestamp", 3, ("x", "'UTC'")), "SELECT TO_UTC_TIMESTAMP(NULL, 'a')",
        *calls("BIGINT", 2, ("x", "y")), *calls("DATE_TRUNC", 3, ("'mm'", "x", "y")), *calls("DATE_TRUNC", 2, ("x", "y")), *calls("DIV", 3, ("a", "b", "c")),
        "SELECT DIV(a + 1, b - 2), DIV(a, b + 1)", *calls("SHIFTLEFT", 3), *calls("TRUNC", 2, ("x", "'mm'")),
        "SELECT * FROM t LATERAL VIEW EXPLODE(x) v AS y", "INSERT INTO t SELECT 1", "ALTER TABLE t CHANGE COLUMN a a INT",
        "SELECT * FROM (SELECT 1) PIVOT (SUM(a) FOR b IN ('x' AS y))", "SELECT * FROM t PIVOT (SUM(a) FOR b IN (c.d))",
        "SET a.b.c = 1", "SET a = x", "SET a = 1 + 2", "SET spark.sql.x = true", "SET a =", "SET a = @",
        "SELECT TRANSFORM(a) USING 'cat' AS b FROM t", "SELECT a FROM t WHERE TRANSFORM(x, y -> y)",
        "CREATE TABLE t AS (SELECT 1) ORDER BY 1", "CREATE TABLE t AS (x)", "CACHE TABLE t AS (SELECT 1) LIMIT 1",
    ],
    "bigquery": [
        "SELECT JSON_OBJECT(1, 2, 3)", "SELECT JSON_OBJECT([1], 2)", "SELECT * FROM AI.FORECAST(TABLE t, x => )", "SELECT * FROM FEATURES_AT_TIME(TABLE t, num_rows => 1, )", "SELECT * FROM VECTOR_SEARCH(TABLE t, 'c', )", "SELECT * FROM VECTOR_SEARCH(TABLE t, 'c', TABLE q, x)",
        "EXPORT DATA OPTIONS (a = 1) SELECT 1", "SELECT * FROM a.b.c.d.e", "SELECT * FROM `a`.`b`.`c`.`d`", "SELECT NET.", "SELECT DATE_TRUNC()", "SELECT * FROM t PIVOT (SUM(a) FOR b IN (x.y))", "SELECT * FROM `a-b.c_20200101`",
        *calls("GENERATE_INT"), *calls("GENERATE_DOUBLE"), "SELECT AI.GENERATE_INT('a', connection_id => 'c')", "SELECT AI.GENERATE_DOUBLE(MODEL m, TABLE t)",
        "SELECT AI.GENERATE_INT(('a', x), endpoint => 'e')", "SELECT * FROM ML.GENERATE_EMBEDDING(MODEL m, TABLE t)",
        "SELECT DATE_TRUNC(x, WEEK(MONDAY))", "SELECT DATE_TRUNC(x, WEEK())", "SELECT DATE_TRUNC(x, WEEK(a, b))",
        *calls("JSON_STRIP_NULLS", 3, ("x", "'$.a'", "include_arrays => FALSE")), "SELECT JSON_STRIP_NULLS(x, foo => 1)",
        "SELECT JSON_STRIP_NULLS(x, remove_empty => TRUE)", "SELECT * FROM a.b-c.d", "SELECT * FROM `a.b.c`", "SELECT * FROM `a.b`.c", "SELECT * FROM region-us.INFORMATION_SCHEMA.TABLES",
        "SELECT * FROM `proj.ds.INFORMATION_SCHEMA.TABLES`", "SELECT * FROM `d.com:p.ds.t`",
        "SELECT * FROM t PIVOT (SUM(a) FOR b IN (1, -1, -0, +2))", "SELECT * FROM t PIVOT (SUM(a) AS s FOR b IN (1, -2, 'x', 3 AS y))",
        "SELECT * FROM t PIVOT (SUM(a), COUNT(a) FOR (b, c) IN ((1, -2)))", "SELECT * FROM t PIVOT (SUM(a) FOR b IN (0x1, 99999999999999999999))",
        "SELECT DATE '2020-13', TIMESTAMP '2020-01-01 10:00:00'", "SELECT * FROM t_20200101", "SELECT * FROM a.`b.c`",
        "SELECT JSON_OBJECT()", "SELECT JSON_OBJECT('a', 1)", "SELECT JSON_OBJECT(['a'], [1])", "SELECT JSON_OBJECT(['a'], [1, 2])", "SELECT JSON_OBJECT(", "SELECT JSON_OBJECT(,)",
        "SELECT * FROM AI.FORECAST(TABLE t, data_col => 'a')", "SELECT * FROM AI.FORECAST((SELECT 1), 'x')", "SELECT * FROM AI.FORECAST()", "SELECT * FROM AI.FORECAST(TABLE t, 1)",
        "SELECT * FROM AI.FORECAST(TABLE t, x, data_col => 'a')", "SELECT * FROM FEATURES_AT_TIME(TABLE t, 1, num_rows => 2)",
        "SELECT * FROM FEATURES_AT_TIME(TABLE t, '2020', )", "SELECT * FROM VECTOR_SEARCH(TABLE t, 'c', TABLE q, 'qc', top_k => 1)", "SELECT * FROM VECTOR_SEARCH(TABLE t, 'c', (SELECT 1), 5)",
        "SELECT * FROM VECTOR_SEARCH(TABLE t, 'c', TABLE q, foo => 1)", "SELECT * FROM VECTOR_SEARCH(TABLE t, 'c', query_value => [1.0])",
        "EXPORT DATA OPTIONS (uri = 'a') AS SELECT 1", "EXPORT DATA WITH CONNECTION c OPTIONS (uri = 'a') AS SELECT 1", "EXPORT DATA AS SELECT 1",
        "SELECT NET.HOST(x)", "SELECT SAFE.foo(x)", "SELECT a.b.foo(1)", "SELECT x.NET.HOST(1)",
    ],
    "redshift": [
        "SELECT PGDATE_PART('y', x)", "SELECT OBJECT_TRANSFORM(x KEEP 'a', 'b' SET 'c', 1)", "SELECT OBJECT_TRANSFORM(x)", "SELECT OBJECT_TRANSFORM(x SET 'a', 1)",
        "SELECT OBJECT_TRANSFORM(x KEEP)", *calls("CONVERT_TIMEZONE", 4, ("'a'", "'b'", "x", "y")), *calls("SPLIT_TO_ARRAY", 3, ("x", "';'", "y")),
        *calls("ARRAY_CONTAINS", 4, ("x", "1", "TRUE", "y")), *calls("APPROXIMATE_COUNT_DISTINCT", 2),
        "SELECT APPROXIMATE COUNT(DISTINCT x)", "SELECT APPROXIMATE PERCENTILE_DISC(0.5) WITHIN GROUP (ORDER BY x)", "SELECT APPROXIMATE x", "SELECT APPROXIMATE SUM(x)",
        "SELECT CONVERT(INT, x)", "SELECT CONVERT(x, y, z)", "SELECT STRTOL(x, 16)", "SELECT * FROM t AS a, a.b AS c, c.d", "SELECT * FROM t, t.x.y AS z AT i",
        "SELECT DATEADD(month, 1, x), DATE_DIFF(day, a, b)", "CREATE TABLE t (a INT) DISTKEY(a) SORTKEY(b) DISTSTYLE ALL",
    ],
    "teradata": [
        "SELECT * FROM t WHERE a = 'x'XC", "SELECT * FROM t SAMPLE .", "SELECT CAST(x AS INT) (FORMAT 'a') FROM a.TD_SYSFNLIB.f(1)",
        "SELECT CURTIME (FORMAT 'HH'), CURDATE (FORMAT 'YY')", "SELECT CURRENT_TIME (FORMAT 'HH')", "SELECT DATE (FORMAT 'YY')", "SELECT * FROM a.b(1)", "SELECT * FROM a.b.c(1) x", "LOCKING TABLE t FOR ACCESS x", "SELECT x (TITLE)", "SELECT x (NAMED)",
        "SELECT a, ", "SELECT x (FORMAT 'a', TITLE 'b', NAMED c)", "REPLACE x",
        *calls("CARDINALITY"), *calls("CHARACTERS"), *calls("CURDATE"), *calls("CURTIME"), *calls("INDEX"), "SELECT CURTIME, CURDATE, CURRENT_TIME", "SELECT a.CURTIME", "SELECT TRANSLATE(x USING LATIN_TO_UNICODE WITH ERROR)",
        "SELECT '00'XC", "SELECT 'zz'XC", "SELECT _utf8 'a'", "SELECT 'a' XCV",
        "LOCKING ROW FOR ACCESS SELECT 1", "LOCKING TABLE t FOR READ", "LOCKING TABLE t FOR READ x", "LOCKING ROW FOR ACCESS",
        "SELECT CAST(x AS DATE FORMAT 'YYYY')", "UPDATE t FROM u SET a = 1", "UPDATE t FROM u SET a = 1 WHERE b", "UPDATE t FROM u",
        *[f"SELECT * FROM t SAMPLE {n}" for n in ("0.5", "0.05", "0.005", "1.5", "100", "0.50", "0.1234", "0.0", "1, 2", "x", "1e-2", ".25")],
        "CREATE TABLE t (a INT) PRIMARY INDEX (a) PARTITION BY RANGE_N(a BETWEEN 1 AND 2 EACH 1)", "CREATE TABLE t (a INT) PARTITION BY RANGE_N(a BETWEEN 1, 3 AND 9)",
        "SELECT * FROM TABLE(f(1)) AS t", "SELECT * FROM TD_SYSFNLIB.f(1)", "SELECT * FROM a.b.c", "SELECT * FROM a.b.", "SELECT * FROM a.b.f(", "SELECT * FROM a.b.f(1 x",
        "SELECT * FROM a..b", "SELECT TOP 1 a FROM t", "SELECT * FROM t SAMPLE", "SELECT x (TITLE 'y'), z (NAMED w), v (FORMAT '9') FROM t", "SELECT x (CASESPECIFIC 1) FROM t",
        "SELECT x (INT, FORMAT '9') FROM t", "SELECT (a) (NAMED b)", "SELECT a FROM t WHERE (a) (TITLE)", "SELECT f(x (INT), y)",
        "COLLECT STATISTICS ON t COLUMN a", "CREATE TABLE t (a INT), NO FALLBACK, CHECKSUM = DEFAULT", "CREATE TABLE t, NO BEFORE JOURNAL (a INT)",
        "CREATE VOLATILE TABLE t (a INT) ON COMMIT PRESERVE ROWS", "CREATE TABLE t (a INT) SQL SECURITY x", "REPLACE VIEW v AS SELECT 1",
        "CREATE PROCEDURE p SQL SECURITY INVOKER BEGIN END", "SET QUERY_BAND = 'a' FOR SESSION VOLATILE", "SET QUERY_BAND = 'a' UPDATE FOR TRANSACTION", "SET QUERY_BAND = x FOR SESSION", "SET QUERY_BAND = NONE FOR",
    ],
    "exasol": [
        "CREATE TABLE t (a INT COMMENT IS 'x', b INT COMMENT)", "SELECT a LOCAL", "SELECT x REGEXP_LIKE y",
        *calls("APPROXIMATE_COUNT_DISTINCT"), *calls("CURDATE"), *calls("EDIT_DISTANCE"), *calls("FROM_POSIX_TIME"), *calls("HASH_SHA"), *calls("HASH_SHA1"),
        *calls("HASH_MD5"), *calls("HASHTYPE_MD5"), *calls("NOW"), *calls("REGEXP_LIKE"), *calls("REGEXP_SUBSTR", 5), *calls("USER"), *calls("VAR_POP"),
        *calls("DATE_TRUNC", 3, ("'month'", "x", "y")), *calls("ADD_DAYS", 3), *calls("DAYS_BETWEEN", 3), *calls("CONVERT_TZ", 5), *calls("NULLIFZERO", 2), *calls("ZEROIFNULL", 2),
    ],
    "hive": [
        "ALTER TABLE t CHANGE a a STRING AFTER b", "ALTER TABLE t CHANGE COLUMN a a INT FIRST",
        "ALTER TABLE t CHANGE COLUMN a a TYPE INT", "ALTER TABLE t CHANGE COLUMN a TYPE", "ALTER TABLE t REPLACE COLUMNS", "SET a = ${", "SELECT TRANSFORM(a)",
        "SELECT TRANSFORM(a, b) USING 'x' FROM t", "SELECT TRANSFORM(a) ROW FORMAT DELIMITED RECORDWRITER 'w' USING 'x' AS (c INT) ROW FORMAT DELIMITED RECORDREADER 'r' FROM t",
        "SELECT TRANSFORM(a) USING 'x' AS c, d FROM t", *calls("ISNOTNULL"), *calls("GET_JSON_OBJECT", 3, ("x", "'$.a'", "y")), *calls("MAP", 4), *calls("YEAR", 2),
        "SELECT MAP(*)", "SELECT GET_JSON_OBJECT(x, 1)", "SELECT GET_JSON_OBJECT(x, '[')", "SELECT GET_JSON_OBJECT(x, y)",
        "ALTER TABLE t CHANGE COLUMN a TYPE BIGINT", "ALTER TABLE t CHANGE a TYPE INT", "ALTER TABLE t CHANGE a b INT COMMENT 'c'", "ALTER TABLE t CHANGE a", "ALTER TABLE t CHANGE a b",
        "ALTER TABLE t REPLACE x", "ALTER TABLE t REPLACE COLUMNS (a INT, b STRING)", "ALTER TABLE t REPLACE COLUMNS ()",
        "SET hivevar:a = 1", "SET a = ${b}", "SET ${a} = b", "SET a = ${x:y}", "SET a = ${'x'}", "SET a = ${x:'y'}", "SELECT ${'a'}, ${1:2}",
        "CREATE TABLE t (a INT) USING DELTA",
    ],
    "mysql": [
        "SELECT TIMESTAMPADD(a, b, c, d)", "ALTER TABLE t MODIFY a INT GENERATED ALWAYS AS (1) STORED", "CREATE TABLE t (a INT GENERATED ALWAYS AS (b) STORED NOT NULL)", "ALTER TABLE t CHANGE COLUMN a b",
        "ALTER TABLE t CHANGE a b FIRST", "SHOW FULL", "SHOW GLOBAL", "CREATE TABLE t (a INT) PARTITION BY RANGE (a) ((", "SELECT TIMESTAMPADD(1, 2, 3)",
        "ALTER TABLE t ALTER INDEX i VISIBLE", "ALTER TABLE t ALTER INDEX i INVISIBLE", "ALTER TABLE t ALTER INDEX i x", "ALTER TABLE t ALTER INDEX i",
        "SELECT MID(a, 1, 2), SUBSTR(a FROM 1)", "CREATE TABLE t (a CHAR(1) ASCII, b CHAR(1) UNICODE, c INT ZEROFILL INVISIBLE)",
        "SELECT a MEMBER OF (b)", "SELECT a SOUNDS LIKE b", *calls("TIMESTAMPADD", 4, ("DAY", "1", "x")), "SELECT TIMESTAMPADD(x.y, 1, z)", "SELECT TIMESTAMPADD(a, b)",
        *calls("WEEK", 3), *calls("WEEKOFYEAR", 2), *calls("YEAR", 2),
        "ALTER TABLE t MODIFY", "ALTER TABLE t MODIFY a", "ALTER TABLE t MODIFY a INT FIRST", "ALTER TABLE t CHANGE a", "ALTER TABLE t CHANGE a b", "ALTER TABLE t CHANGE a b INT", "ALTER TABLE t CHANGE COLUMN a b INT AFTER c",
        "ALTER TABLE t MODIFY 1", "ALTER TABLE t CHANGE 1 2", "ALTER TABLE t CHANGE a 1",
        "CREATE TABLE t (a INT, b INT AS (a + 1) STORED, c INT GENERATED ALWAYS AS (a) VIRTUAL, d INT AS (a))", "CREATE TABLE t (b INT GENERATED ALWAYS AS IDENTITY STORED)",
        "CREATE TABLE t (b INT GENERATED BY DEFAULT AS IDENTITY VIRTUAL)",
        "CREATE TABLE t (a INT, INDEX i (a) KEY_BLOCK_SIZE = 1 USING BTREE WITH PARSER p COMMENT 'c' VISIBLE ENGINE_ATTRIBUTE = 'x' SECONDARY_ENGINE_ATTRIBUTE = 'y')",
        "CREATE TABLE t (a INT, INDEX i (a) SECONDARY_ENGINE_ATTRIBUTE 'y' INVISIBLE)", "CREATE TABLE t (a INT, INDEX i (a) USING)",
        "SHOW TABLES", "SHOW FOO", "SHOW", "SHOW GLOBAL STATUS", "SHOW ENGINE x STATUS", "SHOW BINLOG EVENTS IN 'a' FROM 1 LIMIT 2, 3", "SHOW BINLOG EVENTS LIMIT 2", "SHOW BINLOG EVENTS LIMIT",
        "SHOW COUNT", "SHOW PROFILE FOR QUERY 1",
        "CREATE TABLE t (a INT) PARTITION BY RANGE (a) (PARTITION p VALUES LESS THAN (1))", "CREATE TABLE t (a INT) PARTITION BY RANGE (a)", "CREATE TABLE t (a INT) PARTITION BY RANGE (a) ()",
        "CREATE TABLE t (a INT) PARTITION BY LIST (a) (PARTITION p VALUES IN (1))", "CREATE TABLE t (a INT) PARTITION BY LIST (a)",
    ],
    "postgres": [
        "SELECT MATCH(a, b) AGAINST ('x' IN BOOLEAN MODE)", "SELECT a @@ b", "SELECT 0x__1", "CREATE FUNCTION f(IN OUT x INT)",
        "SELECT a::udt.x, CAST(b AS s.t.u)", "SELECT a -> 1 -> 'b'", "SELECT LEVENSHTEIN_LESS_EQUAL(a, b, c, d, e, f, g)", "SELECT JSON_EXTRACT_PATH(a)", "CREATE FUNCTION f(a.b INT)", "SELECT 0x", "SELECT U&'a'",
        "SELECT STRING_AGG(a, ',')", "SELECT STRING_AGG()", "SELECT ~a", "SELECT RLIKE a", "SELECT MATCH(a) AGAINST('b')", "SELECT MATCH(TABLE t) AGAINST('b')",
        "SELECT a -> 'b', a ->> 1, a #> 'c', a #>> 'd', a ? 'e', a ?| b, a ?& c", "SELECT a -> b.c, a ->> (1 + 1)",
        *calls("WIDTH_BUCKET", 5), *calls("UUID", 2), *calls("MAKE_INTERVAL", 3), "SELECT MAKE_INTERVAL(years => 1, 2, mins => 3, foo => 4)", "SELECT MAKE_INTERVAL(1, 2, 3, 4, 5, 6, 7, 8)",
        "SELECT '1 day'::INTERVAL, INTERVAL '1.5', INTERVAL '.5', INTERVAL '1x', INTERVAL ' 2 '",
        *calls("LEVENSHTEIN_LESS_EQUAL", 6), "SELECT 0x1F", "SELECT 0x1_f", "SELECT 0x_1", "SELECT 0x1__2", "SELECT 0x1_", "SELECT 0xffffffffffffffffffffffffffffffffff", "SELECT x'1F'", "SELECT 0b1_0",
        "CREATE FUNCTION f(OUT x INT, INOUT y TEXT, IN z INT, VARIADIC w INT[]) RETURNS INT", "CREATE FUNCTION f(out INT)", "CREATE FUNCTION f(in out int)", "CREATE FUNCTION f(inout x)", "CREATE FUNCTION f(x out)", "CREATE FUNCTION f(out)",
        "SELECT user, session_user, \"a\"", "CREATE TABLE t (a INT, EXCLUDE USING gist (a WITH &&) INCLUDE (b) WITH (x=1))", "CREATE TABLE t (a INT, UNIQUE (a) INCLUDE (b) DEFERRABLE)",
        "CREATE TABLE t (a INT, PRIMARY KEY (a) INCLUDE (b) INITIALLY DEFERRED)", "SELECT JSON_EXTRACT_PATH(a, b)", "SELECT JSON_EXTRACT_PATH(a, 'b', c)", "SELECT a::s.t", "SELECT CAST(a AS s.t[])", "SELECT CAST(a AS s.)",
    ],
    "oracle": [
        "SELECT TIMESTAMPTZ 'x'", "SELECT CHAR 'a'", "SELECT a.b.c FROM t",
        "SELECT a FROM t WHERE b.* ", "SELECT PRIOR a", "SELECT INTERVAL '1' DAY", "SELECT TIMESTAMP 'x', DATE 'y'", "SELECT XMLTABLE('a' PASSING b)", "SELECT a.b(+)", "INSERT INTO 1 VALUES (1)", "SELECT CAST('a' AS CHAR) FROM t STORAGE",
        "CREATE TABLE t (a INT) ORGANIZATION INDEX STORAGE (INITIAL 1)", "CREATE TABLE t (a INT) STORAGE x", "SELECT TABLE(x) FROM t", *calls("CONVERT", 3), *calls("L2_DISTANCE", 3),
        *calls("VARIANCE", 2), *calls("ADD_MONTHS", 3), "CREATE GLOBAL TEMPORARY TABLE t (a INT)", "CREATE GLOBAL TABLE t (a INT)", "CREATE PRIVATE TEMPORARY TABLE t (a INT)", "CREATE PRIVATE x",
        "SELECT a@dblink, b.c@d, e(+)", "SELECT @x", "INSERT INTO t a VALUES (1)", "INSERT INTO t AS a VALUES (1)", "INSERT INTO t (a) VALUES (1)", "INSERT INTO (SELECT 1) VALUES (1)", "INSERT INTO t.u v (a) SELECT 1",
        "SELECT DATE '2020-01-01', TIMESTAMP '2020-01-01 1:2:3', DECIMAL '1', INT '2', TIMESTAMPTZ '2020'",
    ],
    "duckdb": [
        "SELECT MAX(a, 1.5)", "SELECT x:y", "SELECT a FROM b: c", "SELECT LAMBDA x, y x", "SELECT a ~ 'b' ESCAPE 'c'", "SELECT a -> b ->> c",
        "SELECT ~x", "SELECT x SIMILAR TO y", "SELECT x NOT ~~~ y", "SELECT LAMBDA x", "SELECT /* a */ y: /* b */ 1", "FORCE CHECKPOINT x", "SELECT a FROM t SAMPLE 10%", "SHOW ALL", "SELECT MIN()", "SELECT MAX(a, b, c) OVER ()",
        "SELECT @x", "SELECT @(x + 1)", "DETACH x", "DETACH DATABASE IF EXISTS x", "DISCONNECT", "FORCE INSTALL x", "FORCE CHECKPOINT", "FORCE x", "INSTALL x FROM y", "SHOW TABLES",
        *calls("MAX", 3), *calls("MIN", 3), "SELECT MAX(DISTINCT a, 2)", "SELECT QUANTILE(a, 0.5), QUANTILE_CONT(a, 0.5), QUANTILE_DISC(a)",
        "SELECT a FROM t TABLESAMPLE 1", "SELECT a ~ b, a !~ b, a ~~ b, a ~* b", *calls("STRPTIME", 3), *calls("XOR", 3),
        *calls("DATE_TRUNC", 3, ("'century'", "x", "y")), *calls("DATE_TRUNC", 2, ("x", "y")), "SELECT CAST(x AS DECIMAL), CAST(x AS VARCHAR(2)), CAST(x AS BLOB)",
        "SELECT LAMBDA x : x + 1", "SELECT LIST_TRANSFORM(a, LAMBDA x : x)", "SELECT LAMBDA x, y", "SELECT LAMBDA(x)", "SELECT lambda FROM t", "SELECT /* c */ x : 1 /* d */, y: a + b",
        "SHOW ALL TABLES", "SHOW ALL x", "SHOW x", "SHOW", "SELECT a & b | c ^ d << 1 >> 2", "SELECT a ?? b", "SELECT a && b", "SELECT a @> b <@ c", "SELECT a ^@ b",
        "SELECT a -> 'b', a ->> 'c', a || b, a <-> b, a <=> b",
    ],
    "doris": [
        "SELECT DATETIME '2020-01-01 00:00:00.123'", "SELECT TIMESTAMP '2020'", "SELECT DATE '2020'", "ALTER TABLE t MODIFY COLUMN a INT, ADD COLUMN b INT", "ALTER TABLE t MODIFY COLUMN a INT COMMENT 'a''b'",
        "ALTER TABLE t MODIFY COLUMN a COMMENT 'it''s', MODIFY COLUMN b INT COMMENT ''", "CREATE TABLE t (a INT) PARTITION BY RANGE (a) (", "CREATE TABLE t (a INT) PARTITION BY",
        "SELECT DATETIME '2020-01-01 00:00:00'", "SELECT CAST(x AS DATETIME)", "SELECT DATETIME '2020'", "SELECT DECIMALV3 '1'", "SELECT TRY_CAST(x AS DATETIME(3))",
        "CREATE TABLE t (a INT) UNIQUE KEY (a)", "CREATE TABLE t (a INT) BUILD IMMEDIATE", "CREATE MATERIALIZED VIEW v BUILD DEFERRED REFRESH AUTO ON MANUAL AS SELECT 1",
        "CREATE TABLE t (a INT) KEY", "CREATE TABLE t (a INT) PROPERTIES ('a'='b')",
        *calls("NAMED_STRUCT", 4, ("'a'", "1", "'b'", "2")), *calls("NAMED_STRUCT", 2), *calls("MAP", 4), *calls("DATE_TRUNC", 2, ("x", "'day'")),
        "ALTER TABLE t MODIFY COMMENT 'x'", "ALTER TABLE t MODIFY COMMENT", "ALTER TABLE t MODIFY COMMENT x", "ALTER TABLE t MODIFY COLUMN a INT", "ALTER TABLE t MODIFY COLUMN a COMMENT 'x'",
        "ALTER TABLE t MODIFY COLUMN a INT COMMENT 'y'", "ALTER TABLE t MODIFY", "ALTER TABLE t MODIFY PARTITION p SET ('a'='b')", "ALTER TABLE t MODIFY ENGINE TO x", "ALTER TABLE t MODIFY a INT NOT NULL",
        "CREATE TABLE t (a INT) PARTITION BY RANGE (a) (FROM (1) TO (2) INTERVAL 1 DAY)", "CREATE TABLE t (a INT) PARTITION BY LIST (a) (PARTITION p VALUES IN ('1'))",
    ],
    "prql": [
        "from t filter a ==", "from t aggregate {coalesce a}", "from t select", "from t derive {x}", "from t aggregate {min a, max b, stddev c}", "from t take",
        "from t", "from t aggregate {sum a}", "from t aggregate {sum}", "from t aggregate {count a, average b}", "from t aggregate {foo a}", "from t aggregate {sum a", "from t aggregate sum a",
        "from t filter a == null", "from t filter null != a", "from t filter a != null && b == 1", "from t filter null == null", "from t derive {x = a + 1, y = x * 2}",
        "from t select {a, b} take 2", "from t take 2..5", "from t sort {a, -b}", "from t sort {a, -b", "from t sort a",
        "from t append u", "from t remove u", "from t intersect u", "from t append", "from t derive {", "from t select {a", "select 1", "1 + 2", "", "from", "x from t",
        "from t derive x = 1 select x from u", "from t filter a filter b",
    ],
    "singlestore": [
        "SELECT CAST(a AS VECTOR(3, I8))", "SELECT CAST(a AS VECTOR(3, x))", "SELECT CAST(a AS VECTOR(3))", "SELECT CAST(a AS VECTOR)", "ALTER TABLE t CHANGE a b", "ALTER TABLE t CHANGE a", "ALTER TABLE t CHANGE",
        *[f"SHOW {s}" for s in ("GROUPS FOR ROLE r", "GROUPS FOR USER u", "ROLES FOR USER u", "ROLES FOR GROUP g", "STATUS EXTENDED", "USERS FOR ROLE r", "USERS FOR GROUP g", "FOO", "GROUPS", "USERS")],
        *calls("REDUCE", 4), *calls("JSON_BUILD_ARRAY", 2), *calls("TIME_BUCKET", 4),
    ],
    "trino": [
        "SELECT JSON_QUERY(a, 'b' x)", "CREATE FUNCTION f() RETURNS INT BEGIN RETURN 1; x END", "CREATE FUNCTION f() RETURNS INT BEGIN x: y END",
        "SELECT JSON_QUERY(a, 'b')", "SELECT JSON_QUERY(a)", "SELECT JSON_QUERY(a, 'b' WITH WRAPPER)", "SELECT JSON_VALUE(a, 'b')", "SELECT LISTAGG(a, ',') WITHIN GROUP (ORDER BY a)",
        "SELECT FROM_ISO8601_TIMESTAMP(x)", *calls("APPROX_PERCENTILE", 5), "SELECT CAST('2020-01-01 1:2:3' AS TIMESTAMP)", "SELECT TIMESTAMP '2020-01-01 10:00:00.123456'",
        "CREATE FUNCTION f() RETURNS INT BEGIN RETURN 1; END", "CREATE FUNCTION f() RETURNS INT BEGIN RETURN 1", "CREATE FUNCTION f() RETURNS INT BEGIN 1; END",
        "CREATE FUNCTION f() RETURNS INT BEGIN", "CREATE FUNCTION f() RETURNS INT BEGIN SELECT 1; END", "CREATE FUNCTION f() RETURNS INT BEGIN x: LOOP RETURN 1; END LOOP; END",
        "CREATE FUNCTION f() RETURNS INT BEGIN IF a THEN RETURN 1; END IF; REPEAT SET x = 1; UNTIL x END REPEAT; END",
    ],
    "presto": [
        "SELECT DATE_FORMAT(x, y)", "SHOW STATS FOR (SELECT 1)", "SELECT 1 -- a;b", "SELECT INTERVAL '1' YEAR TO", "SELECT 1; -- c",
        "SHOW TABLES", "SHOW STATS x", "SHOW STATS FOR t", "SHOW TABLES LIKE 'a' ESCAPE 'b'", "SHOW TABLES LIKE 'a' ESCAPE", "SHOW TABLES LIKE", "SHOW FOO",
        *calls("WITH_TIMEZONE", 3), *calls("DATE_FORMAT", 2, ("x", "'%Y'")), *calls("DATE_PARSE", 2, ("x", "'%Y-%m'")), "SELECT DATE_PARSE(x, y)", "SELECT DATE_FORMAT(x, '%%x')",
        *calls("TO_CHAR", 2, ("x", "'yyyy'")), "SELECT TO_CHAR(x, y)",
        "SELECT 1; SELECT 2", "SELECT INTERVAL '1' YEAR TO MONTH", "SELECT INTERVAL '1' DAY", "SELECT INTERVAL - /* c */ '1' DAY", "SELECT INTERVAL -1 /* c */ DAY", "SELECT - /* c */ INTERVAL '1' DAY",
    ],
    "databricks": [
        "OPTIMIZE t ZORDER BY (,)", "SELECT a FROM t OPTIMIZE ZORDER BY",
        "SELECT REGR_SXY(DISTINCT a, b), REGR_SYY(DISTINCT a, b)", "SELECT a ?:: INT", "OPTIMIZE t ZORDER BY (a.b.c.d.e.f)", "OPTIMIZE t ZORDER BY (a AS b)", "OPTIMIZE t ZORDER BY (a.b.c.d)",
        "OPTIMIZE t ZORDER BY ()", "OPTIMIZE t ZORDER BY a", "OPTIMIZE t ZORDER BY (1)", "OPTIMIZE t WHERE x = 1 ZORDER BY (a, b)",
    ],
    "dremio": [
        "SELECT CURRENT_DATE_UTC", *calls("TO_DATE", 3, ("x", "'YYYY'", "1")), *calls("DATE_ADD", 4, ("x", "1", "y")), *calls("DATE_SUB", 3, ("x", "CAST(1 AS INTERVAL DAY)", "y")),
        *calls("DATETYPE", 5, ("2020", "1", "2")), "SELECT DATETYPE(a, b, c)",
    ],
    "tableau": [*calls("FINDNTH"), *calls("COUNTD", 2), "SELECT IF a THEN b ELSEIF c THEN d END", "SELECT [a]"],
    "drill": [*calls("TO_CHAR", 3, ("x", "'yyyy-MM-dd'", "y")), *calls("ILIKE", 3), *calls("REPEATED_COUNT", 2)],
    "risingwave": [
        "SELECT +a", "CREATE TABLE t (a INT, WATERMARK FOR a AS a - INTERVAL '1' SECOND)", "CREATE TABLE t (a INT, WATERMARK x)", "CREATE TABLE t (a INT, WATERMARK FOR a)", "CREATE TABLE t (WATERMARK)",
        "CREATE SOURCE s (a INT) INCLUDE KEY AS k", "CREATE SOURCE s INCLUDE header 'h' VARCHAR AS k", "CREATE SOURCE s INCLUDE header 'h' AS k", "CREATE SOURCE s INCLUDE header AS k",
        "CREATE SOURCE s FORMAT PLAIN ENCODE JSON (a='b')", "CREATE SOURCE s FORMAT PLAIN ENCODE JSON", "CREATE SOURCE s KEY ENCODE BYTES",
    ],
    "starrocks": [
        "SELECT * FROM t PIVOT (SUM(a) FOR (b, c) IN ((1, 'x'), (2, 'y') AS z))", "SELECT * FROM t PIVOT (SUM(a) FOR b IN (1, 2))", "SELECT * FROM t PIVOT", "SELECT * FROM t PIVOT (",
        "CREATE TABLE t (a INT SUM, b INT REPLACE_IF_NOT_NULL)", *calls("TIME_SLICE", 4, ("x", "INTERVAL 1 DAY", "FLOOR")), *calls("UNNEST", 2), "SELECT a FOO",
    ],
    "materialize": [
        "SELECT MAP['a' => 1]", "SELECT MAP(SELECT a, b FROM t)", "SELECT MAP", "SELECT MAP[", "SELECT MAP[]", "SELECT MAP['a' => 1", "SELECT MAP 'a'", "SELECT LIST[1]", "SELECT a :: INT LIST",
        "SELECT f(a => 1)",
    ],
    "spark": [
        "SELECT {a}", "SELECT SUBSTR(x, 1), SUBSTRING(x, 0, 2), LISTAGG(x)", *calls("TRY_ELEMENT_AT", 3), *calls("LIKE", 3), *calls("ILIKE", 3), *calls("TIMESTAMP_NTZ", 2),
    ],
    "athena": ["EXECUTE s", "USING EXTERNAL FUNCTION f(a INT) RETURNS INT LAMBDA 'l' SELECT f(1)", "UNLOAD (SELECT 1) TO 's3://a'", "SELECT 1", "CREATE TABLE t (a INT)", "DROP TABLE t"],
    "druid": [*calls("JSON_VALUE", 3, ("x", "'$.a'")), "SELECT MOD(a, b)"],
    "fabric": ["CREATE TABLE t (a VARCHAR, b CHAR, c VARCHAR(2), d INT)", "CREATE TABLE t (a INT)", "CREATE VIEW v AS SELECT 1"],
    "dax": [
        "EVALUATE ROW(\"a\", MAX(x, 1), \"b\", MIN(x))", "DEFINE VAR a = 1 VAR b EVALUATE t", "DEFINE VAR 1 EVALUATE t", "EVALUATE FILTER(t, a IN {})",
        "EVALUATE FILTER(t, a && b || c)", "EVALUATE FILTER(t, AND(a, b) && OR(c))", "EVALUATE FILTER(t, TRUE && FALSE())", "EVALUATE ROW(\"a\", MAX(), \"b\", MIN(x))",
        "EVALUATE ROW(\"a\", DIVIDE(1, 2), \"b\", DIVIDE(1), \"c\", ISBLANK(x), \"d\", ISBLANK(a = 1))", "EVALUATE ROW(\"a\", DATE(2000, 1, 1), \"b\", DATE(x, 1, 1), \"c\", DATE(-1, 1, 1), \"d\", DATE(1))",
        "DEFINE VAR = EVALUATE t", "DEFINE VAR a = 1 VAR A = 2 EVALUATE ROW(\"x\", a)", "DEFINE VAR a EVALUATE t", "DEFINE VAR a = EVALUATE t", "EVALUATE", "EVALUATE ORDER BY a", "DEFINE VAR a = 1 x",
        "EVALUATE t;;EVALUATE u", ";", "EVALUATE TOPN(1)", "EVALUATE FILTER(t, a IN {1, 2})", "EVALUATE FILTER(t, a IN (1, 2))", "EVALUATE FILTER(t, a IN {1)", "EVALUATE FILTER(t, a IN b)",
    ],
}


def run(package, sql, read):
    try:
        trees = package.parse(sql, read=read)
        written = []
        for write in (read, *WRITES):
            try:
                written.append([tree.sql(write) if tree else "" for tree in trees])
            except Exception as e:  # noqa: BLE001
                written.append(failure(e))
        return "ok", [repr(tree) for tree in trees], written
    except Exception as e:  # noqa: BLE001
        return failure(e)


# Generators that differ (not the parsers, reported): only the trees of these are compared
TREE_ONLY = {
    "SELECT DATE_PART(x)", "SELECT STRTOK_TO_ARRAY(a)", "SELECT STRTOK_TO_ARRAY(a, 'b')", "SELECT DATEPART(y)", "SELECT DATEDIFF()",
    "SELECT DATEDIFF(day)", "SELECT DATEDIFF(day, a)", "SELECT PARSENAME('a.b', 1.5)", "SELECT LEVENSHTEIN_LESS_EQUAL(a, 'b')",
    "SELECT WITH_TIMEZONE()", "EVALUATE ROW(\"a\", MAX(x, 1), \"b\", MIN(x))",
}


def failure(e):
    name = type(e).__name__
    if name not in SQLGLOT_ERRORS:
        return "error", "other"
    # which missing keyword is reported first follows Python's set order, which its hash seed changes
    return "error", name, re.sub(r"Required keyword: '\w+'", "Required keyword", str(e))


class TestDialectParsers(Differences, unittest.TestCase):
    def test_cases(self):
        for read, cases in CASES.items():
            for sql in cases:
                expected = run(sqlglot, sql, read)
                got = run(ferrosql, sql, read)
                if sql in TREE_ONLY:
                    expected, got = expected[:2], got[:2]
                elif expected[0] == "ok" and got[0] == "ok":
                    # where sqlglot's generator crashes, the port may do anything
                    for i, written in enumerate(expected[2]):
                        if written == ("error", "other"):
                            got[2][i] = written
                self.check((read, sql), expected, got)


if __name__ == "__main__":
    unittest.main()
