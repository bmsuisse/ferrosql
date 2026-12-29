CREATE TABLE sales (id INT, region STRING, amount DECIMAL(10,2)) USING DELTA PARTITIONED BY (region);
SELECT id, region, amount FROM sales VERSION AS OF 1;
SELECT id FROM sales TIMESTAMP AS OF '2024-01-01';
-- ###
CREATE TABLE t (id INT, a ARRAY<INT>);
SELECT id, item FROM t LATERAL VIEW explode(a) AS item;
-- ###
CREATE TABLE t (id INT, m MAP<STRING, INT>);
SELECT id, k, v FROM t LATERAL VIEW OUTER explode(m) e AS k, v;
-- ###
CREATE TABLE t (id INT, m MAP<STRING, INT>);
CREATE VIEW v AS SELECT explode(m) FROM t;
SELECT key, value FROM v;
-- ###
CREATE TABLE t (id INT, a ARRAY<INT>);
SELECT posexplode(a) FROM t;
CREATE VIEW v AS SELECT posexplode(a) FROM t;
SELECT pos, col FROM v;
-- ###
CREATE TABLE t (raw STRING);
SELECT raw:owner.name, raw:`zip code`, raw:store.fruit[0]::INT FROM t;
-- ###
CREATE TABLE t (s STRUCT<a: INT, b: STRUCT<c: INT>>);
SELECT s.a, s.b.c, t.s.b.c FROM t;
-- ###
CREATE TABLE t (id INT, a INT);
SELECT id, a * 2 AS b, b + 1 AS c FROM t WHERE a > 0 GROUP BY ALL;
-- ###
CREATE TABLE t (id INT, a INT);
SELECT * EXCEPT (a) FROM t;
-- ###
CREATE TABLE t (id INT, a INT);
SELECT _metadata.file_path, _metadata.file_modification_time, id FROM t;
-- ###
CREATE OR REPLACE TABLE t (id BIGINT GENERATED ALWAYS AS IDENTITY, a INT, day DATE GENERATED ALWAYS AS (current_date())) CLUSTER BY (a);
OPTIMIZE t ZORDER BY (id);
VACUUM t RETAIN 168 HOURS;
SELECT id, a, day FROM t;
-- ###
CREATE TABLE t (id INT, a INT);
CREATE TABLE s (id INT, a INT);
MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN UPDATE SET * WHEN NOT MATCHED THEN INSERT * WHEN NOT MATCHED BY SOURCE THEN DELETE;
SELECT id, a FROM t;
-- ###
CREATE TABLE t (id INT);
COPY INTO t FROM '/Volumes/a/b/c' FILEFORMAT = CSV FORMAT_OPTIONS ('header' = 'true');
SELECT id FROM t;
-- ###
CREATE TABLE t (id INT, a INT);
CREATE TABLE c SHALLOW CLONE t;
SELECT id, a FROM c;
-- ###
CREATE TABLE t (id INT, a INT);
CREATE OR REPLACE TEMPORARY VIEW tv AS SELECT id AS k FROM t;
SELECT k FROM tv;
-- ###
CREATE TABLE t (id INT, a INT);
CACHE TABLE c AS SELECT id FROM t;
SELECT id FROM c;
UNCACHE TABLE c;
-- ###
DECLARE threshold INT DEFAULT 10;
CREATE TABLE t (id INT, a INT);
SELECT id FROM t WHERE a > threshold;
-- ###
DECLARE OR REPLACE VARIABLE d DATE;
SET VAR d = current_date();
CREATE TABLE t (id INT, at DATE);
SELECT id, d FROM t WHERE at = session.d;
-- ###
CREATE TABLE t (id INT, a INT);
SET spark.sql.shuffle.partitions = 8;
SELECT /*+ BROADCAST(t) */ id FROM t;
SELECT ${spark.sql.shuffle.partitions}, :param, id FROM t;
-- ###
CREATE TABLE t (id INT, a INT);
SELECT id FROM IDENTIFIER(:table_name);
SELECT IDENTIFIER(:column_name) FROM t;
-- ###
CREATE TABLE t (id INT, a INT);
SELECT * FROM range(10);
SELECT id FROM range(10);
SELECT col1, col2 FROM VALUES (1, 2);
-- ###
CREATE TABLE t (id INT, a INT);
SELECT x.id, y.total FROM t x, LATERAL (SELECT sum(a) AS total FROM t WHERE t.id < x.id) y;
-- ###
CREATE TABLE t (id INT, year INT, v INT);
SELECT * FROM t PIVOT (sum(v) FOR year IN (2023, 2024));
-- ###
CREATE TABLE w (id INT, q1 INT, q2 INT);
SELECT id, quarter, sales FROM w UNPIVOT (sales FOR quarter IN (q1, q2));
-- ###
CREATE TABLE t (id INT, a INT);
SELECT id, row_number() OVER (PARTITION BY a ORDER BY id) AS rn FROM t QUALIFY rn = 1;
-- ###
CREATE TABLE t (id INT, a ARRAY<INT>, b INT);
SELECT transform(a, x -> x + b), filter(a, (x, i) -> i > 0), aggregate(a, 0, (acc, x) -> acc + x) FROM t;
-- ###
CREATE TABLE t (id INT, ts TIMESTAMP);
SELECT timestampdiff(DAY, ts, current_timestamp), dateadd(MONTH, 1, ts), date_part('YEAR', ts) FROM t;
-- ###
CREATE TABLE t (id INT, a STRING);
SELECT a FROM t WHERE a ILIKE ANY ('%x%', '%y%') AND id <=> 1;
-- ###
CREATE TABLE t (id INT, a STRING);
ALTER TABLE t ADD COLUMNS (b INT COMMENT 'x' AFTER a);
ALTER TABLE t SET TBLPROPERTIES ('delta.enableChangeDataFeed' = 'true');
SELECT b FROM t;
SELECT _change_type, _commit_version FROM table_changes('t', 1);
-- ###
CREATE TABLE t (id INT, a STRING);
ALTER TABLE t SET TAGS ('k' = 'v');
ALTER TABLE t ALTER COLUMN a COMMENT 'c';
COMMENT ON TABLE t IS 'x';
ANALYZE TABLE t COMPUTE STATISTICS;
DESCRIBE HISTORY t;
SELECT id, a FROM t;
-- ###
CREATE TABLE t (id INT, a STRING);
ALTER TABLE t RENAME COLUMN a TO b;
SELECT b FROM t;
-- ###
CREATE TABLE t (id INT, a STRING);
RESTORE TABLE t TO VERSION AS OF 2;
SELECT id, a FROM t;
-- ###
CREATE STREAMING TABLE st AS SELECT * FROM STREAM read_files('/Volumes/x', format => 'json');
SELECT anything FROM st;
-- ###
CREATE MATERIALIZED VIEW mv (CONSTRAINT positive EXPECT (a > 0)) AS SELECT 1 AS a;
SELECT a FROM mv;
-- ###
CREATE TABLE t (id INT, a INT);
INSERT OVERWRITE t PARTITION (a = 1) SELECT id FROM t;
INSERT INTO t REPLACE WHERE a = 1 SELECT id, a FROM t;
INSERT INTO t BY NAME SELECT a, id FROM t;
-- ###
CREATE TABLE t (id INT, a INT);
WITH x AS (SELECT id FROM t) INSERT INTO t (id) SELECT id FROM x;
FROM t SELECT id;
FROM t INSERT OVERWRITE t SELECT id, a;
-- ###
CREATE TABLE t (id INT, a INT);
FROM t |> WHERE a > 0 |> EXTEND a * 2 AS b |> SELECT id, b;
-- ###
USE CATALOG main;
USE SCHEMA sales;
CREATE TABLE t (id INT);
SELECT anything FROM other;
SELECT id FROM main.sales.t;
-- ###
CREATE TABLE main.a.orders (id INT);
CREATE TABLE main.a.lines (order_id INT);
INSERT INTO main.a.orders SELECT order_no FROM main.staging.orders;
SELECT order_no FROM staging.orders;
SELECT x FROM main.b.lines;
-- ###
CREATE TABLE t (id INT, a INT);
SELECT id FROM t WHERE EXISTS (SELECT 1 FROM t u WHERE u.a = t.a) ORDER BY a NULLS LAST LIMIT 5 OFFSET 1;
-- ###
CREATE TABLE t (id INT, g STRING, v INT);
SELECT g, percentile(v, 0.5), mode(v), max_by(id, v), count_if(v > 0) FROM t GROUP BY CUBE (g);
-- ###
CREATE FUNCTION area(w DOUBLE, h DOUBLE) RETURNS DOUBLE RETURN w * h;
CREATE FUNCTION tf(x INT) RETURNS TABLE (a INT) RETURN SELECT x AS a;
SELECT a FROM tf(1);
CREATE TABLE t (w DOUBLE, h DOUBLE);
SELECT area(w, h) FROM t;
-- ###
CREATE TABLE t (id INT, v VARIANT);
SELECT v:a::STRING, variant_get(v, '$.b', 'int') FROM t;
SELECT key, value FROM t, LATERAL variant_explode(t.v);
-- ###
CREATE TABLE t (id INT, a INT);
BEGIN ATOMIC INSERT INTO t VALUES (1, 2); UPDATE t SET a = 3; END;
SELECT zzz FROM t;
