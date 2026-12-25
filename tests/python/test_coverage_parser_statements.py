"""Rare syntax and error paths of the parser, under every error level, against sqlglot."""

import importlib
import unittest

from parity import Differences

PACKAGES = ("sqlglot", "ferrosql")

# (dialects, statements); "" is the base dialect
CASES = [
    (["", "snowflake", "bigquery"], ["DROP TABLE IF EXISTS a", "DROP VIEW v CASCADE"]),
    (["", "tsql", "snowflake", "clickhouse", "mysql"], [
        "CREATE TABLE t AS SHOW TABLES", "CREATE PROCEDURE p AS SHOW TABLES", "CREATE VIEW v AS EXPLAIN SELECT 1",
        "CREATE FUNCTION f() AS SHOW x",
    ]),
    (["", "postgres", "redshift"], [
        "CREATE SEQUENCE s START WITH 1 INCREMENT BY 2 MINVALUE 1 MAXVALUE 9 CACHE 3 NO CYCLE OWNED BY NONE",
        "CREATE SEQUENCE s AS INT COMMENT='x' START 1 NOCACHE", "CREATE SEQUENCE s SHARING = NONE START WITH 1 ORDER",
        "CREATE TRIGGER BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()",
        "CREATE TRIGGER g BEFORE INSERT t EXECUTE FUNCTION f()",
        "CREATE TRIGGER g BEFORE INSERT ON t EXECUTE f()",
        "CREATE TRIGGER g BEFORE DROPPING ON t EXECUTE FUNCTION f()",
        "CREATE TRIGGER g AFTER UPDATE ON t REFERENCING OLD x FOR EACH ROW EXECUTE FUNCTION f()",
        "CREATE TRIGGER g AFTER UPDATE ON t REFERENCING OLD TABLE AS a OLD TABLE AS b EXECUTE FUNCTION f()",
        "CREATE TRIGGER g AFTER UPDATE ON t REFERENCING NEW TABLE AS a NEW TABLE AS b EXECUTE FUNCTION f()",
        "CREATE TRIGGER g AFTER UPDATE ON t REFERENCING FOR EACH ROW EXECUTE FUNCTION f()",
        "CREATE CONSTRAINT TRIGGER g AFTER DELETE OR TRUNCATE ON t FROM u DEFERRABLE INITIALLY DEFERRED EXECUTE PROCEDURE f(1)",
        "CREATE FUNCTION f() RETURNS INT AS $ a", "CREATE FUNCTION f() RETURNS INT AS $a b$ SELECT 1 $a$",
        "CREATE FUNCTION f() RETURNS INT AS $a$ SELECT 1", "SELECT $a$ 1 $b$",
        "CREATE INDEX i ON t (a text_pattern_ops)", "CREATE INDEX i ON t (lower(a) COLLATE \"C\" text_ops DESC NULLS LAST)",
        "CREATE INDEX i ON t (a opc WITH FILL)", "CREATE INDEX i ON t (1, a + 1)", "CREATE INDEX i ON t ()",
    ]),
    (["", "duckdb"], [
        "CREATE MACRO m(a) AS a, (b) AS b", "CREATE MACRO m() AS 1, () AS 2", "CREATE MACRO m(a) AS a, b",
        "CREATE MACRO m(a) AS a, (b) b", "CREATE MACRO m(a) AS TABLE SELECT a, (a, b) AS TABLE SELECT b",
    ]),
    (["", "snowflake", "sqlite", "databricks", "bigquery", "hive", "spark", "tsql", "mysql", "teradata", "postgres",
      "doris", "starrocks", "clickhouse", "redshift", "duckdb", "athena", "presto", "oracle", "materialize"], [
        "CREATE FUNCTION f() RETURNS INT STABLE AS 'x'", "CREATE FUNCTION f() DEFAULT CHARACTER SET utf8 AS 'x'",
        "CREATE FUNCTION f() DEFAULT COLLATE utf8 AS 'x'", "CREATE FUNCTION f() RETURNS INT CALLED ON NULL INPUT LANGUAGE sql AS 'x'",
        "CREATE FUNCTION f() RETURNS TABLE <a INT AS 'x'", "CREATE FUNCTION f() NO SQL AS 'x'",
        "CREATE FUNCTION f() SQL SECURITY NONE AS 'x'", "CREATE FUNCTION f() SQL SECURITY AS 'x'",
        "CREATE TABLE t (a INT) DEFAULT CHARSET=utf8", "CREATE TABLE t (a INT) DEFAULT ENGINE=x",
        "CREATE TABLE t (a INT) NO ENGINE=x", "CREATE TABLE t, DUAL JOURNAL, NO LOG (a INT)", "CREATE TABLE t, WITH (x=1) (a INT)",
        "CREATE TABLE t, NO FALLBACK PROTECTION, NO BEFORE JOURNAL, LOG, NO PRIMARY INDEX (a INT)",
        "CREATE TABLE t (a INT) NO SQL", "CREATE TABLE t (a INT) AUTO REFRESH YES", "CREATE TABLE t (a INT) AUTO x",
        "CREATE TABLE t (a INT) SORTKEY 1", "CREATE TABLE t (a INT) ENGINE=1 COLLATE=x", "CREATE TABLE t (a INT) ENGINE=",
        "CREATE TABLE t (a INT) FOR x", "CREATE TABLE t (a INT) DATA_RETENTION_TIME_IN_DAYS=1",
        "CREATE TABLE t (a INT) WITH (SYSTEM_VERSIONING=ON (HISTORY_TABLE=dbo.h, DATA_CONSISTENCY_CHECK=ON, HISTORY_RETENTION_PERIOD=1 DAYS))",
        "CREATE TABLE t (a INT) WITH (SYSTEM_VERSIONING=ON (HISTORY_RETENTION_PERIOD=INFINITE))",
        "CREATE TABLE t (a INT) WITH (SYSTEM_VERSIONING=OFF (HISTORY_RETENTION_PERIOD=2 YEARS, DATA_CONSISTENCY_CHECK=OFF))",
        "CREATE TABLE t (a INT) DISTRIBUTED BY RANDOM BUCKETS 1", "CREATE TABLE t (a INT) DISTRIBUTE BY HASH(a)",
        "CREATE TABLE t (a INT) ROW FORMAT x", "CREATE TABLE t (a INT) ROW FORMAT DELIMITED ESCAPED BY 'x'",
        "CREATE TABLE t (a INT) ROW FORMAT DELIMITED FIELDS TERMINATED BY ',' ESCAPED BY '\\\\' LINES TERMINATED BY 'n' NULL DEFINED AS ''",
        "CREATE TABLE t PARTITION OF p FOR VALUES FROM (MINVALUE) TO (MAXVALUE)", "CREATE TABLE t PARTITION OF p FOR VALUES x",
        "CREATE TABLE t PARTITION OF p x", "CREATE TABLE t (LIKE u INCLUDING)", "CREATE TABLE t LIKE u EXCLUDING ALL INCLUDING x",
        "CREATE TABLE t (a INT) CHECKSUM=1", "CREATE TABLE t (a INT CASESPECIFIC, b INT NOT CASESPECIFIC)",
        "CREATE TABLE t (a INT) LOCK=NONE", "CREATE TABLE t, LOCKING x (a INT)",
        "LOCKING TABLE t FOR ACCESS SELECT 1", "LOCKING TABLE t IN SHARE MODE SELECT 1", "LOCKING ROW FOR READ SELECT 1",
        "LOCKING ROW FOR WRITE SELECT 1", "LOCKING ROW FOR CHECKSUM SELECT 1", "LOCKING DATABASE d FOR EXCLUSIVE SELECT 1",
        "CREATE TABLE t (a INT REFERENCES u ON DELETE FOO)", "CREATE TABLE t (a INT REFERENCES u ON DELETE SET DEFAULT ON UPDATE NO ACTION)",
        "CREATE TABLE t (a INT REFERENCES u ON x CASCADE)", "CREATE TABLE t (a INT REFERENCES u ON UPDATE SET x)",
        "CREATE TABLE t (a INT REFERENCES u NOT ENFORCED DEFERRABLE MATCH FULL ON a)",
        "CREATE TABLE t (a INT, UNIQUE KEY k (a) USING BTREE)", "CREATE TABLE t (a INT, UNIQUE (a) USING 1)",
        "CREATE TABLE t (a INT, PRIMARY KEY (a) WITH (x=1) ON [f])", "CREATE TABLE t (a INT CONSTRAINT c FOO)",
        "CREATE TABLE t (a INT, CONSTRAINT c FOO (a))", "CREATE TABLE t (a INT) PARTITION BY BUCKET(16, a)",
        "CREATE TABLE t (a INT) PARTITION BY TRUNCATE(a, 4)", "CREATE TABLE t (BUCKET(a, 16))",
        "CREATE TABLE t (a INT) PARTITION BY BUCKET('x', a)",
        "ALTER TABLE t ADD", "ALTER TABLE t ADD PARTITION", "ALTER TABLE t ALTER COLUMN", "ALTER TABLE t ALTER x",
        "ALTER TABLE t ALTER DISTKEY", "ALTER TABLE t ALTER SORTKEY x", "ALTER TABLE t ALTER COMPOUND SORTKEY (a)",
        "ALTER TABLE t ADD COLUMN a INT, b", "ALTER TABLE t ADD SYSTEM VERSIONING", "ALTER TABLE t SET x", "ALTER TABLE t AS SELECT 1",
        "ALTER VIEW v AS SELECT 1", "ALTER SESSION SET x = 1", "ALTER TABLE t DROP", "ALTER TABLE t MODIFY a INT",
        "ALTER TABLE t ALTER COLUMN a DROP DEFAULT", "ALTER TABLE t ALTER COLUMN a FOO", "ALTER TABLE t RENAME x",
    ]),
]

