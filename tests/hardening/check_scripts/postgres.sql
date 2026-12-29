CREATE TABLE t (id serial PRIMARY KEY, name text);
INSERT INTO t (name) VALUES ('a') RETURNING id, name;
-- ###
CREATE TABLE t (id int, a int);
CREATE TABLE z (a int);
WITH d AS (INSERT INTO t (a) SELECT a FROM z RETURNING a) SELECT a FROM d;
-- ###
CREATE TABLE t (id int, a int);
WITH d AS (DELETE FROM t WHERE a > 0 RETURNING *) SELECT id, a FROM d;
-- ###
CREATE TABLE t (id int, a int);
WITH u AS (UPDATE t SET a = a + 1 RETURNING id) SELECT count(*), max(id) FROM u;
-- ###
CREATE TABLE t (id int PRIMARY KEY, a int);
INSERT INTO t (id, a) VALUES (1, 2) ON CONFLICT (id) DO UPDATE SET a = excluded.a WHERE t.a < excluded.a;
-- ###
CREATE TABLE t (id int PRIMARY KEY, a int);
CREATE TABLE s (id int, a int);
INSERT INTO t AS x SELECT id, a FROM s ON CONFLICT ON CONSTRAINT t_pkey DO NOTHING RETURNING x.id;
-- ###
CREATE TABLE t (id int, a int);
SELECT ctid, xmin, xmax, cmin, cmax, tableoid, id FROM t;
-- ###
CREATE TABLE t (id int, a int);
SELECT t.*, row_to_json(t) FROM t;
SELECT t FROM t;
-- ###
CREATE TYPE pair AS (x int, y int);
CREATE TABLE t (p pair);
SELECT (p).x, (t.p).y FROM t;
-- ###
CREATE TABLE t (id int, tags text[]);
SELECT id, tag FROM t CROSS JOIN LATERAL unnest(tags) AS tag;
-- ###
CREATE TABLE t (id int, tags text[]);
SELECT id, x.tag, x.n FROM t, unnest(t.tags) WITH ORDINALITY AS x(tag, n);
-- ###
SELECT s.i, s.i * 2 AS twice FROM generate_series(1, 3) AS s(i);
SELECT g FROM generate_series(1, 3) AS g;
-- ###
CREATE TABLE t (doc jsonb);
SELECT key, value FROM t, jsonb_each(t.doc);
-- ###
CREATE TABLE t (doc jsonb);
SELECT r.a, r.b FROM t, jsonb_to_record(t.doc) AS r(a int, b text);
-- ###
CREATE TABLE t (id int, ts timestamptz);
SELECT id, ts AT TIME ZONE 'UTC', extract(epoch FROM ts), current_timestamp, current_user, session_user FROM t;
-- ###
CREATE TABLE t (id int, a int);
SELECT DISTINCT ON (a) id, a FROM t ORDER BY a, id DESC;
-- ###
CREATE TABLE t (id int, a int);
SELECT a, count(*) FILTER (WHERE id > 0) AS n, percentile_cont(0.5) WITHIN GROUP (ORDER BY id) FROM t GROUP BY a ORDER BY n;
-- ###
CREATE TABLE t (id int, a int);
SELECT id FROM t WHERE a > 0 FOR UPDATE OF t SKIP LOCKED;
-- ###
CREATE TABLE t (id int, a int);
SELECT id FROM ONLY t TABLESAMPLE BERNOULLI (10) REPEATABLE (1);
-- ###
CREATE TABLE p (id int, a int);
CREATE TABLE c (b int) INHERITS (p);
SELECT id, a, b FROM c;
-- ###
CREATE TABLE p (id int, a int);
CREATE TABLE c (LIKE p INCLUDING ALL, b int);
SELECT id, a, b FROM c;
-- ###
CREATE TABLE p (id int, a int) PARTITION BY RANGE (id);
CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (10);
SELECT id, a FROM p1;
-- ###
CREATE TABLE t (id int, a int);
CREATE MATERIALIZED VIEW m AS SELECT a, count(*) FROM t GROUP BY a WITH NO DATA;
REFRESH MATERIALIZED VIEW m;
SELECT a, count FROM m;
-- ###
CREATE TABLE t (id int, a int);
CREATE VIEW v (x, y) AS SELECT id, a FROM t;
SELECT x, y FROM v;
-- ###
CREATE TABLE t (id int, a int);
CREATE VIEW v AS SELECT max(a), count(*), id FROM t GROUP BY id;
SELECT max, count, id FROM v;
-- ###
CREATE TABLE t (id int, a int);
SELECT a, b.total FROM t CROSS JOIN LATERAL (SELECT sum(a) AS total FROM t AS u WHERE u.id <= t.id) b;
-- ###
CREATE TABLE emp (id int, boss int);
WITH RECURSIVE r AS (SELECT id, boss FROM emp UNION ALL SELECT e.id, e.boss FROM emp e JOIN r ON e.boss = r.id) SEARCH DEPTH FIRST BY id SET ordercol SELECT * FROM r ORDER BY ordercol;
-- ###
CREATE SEQUENCE seq;
CREATE TABLE t (id bigint DEFAULT nextval('seq'), a int);
SELECT setval('seq', max(id)) FROM t;
SELECT last_value, is_called FROM seq;
-- ###
CREATE TABLE t (id int, a int);
SELECT schemaname, tablename FROM pg_tables WHERE tablename = 't';
SELECT relname FROM pg_class;
SELECT table_name FROM information_schema.tables;
-- ###
CREATE TABLE t (id int, a int);
CREATE TEMP TABLE tmp ON COMMIT PRESERVE ROWS AS SELECT id FROM t;
SELECT id FROM tmp;
-- ###
CREATE TABLE t (id int, a int);
SELECT id INTO backup FROM t;
SELECT id FROM backup;
-- ###
CREATE TABLE t (id int, a int);
ALTER TABLE t ADD COLUMN IF NOT EXISTS b int, ALTER COLUMN a SET NOT NULL;
SELECT b, a FROM t;
-- ###
CREATE TABLE t (id int, a int);
ALTER TABLE t RENAME TO u;
SELECT id, a FROM u;
-- ###
CREATE TABLE t (id int, a int);
CREATE TABLE s (id int, a int);
MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN UPDATE SET a = s.a WHEN NOT MATCHED THEN INSERT (id, a) VALUES (s.id, s.a);
-- ###
CREATE TABLE t (id int, a int);
CREATE TABLE s (id int, a int);
UPDATE t SET a = s.a FROM s WHERE t.id = s.id RETURNING t.id, s.a;
DELETE FROM t USING s WHERE t.id = s.id;
-- ###
CREATE FUNCTION double_it(x int) RETURNS int LANGUAGE sql AS 'SELECT x * 2';
CREATE TABLE t (id int);
SELECT double_it(id) FROM t;
-- ###
CREATE TABLE t (id int, a int);
CREATE FUNCTION get_a(wanted int) RETURNS SETOF int LANGUAGE sql BEGIN ATOMIC SELECT a FROM t WHERE id = wanted; END;
SELECT * FROM get_a(1);
-- ###
CREATE TABLE t (id int, a int);
PREPARE q (int) AS SELECT a FROM t WHERE id = $1;
EXECUTE q(1);
-- ###
CREATE SCHEMA s;
SET search_path TO s;
CREATE TABLE t (b int);
SELECT b FROM s.t;
SELECT b FROM t;
-- ###
CREATE TABLE "Order" ("Id" int, "select" text);
SELECT "Id", "select", "Order"."Id" FROM "Order";
-- ###
CREATE TABLE t (id int, a int);
SELECT CASE WHEN EXISTS (SELECT 1 FROM t AS u WHERE u.id = t.id) THEN (SELECT max(a) FROM t) END AS m FROM t;
-- ###
CREATE TABLE t (id int, a int);
SELECT id, lag(a, 1, 0) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW EXCLUDE TIES) FROM t;
-- ###
CREATE TABLE t (id int, a int);
SELECT ARRAY(SELECT a FROM t), id = ANY (SELECT a FROM t), (id, a) IN (SELECT id, a FROM t) FROM t;
