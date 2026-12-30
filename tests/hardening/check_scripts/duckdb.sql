CREATE TABLE t (id INT, name VARCHAR, price DOUBLE);
SELECT * EXCLUDE (price) FROM t;
-- ###
CREATE TABLE t (id INT, price DOUBLE);
SELECT * REPLACE (price * 2 AS price) FROM t ORDER BY price;
-- ###
CREATE TABLE t (id INT, price DOUBLE);
FROM t SELECT id, price;
-- ###
CREATE TABLE t (id INT, price DOUBLE);
FROM t;
-- ###
CREATE TABLE t (id INT, grp VARCHAR, v INT);
SELECT grp, sum(v) AS total FROM t GROUP BY ALL ORDER BY ALL;
-- ###
CREATE TABLE t (id INT, v INT);
SELECT id, v * 2 AS double_v, double_v + 1 AS more FROM t WHERE double_v > 0;
-- ###
CREATE TABLE t (id INT, v INT);
SELECT list_transform([1, 2, 3], lambda x : x + v) AS l FROM t;
-- ###
CREATE TABLE t (id INT, v INT);
SELECT [x * v FOR x IN [1, 2] IF x > 1] AS l FROM t;
-- ###
CREATE TABLE t (id INT, v INT);
SELECT COLUMNS('.*') FROM t;
SELECT max(COLUMNS(* EXCLUDE (id))) FROM t;
-- ###
CREATE TABLE t (s STRUCT(a INT, b STRUCT(c INT)));
SELECT s.a, s.b.c, t.s.a FROM t;
-- ###
CREATE TABLE t (s STRUCT(a INT, b INT));
SELECT s.* FROM t;
-- ###
CREATE TABLE t (id INT, m MAP(VARCHAR, INT));
SELECT m['a'], id FROM t;
-- ###
CREATE TABLE t (id INT, l INT[]);
SELECT id, unnest(l) AS item FROM t;
-- ###
CREATE TABLE t (id INT, l INT[]);
SELECT t.id, u.x FROM t, unnest(t.l) AS u(x);
-- ###
CREATE TABLE t (id INT, ts TIMESTAMP);
SELECT date_part('year', ts), extract(month FROM ts), date_trunc('day', ts) FROM t;
-- ###
CREATE TABLE trades (sym VARCHAR, ts TIMESTAMP, price INT);
CREATE TABLE quotes (sym VARCHAR, ts TIMESTAMP, bid INT);
SELECT trades.sym, price, bid FROM trades ASOF LEFT JOIN quotes ON trades.sym = quotes.sym AND trades.ts >= quotes.ts;
-- ###
CREATE TABLE a (x INT);
CREATE TABLE b (y INT);
SELECT x, y FROM a POSITIONAL JOIN b;
-- ###
CREATE TABLE t (y INT, c VARCHAR, v INT);
PIVOT t ON y USING sum(v) GROUP BY c;
-- ###
CREATE TABLE t (y INT, c VARCHAR, v INT);
INSERT INTO t VALUES (2024, 'a', 1);
CREATE TABLE p AS PIVOT t ON y IN (2024) USING sum(v);
SELECT c, "2024" FROM p;
-- ###
CREATE TABLE t (y INT, c VARCHAR, v INT);
INSERT INTO t VALUES (2024, 'a', 1);
WITH p AS (PIVOT t ON y IN (2024) USING sum(v)) SELECT c, "2024" FROM p;
-- ###
CREATE TABLE wide (id INT, jan INT, feb INT);
SELECT id, month, amount FROM wide UNPIVOT (amount FOR month IN (jan, feb));
-- ###
CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR);
INSERT OR REPLACE INTO t BY NAME SELECT 'a' AS name, 1 AS id;
-- ###
CREATE SEQUENCE seq START 1;
CREATE TABLE t (id INT DEFAULT nextval('seq'), name VARCHAR);
INSERT INTO t (name) SELECT 'x' RETURNING id;
SELECT currval('seq');
-- ###
CREATE TABLE t (a INT);
CREATE MACRO add_a(x) AS TABLE SELECT a + x AS s FROM t;
SELECT s FROM add_a(1);
-- ###
CREATE TABLE t (a INT);
CREATE MACRO biggest(x) AS (SELECT max(a) + x FROM t);
SELECT biggest(2);
-- ###
SET VARIABLE limit_value = 5;
CREATE TABLE t (a INT);
SELECT a FROM t WHERE a < getvariable('limit_value');
-- ###
CREATE TABLE t (a INT, b INT);
SELECT a, sum(b) OVER w AS s FROM t WINDOW w AS (PARTITION BY a) QUALIFY s > 0;
-- ###
CREATE TABLE t (a INT, b INT);
SELECT DISTINCT ON (a) a, b FROM t ORDER BY a, b DESC;
-- ###
CREATE TABLE t (a INT, b INT);
SELECT arg_max(a, b), max_by(b, a) FILTER (WHERE a > 0) FROM t;
-- ###
CREATE TABLE t (a INT, b INT);
SELECT a, count(*) FROM t GROUP BY GROUPING SETS ((a), ()) HAVING count(*) > 0;
-- ###
CREATE TABLE t (id INT, parent INT);
WITH RECURSIVE r(id, depth) AS (SELECT id, 0 FROM t WHERE parent IS NULL UNION ALL SELECT t.id, r.depth + 1 FROM t JOIN r ON t.parent = r.id) SELECT id, depth FROM r;
-- ###
CREATE TABLE a (id INT, x INT);
CREATE TABLE b (id INT, y INT);
SELECT id, x, y FROM a JOIN b USING (id);
SELECT * FROM a NATURAL JOIN b;
SELECT x FROM a SEMI JOIN b ON a.id = b.id;
SELECT x FROM a ANTI JOIN b USING (id);
-- ###
CREATE TABLE a (id INT, x INT);
CREATE TABLE b (id INT, y INT);
SELECT a.id, l.y FROM a, LATERAL (SELECT y FROM b WHERE b.id = a.id) AS l;
-- ###
CREATE TABLE a (id INT, x INT);
SELECT x, id FROM a UNION ALL BY NAME SELECT 1 AS id, 2 AS x;
-- ###
CREATE TEMP TABLE tmp AS SELECT 1 AS k, 'v' AS v;
SELECT k, v FROM tmp;
-- ###
CREATE TABLE t (a INT);
ALTER TABLE t ADD COLUMN b INT;
ALTER TABLE t ALTER COLUMN b TYPE VARCHAR;
UPDATE t SET b = 'x' WHERE a = 1;
SELECT a, b FROM t;
-- ###
CREATE TABLE t (a INT);
ALTER TABLE t RENAME COLUMN a TO z;
SELECT z FROM t;
-- ###
CREATE TABLE t (a INT);
CREATE VIEW v AS SELECT a AS z FROM t;
SELECT z, rowid FROM v, t;
-- ###
CREATE SCHEMA s;
CREATE TABLE s.t (a INT);
CREATE TABLE t (b INT);
SELECT a FROM s.t;
SELECT b FROM t;
USE s;
SELECT a FROM t;
-- ###
CREATE TABLE t (a INT);
SELECT {'k': a, 'n': 'x'} AS s FROM t;
SELECT struct_pack(k := a) FROM t;
-- ###
CREATE TABLE t (a INT, b INT);
SELECT #1, #2 FROM t;
SELECT a: b + 1, t.a FROM t;
-- ###
CREATE TABLE t (j JSON);
SELECT j->'$.a', j->>'b', json_extract(j, '$.c') FROM t;