LEVELS = ["IMMEDIATE", "RAISE", "IGNORE", "WARN"]


def parsed(package, sql, read, level=None):
    module = importlib.import_module(package)
    options = {} if level is None else {"error_level": getattr(module.ErrorLevel, level)}
    try:
        trees = module.parse(sql, read=read, **options)
    except Exception as e:  # noqa: BLE001
        name = type(e).__name__
        if name not in ("ParseError", "TokenError", "UnsupportedError"):
            return "error", "other"
        errors = getattr(e, "errors", None)
        # the class object differs only by its module path
        for error in errors or ():
            if isinstance(error.get("into_expression"), type):
                error["into_expression"] = error["into_expression"].__name__
        return "error", name, str(e), errors
    out = []
    for tree in trees:
        try:
            out.append((repr(tree), tree and tree.sql(read)))
        except Exception as e:  # noqa: BLE001
            # a tree sqlglot itself cannot generate: compare the tree only
            out.append((repr(tree), None))
    return "ok", out


# (read, statement) whose tree matches but whose SQL differs: generator gaps outside the parser
TREE_ONLY = {
    (read, sql)
    for sql, reads in [
        ('SELECT a::', ['bigquery', 'clickhouse']),
        ('SELECT a[1:2], a[:], a[::1], a[-1]', ['bigquery', 'clickhouse']),
        ("SELECT CAST(a AS x FORMAT 'y')", ['bigquery', 'clickhouse']),
        ('SELECT CAST(a AS "int"), CAST(b AS `DECIMAL(1)`)', ['bigquery']),
        ('SELECT TRY_CAST(a AS "x y")', ['bigquery']),
        ('SELECT CAST(a AS mytype(1)), CAST(b AS s.t[])', ['bigquery', 'clickhouse']),
        ("SELECT CAST(a AS DATETIME64(3, 'UTC')), CAST(b AS FIXEDSTRING(1))", ['bigquery']),
        ('SELECT CAST(a AS AGGREGATEFUNCTION(sum, INT))', ['bigquery']),
        ('SELECT ARRAY<INT>[1], ARRAY<>', ['clickhouse']),
        ('SELECT 1 DIV 2, 1 // 2, |/ 4, ||/ 8, 2 ^ 3 ** 4', ['doris', 'mysql', 'singlestore', 'solr', 'starrocks']),
        ('SELECT EXTRACT("a\nb" FROM c)', ['drill', 'solr']),
        ('FROM t |> AS x |> EXTEND 1 AS y |> DROP y |> RENAME a AS b', ['exasol']),
        ('SELECT STRPOS(a, b), INSTR(a, b, 1, 2), HEX(x), TO_HEX(x), DAYOFWEEK(a)', ['exasol']),
        ('SELECT EXTRACT(x.y FROM a), EXTRACT(`x y` FROM a)', ['fabric', 'tsql']),
        ('SELECT STAR_MAP(*), VAR_MAP(*), VAR_MAP(t.*), MAP(*), STR_TO_MAP(*)', ['materialize']),
        ('DESCRIBE FORMATTED t', ['singlestore']),
        ('DESCRIBE t AS JSON', ['singlestore']),
        ('DESCRIBE EXTENDED t PARTITION (a=1)', ['singlestore']),
        ('DESCRIBE HISTORY t', ['singlestore']),
        ('EXPLAIN FORMAT=JSON SELECT 1', ['singlestore']),
        ("SELECT CONVERT(a)", ["bigquery", "clickhouse", "databricks", "hive", "spark", "spark2"]),
        ("SELECT GROUP_CONCAT()", ["fabric", "tsql", "postgres", "redshift"]),
        ("SELECT STRING_AGG()", ["fabric", "tsql", "postgres", "redshift"]),
        ("SELECT MAP(t.a := 1, b => 2)", ["materialize"]),
        ('SELECT CAST(a AS "int; int")', ["bigquery"]),
        ('SELECT CAST(a AS "UNKNOWN"), CAST(b AS `unknown`)', ["bigquery"]),
        ("SELECT CAST(a AS STRUCT<>)", ["clickhouse"]),
    ]
    for read in reads
}


def compare(case, test, sql, read, level):
    expected, got = (parsed(p, sql, read, level) for p in PACKAGES)
    # where only sqlglot's generator crashes, ferrosql may generate anything: the tree still has to match
    if expected[0] == got[0] == "ok" and len(expected[1]) == len(got[1]):
        tree_only = (read, sql) in TREE_ONLY
        if tree_only:
            expected = "ok", [(tree, None) for tree, _ in expected[1]]
        got = "ok", [(tree, out if theirs is not None and not tree_only else None) for (_, theirs), (tree, out) in zip(expected[1], got[1])]
    test.check(case, expected, got)


class TestStatements(unittest.TestCase, Differences):
    def test_cases(self):
        for dialects, statements in CASES:
            for read in dialects:
                for sql in statements:
                    for level in LEVELS:
                        compare((read, level, sql), self, sql, read, level)


if __name__ == "__main__":
    unittest.main()
