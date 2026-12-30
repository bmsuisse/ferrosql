"""T-SQL statements a destructive-statement check must see, and related parse gaps."""

import re
import time

import pytest

import ferrosql
from ferrosql import exp
from ferrosql.errors import ParseError

DESTRUCTIVE = (exp.Delete, exp.Drop, exp.TruncateTable)


def trees(sql, dialect="tsql"):
    return [tree for tree in ferrosql.parse(sql, dialect) if tree]


def destructive(sql):
    return sorted(type(node).__name__ for tree in trees(sql) for node in tree.find_all(*DESTRUCTIVE))


def round_trips(sql, dialect="tsql"):
    once = ";".join(tree.sql(dialect) for tree in trees(sql, dialect))
    assert ";".join(tree.sql(dialect) for tree in trees(once, dialect)) == once


@pytest.mark.parametrize(
    "sql, found",
    [
        ("BEGIN TRY\n DELETE FROM t WHERE a = 1;\nEND TRY\nBEGIN CATCH\n THROW;\nEND CATCH", ["Delete"]),
        ("BEGIN TRY DELETE FROM t; DROP TABLE x END TRY BEGIN CATCH END CATCH", ["Delete", "Drop"]),
        ("BEGIN TRY\n DELETE FROM t; -- d\nEND TRY -- e\nBEGIN CATCH\n THROW;\nEND CATCH", ["Delete"]),
        ("BEGIN\nBEGIN\n DELETE FROM t;\nEND\nDROP TABLE x;\nEND", ["Delete", "Drop"]),
        ("BEGIN IF @a = 1 DELETE FROM t; ELSE DROP TABLE x; WHILE 1 = 1 BEGIN TRUNCATE TABLE y END END",
         ["Delete", "Drop", "TruncateTable"]),
        ("IF EXISTS (SELECT 1 FROM t) DELETE FROM t ELSE DROP TABLE u", ["Delete", "Drop"]),
        ("SELECT 1\nGO\nDELETE FROM t\nGO 2\nDROP TABLE x", ["Delete", "Drop"]),
        ("CREATE PROCEDURE p AS BEGIN SET NOCOUNT ON BEGIN TRY DELETE FROM t END TRY BEGIN CATCH THROW END CATCH END",
         ["Delete"]),
        ("SET NOCOUNT ON DELETE FROM t", ["Delete"]),
        ("SET XACT_ABORT ON\nDROP TABLE x", ["Drop"]),
        ("WITH c AS (SELECT 1 AS a) DELETE FROM c", ["Delete"]),
    ],
)
def test_statements_are_nodes(sql, found):
    assert destructive(sql) == found
    kept = [node.this.upper() for tree in trees(sql) for node in tree.find_all(exp.Command)]
    assert set(kept) <= {"GO", "THROW"}
    round_trips(sql)


@pytest.mark.parametrize("sql", ["BEGIN TRY DELETE FROM t", "BEGIN DELETE FROM t", "BEGIN INSERT INTO t\nDELETE FROM u END"])
def test_unparsed_statements_are_errors(sql):
    with pytest.raises(ParseError):
        ferrosql.parse(sql, "tsql")
    assert any(piece.error for piece in ferrosql.iter_statements(sql, "tsql"))


@pytest.mark.parametrize(
    "sql, found",
    [
        ("DECLARE @a INT;\nSELECT f(x) DELETE FROM t", ["Delete"]),
        ("SELECT 1\nDELETE FROM t", ["Delete"]),
        ("SET RECOVERY FULL\nDELETE FROM t", ["Delete"]),
        ("CREATE TRIGGER g ON t FOR INSERT AS BEGIN\nFETCH NEXT FROM c DELETE FROM t\nEND", ["Delete"]),
        ("CREATE TRIGGER g ON t FOR INSERT AS SELECT 1 AS after\nDELETE FROM t", ["Delete"]),
        ("CREATE TRIGGER g ON t FOR INSERT AS SELECT a of\nDELETE FROM t", ["Delete"]),
        ('CREATE TRIGGER g ON t FOR INSERT AS SELECT a after\nDELETE "t"', ["Delete"]),
        ("CREATE TRIGGER tr ON t AFTER INSERT AS BEGIN DELETE FROM u END", ["Delete"]),
        ("IF @a=1 GRANT SELECT ON t TO u\nDELETE FROM t", ["Delete"]),
    ],
)
def test_statements_need_no_semicolon(sql, found):
    assert destructive(sql) == found
    assert written(sql) == split_written(sql)


@pytest.mark.parametrize(
    "sql, want",
    [
        ("PRINT 'a' DROP USER u", ["PRINT 'a'", "DROP USER u"]),
        ("PRINT 'a' DROP LOGIN u", ["PRINT 'a'", "DROP LOGIN u"]),
        ("PRINT 'a' DROP ROLE r", ["PRINT 'a'", "DROP ROLE r"]),
        ("PRINT 'a' SELECT 2", ["PRINT 'a'", "SELECT 2"]),
        ("UPDATE t SET a=1\nSET @x = 1", ["UPDATE t SET a = 1", "SET @x = 1"]),
    ],
)
def test_the_next_statement_is_no_argument(sql, want):
    assert written(sql) == want
    assert split_written(sql) == want


@pytest.mark.parametrize(
    "sql",
    ["DENY SELECT ON t TO app", "DENY SELECT ON SCHEMA::dbo TO app", "DENY DELETE TO app",
     "GRANT DELETE TO app", "REVOKE DELETE ON t TO app"],
)
def test_permissions_are_not_deletes(sql):
    [tree] = trees(sql)
    assert isinstance(tree, (exp.Command, exp.Grant, exp.Revoke)) and not destructive(sql)
    assert tree.sql("tsql") == sql


@pytest.mark.parametrize("kind", ["CLUSTERED", "NONCLUSTERED"])
def test_inline_primary_key(kind):
    sql = f"CREATE TABLE t (id INTEGER IDENTITY(1, 1) PRIMARY KEY {kind}, b INTEGER)"
    assert trees(sql)[0].sql("tsql") == sql


@pytest.mark.parametrize(
    "sql, expected",
    [
        ("COMMENT ON TABLE t IS 'first '\n  'second'", "COMMENT ON TABLE t IS 'first second'"),
        ("SELECT E'a\n'\n'b'", "SELECT e'a\\nb'"),
        ("SELECT 'a' -- c\n'b'", "SELECT 'ab' /* c */"),
    ],
)
def test_postgres_continued_strings(sql, expected):
    assert trees(sql, "postgres")[0].sql("postgres") == expected
    round_trips(sql, "postgres")


@pytest.mark.parametrize(
    "sql, found",
    [
        ("IF @a=1 PRINT 'x' ELSE BEGIN DELETE FROM t END", ["Delete"]),
        ("IF @a=1 SELECT 1 ELSE BEGIN DROP TABLE t END", ["Drop"]),
        ("IF @a=1 SELECT 1 ELSE DELETE FROM t; DROP TABLE x", ["Delete", "Drop"]),
        ("WHILE @b=1 IF @a=1 PRINT 'x' ELSE DELETE FROM t", ["Delete"]),
    ],
)
def test_else_branches_are_kept_or_an_error(sql, found):
    try:
        assert destructive(sql) == found
    except ParseError:
        return
    round_trips(sql)


@pytest.mark.parametrize(
    "sql",
    [
        "DECLARE @delete INT, @merge INT; SET @delete = 1; SELECT @merge",
        "SELECT 1;\nWITH c AS (SELECT 1 AS a) DELETE FROM c",
        "BEGIN PRINT 'x' END",
        "BEGIN\n PRINT 'x'\nEND",
        "ALTER PARTITION FUNCTION f() MERGE RANGE (1)",
        "CREATE SECURITY POLICY p ADD BLOCK PREDICATE s.f(a) ON t BEFORE DELETE",
        "END CONVERSATION @h",
        "CREATE PROCEDURE p AS BEGIN ATOMIC WITH (TRANSACTION ISOLATION LEVEL = SNAPSHOT) SELECT 1; END",
        "PRINT 'x'\nGO",
        "CREATE PROCEDURE p AS SET NOCOUNT ON;\nDELETE FROM t",
        "IF @a = 1 PRINT 'x' ELSE BEGIN DELETE FROM t END",
        "ALTER TABLE t DROP INDEX i",
        "PRINT 'x'\nSELECT 1",
        "PRINT 'a'\nDELETE FROM t",
        "BEGIN IF @a=1 RETURN; END",
        "BEGIN TRY IF @a=1 RETURN; END TRY BEGIN CATCH THROW; END CATCH",
        "IF @a=1 WITH c AS (SELECT 1 AS a) DELETE FROM c",
        "CREATE PROCEDURE p AS BEGIN IF @a=1 UPDATE t SET a=1; END",
        "IF @a=1 TRUNCATE TABLE t ELSE DELETE FROM t",
        "ALTER ROLE r DROP MEMBER u",
        "REVOKE GRANT OPTION FOR DELETE ON t TO u",
        "ALTER LOGIN l DROP CREDENTIAL c",
        "ALTER TABLE t DROP COLUMN a, COLUMN b",
        "IF EXISTS (SELECT 1 FROM t WITH (NOLOCK)) DROP TABLE t",
        "IF UPDATE(a) SELECT 1",
        "ALTER TABLE t ALTER COLUMN a DROP DEFAULT",
        "SELECT TRUNCATE(a, 4) FROM t",
        "CREATE OR ALTER VIEW v AS SELECT 1",
        "IF @a = 1 BEGIN DELETE FROM t END ELSE BEGIN DROP TABLE u END",
    ],
)
def test_valid_statements_parse(sql):
    round_trips(sql)


@pytest.mark.parametrize("sql", ["PRINT 'x'", "BEGIN PRINT 'x'; END"])
def test_print_keeps_its_string(sql):
    assert trees(sql)[0].sql("tsql") == sql


def test_postgres_continued_escape_string():
    [tree] = trees("SELECT E'a'\n'\\n'", "postgres")
    assert tree.selects[0].this == "a\n"


@pytest.mark.parametrize("part", ["COLUMN b", "CONSTRAINT c"])
def test_alter_keeps_its_drop(part):
    [tree] = trees(f"IF EXISTS (SELECT 1 FROM t) ALTER TABLE t DROP {part}")
    assert f"ALTER TABLE t DROP {part}" in tree.sql("tsql")


@pytest.mark.parametrize(
    "body",
    [
        *["SELECT 1", "GRANT SELECT ON t TO u", "REVOKE SELECT ON t TO u", "EXEC p", "SET @x = 1"],
        *["INSERT INTO t VALUES (1)", "BREAK", "CONTINUE", "RETURN", "RETURN 1", "RETURN @x"],
        *["RETURN\nSELECT 1", "BREAK\nSELECT 1", "IF @b = 1 SELECT 1", "WHILE @b = 1 SELECT 1"],
        *["DBCC CHECKIDENT('t')"],
        *["SELECT 1\nGO\nSELECT 2", "\nGO\nSELECT 1"],
    ],
)
@pytest.mark.parametrize("head", ["IF @a = 1 ", "WHILE @return = 1 ", "IF (@delete = 1) AND (@b = 2) "])
def test_bodies_of_if_and_while(head, body):
    round_trips(head + body)
    round_trips(f"BEGIN {head}{body} END")


@pytest.mark.parametrize(
    "sql",
    [
        "IF (@a = 1) AND (@b = 2) SELECT 1",
        "IF NOT EXISTS (SELECT * FROM s) EXEC('CREATE SCHEMA foo')",
    ],
)
def test_conditions_and_the_if_function(sql):
    round_trips(sql)


@pytest.mark.parametrize(
    "condition",
    [
        *["UPDATE(a)", "NOT UPDATE(a)", "@b = 1 AND UPDATE(a)", "UPDATE(a) OR UPDATE(b)"],
        *["(UPDATE(a) OR UPDATE(b)) AND @b = 1", "NOT EXISTS(SELECT * FROM s) AND NOT UPDATE(a)"],
    ],
)
def test_update_function_keeps_its_condition(condition):
    [tree] = trees(f"IF {condition} DELETE FROM t")
    assert tree.this.sql("tsql") == condition


def test_trigger_events_parse():
    round_trips("CREATE TRIGGER g ON t AFTER DELETE WITH APPEND AS SELECT 1")


@pytest.mark.parametrize(
    "sql, dialect",
    [
        ("SELECT 1; ELSE SELECT 2", ""),
    ],
)
def test_nothing_is_left_unread(sql, dialect):
    with pytest.raises(ParseError):
        trees(sql, dialect)


@pytest.mark.parametrize(
    "sql, kept",
    [
        ("ALTER TABLE t ADD b INT\nIF @a=1 BEGIN UPDATE t SET b=1 END", ["ADD", "UPDATE"]),
        (
            "CREATE TRIGGER g ON t FOR INSERT AS\nIF @a=1\nBEGIN SELECT 1 END\nELSE\nBEGIN SELECT 2 END;\nGO\nSELECT 4",
            ["SELECT 1", "SELECT 2", "SELECT 4"],
        ),
        ("CREATE TABLE n (z INT) IF @a=1 BEGIN UPDATE u SET b=1 END", ["CREATE TABLE", "UPDATE u"]),
        (
            "CREATE SECURITY POLICY p ADD BLOCK PREDICATE dbo.f(a) ON dbo.t BEFORE DELETE WITH (STATE = ON)",
            ["STATE = ON"],
        ),
    ],
)
def test_the_rest_of_a_script_is_kept(sql, kept):
    out = ";".join(tree.sql("tsql") for tree in trees(sql))
    assert [part for part in kept if part not in out] == []


IF_ELSE = "IF @a=1 BEGIN SELECT 1;\nEND\nELSE BEGIN SELECT 2 END"


@pytest.mark.parametrize(
    "sql",
    [
        *[IF_ELSE, "SET @a=1\n" + IF_ELSE, "ALTER PROCEDURE p AS " + IF_ELSE],
        "ALTER PROCEDURE p AS BEGIN " + IF_ELSE + " END",
        "CREATE TRIGGER g ON t FOR INSERT AS " + IF_ELSE,
        "CREATE TRIGGER g ON t FOR INSERT AS BEGIN " + IF_ELSE + " END\nGO\nSELECT 9",
        "UPDATE t SET a=1\nSET @x = 1",
        "CREATE PROCEDURE p AS BEGIN UPDATE t SET a=1\nSET @x = 1 END",
    ],
)
def test_end_else_is_not_an_error(sql):
    out = ";".join(tree.sql("tsql") for tree in trees(sql))
    assert [part for part in ("SELECT 2", "SELECT 9", "@x") if part in sql and part not in out] == []


@pytest.mark.parametrize("head", ["", "SET @a=1\n", "ALTER PROCEDURE p AS "])
def test_a_kept_else_hides_no_delete(head):
    sql = head + IF_ELSE.replace("SELECT 2", "DELETE FROM t")
    try:
        found = destructive(sql)
    except ParseError:
        return
    assert "Delete" in found


TRY = "BEGIN TRY SELECT 1 END TRY BEGIN CATCH THROW; END CATCH"


@pytest.mark.parametrize(
    "sql",
    [
        *["ALTER PROCEDURE p AS " + TRY, "CREATE TRIGGER g ON t FOR INSERT AS " + TRY],
        *["ALTER PROCEDURE p AS SELECT 1 SELECT 2", "CREATE PROCEDURE p AS SET @a = 1 SELECT 2"],
        "PRINT 'a' SELECT 2",
    ],
)
def test_without_a_destructive_statement_nothing_new_is_an_error(sql):
    assert trees(sql)
    with pytest.raises(ParseError):
        trees(sql + "\nIF @a = 1 DELETE FROM t ELSE ELSE")


# A trigger or an altered module without a condition or a destructive statement is kept as written
@pytest.mark.parametrize(
    "sql",
    [
        "ALTER PROCEDURE p AS BEGIN TRY SELECT 1 END TRY BEGIN CATCH THROW; END CATCH",
        "CREATE TRIGGER g ON t FOR INSERT AS BEGIN TRY SELECT 1 END TRY BEGIN CATCH THROW; END CATCH",
        "CREATE OR ALTER TRIGGER g ON t FOR INSERT AS BEGIN TRY SELECT 1; END TRY BEGIN CATCH SELECT 2; END CATCH",
    ],
)
def test_a_harmless_module_is_one_command(sql):
    assert written(sql) == [sql]
    assert split_written(sql) == [sql]


# With one, its head is kept and its body is read
def test_a_module_with_a_condition_is_read():
    sql = "ALTER PROCEDURE p AS IF @a=1 BEGIN SELECT 1;\nEND\nELSE BEGIN SELECT 2 END"
    want = ["ALTER PROCEDURE p AS", "IF @a = 1 BEGIN SELECT 1; END; ELSE BEGIN SELECT 2; END"]
    assert written(sql) == want
    assert split_written(sql) == want


@pytest.mark.parametrize(
    "sql",
    [
        "BEGIN UPDATE t SET a = 1 SET @x = 2 END",
        "CREATE PROCEDURE p AS BEGIN UPDATE t SET a = 1 SET @x = 2 END",
        "CREATE PROCEDURE p AS BEGIN UPDATE t SET a = 1\nSET @x = 2 END",
        "BEGIN UPDATE t SET a = 1 SET @x = 2; DELETE FROM t END",
    ],
)
def test_a_second_set_keeps_the_first(sql):
    out = ";".join(tree.sql("tsql") for tree in trees(sql))
    assert "a = 1" in out and "@x = 2" in out
    if "DELETE" in sql:
        assert destructive(sql) == ["Delete"]
    split_out = ";".join(
        tree.sql("tsql")
        for stmt in ferrosql.iter_statements(sql, "tsql")
        for tree in stmt.expressions
        if tree is not None
    )
    assert "a = 1" in split_out and "@x = 2" in split_out


def test_declare_if_end_else_has_no_bogus_alias():
    sql = "DECLARE @a INT; IF @a = 1 BEGIN SELECT 1; END ELSE BEGIN SELECT 2; END"
    found = [(type(tree).__name__, tree.sql("tsql")) for tree in trees(sql)]
    assert found == [
        ("Declare", "DECLARE @a INTEGER"),
        ("IfBlock", "IF @a = 1 BEGIN SELECT 1; END; ELSE BEGIN SELECT 2; END"),
    ]
    assert "END AS" not in ";".join(s for _, s in found)


def written(sql):
    return [tree.sql("tsql") for tree in trees(sql)]


def split_written(sql):
    pieces = list(ferrosql.iter_statements(sql, "tsql"))
    assert not [piece.error for piece in pieces if piece.error]
    return [tree.sql("tsql") for piece in pieces for tree in piece.expressions if tree]


@pytest.mark.parametrize(
    "sql, want",
    [
        ("IF @a=1 EXEC p", ["IF @a = 1 BEGIN EXECUTE p; END"]),
        ("IF @a=1 BEGIN DELETE FROM t END", ["IF @a = 1 BEGIN DELETE FROM t; END"]),
        ("IF @a=1 DELETE FROM t", ["IF @a = 1 BEGIN DELETE FROM t; END"]),
        (
            "IF @a=1 TRUNCATE TABLE t ELSE DELETE FROM t",
            ["IF @a = 1 BEGIN TRUNCATE TABLE t; END; ELSE BEGIN DELETE FROM t; END"],
        ),
        (
            "IF EXISTS (SELECT 1 FROM t) DELETE FROM t ELSE DROP TABLE u",
            ["IF EXISTS(SELECT 1 FROM t) BEGIN DELETE FROM t; END; ELSE BEGIN DROP TABLE u; END"],
        ),
        (
            "IF OBJECT_ID('x') IS NOT NULL DROP TABLE x",
            ["IF NOT OBJECT_ID('x') IS NULL BEGIN DROP TABLE x; END"],
        ),
        ("IF @a=1 SET NOCOUNT ON\nDELETE FROM t", ["IF @a = 1 BEGIN SET NOCOUNT ON; END", "DELETE FROM t"]),
        ("IF @a=1 RETURN\nTRUNCATE TABLE t", ["IF @a = 1 BEGIN RETURN; END", "TRUNCATE TABLE t"]),
        ("BEGIN DELETE FROM t\nRETURN\nEND", ["BEGIN DELETE FROM t; RETURN; END"]),
        ("BEGIN TRAN\nDELETE FROM t\nCOMMIT", ["BEGIN TRANSACTION", "DELETE FROM t", "COMMIT TRANSACTION"]),
        ("BEGIN DELETE FROM t; INSERT INTO t EXEC q; END", ["BEGIN DELETE FROM t; INSERT INTO t EXECUTE q; END"]),
        ("IF @a=1 EXEC ('SELECT 1')", ["IF @a = 1 BEGIN EXECUTE ('SELECT 1'); END"]),
        ("IF NOT UPDATE(a) DELETE FROM t", ["IF NOT UPDATE(a) BEGIN DELETE FROM t; END"]),
        ("TRUNCATE TABLE d\nIF @a=1\nTRUNCATE TABLE e", ["TRUNCATE TABLE d", "IF @a = 1 BEGIN TRUNCATE TABLE e; END"]),
        ("SELECT 1\nIF @a=1 BEGIN DELETE FROM t END", ["SELECT 1", "IF @a = 1 BEGIN DELETE FROM t; END"]),
        ("BEGIN DELETE FROM t; CLOSE cur END", ["BEGIN DELETE FROM t; CLOSE cur; END"]),
        ("BEGIN IF @a = 1 SET @b = 1\nEXEC q; END", ["BEGIN IF @a = 1 BEGIN SET @b = 1; END; EXECUTE q; END"]),
        ("BEGIN IF @a = 1 EXEC (@s) END", ["BEGIN IF @a = 1 BEGIN EXECUTE (@s); END; END"]),
        ("BEGIN WAITFOR DELAY '00:00:03'; END", ["BEGIN WAITFOR DELAY '00:00:03'; END"]),
        ("BEGIN INSERT INTO t EXEC q; END", ["BEGIN INSERT INTO t EXECUTE q; END"]),
        (
            "CREATE PROCEDURE p AS BEGIN IF @a=1 BEGIN EXEC r; END ELSE EXEC q; END",
            ["CREATE PROCEDURE p AS BEGIN IF @a = 1 BEGIN EXECUTE r; END; ELSE BEGIN EXECUTE q; END; END"],
        ),
    ],
)
def test_output_is_right(sql, want):
    assert written(sql) == want
    assert split_written(sql) == want


@pytest.mark.parametrize(
    "sql, conditional",
    [
        ("IF @a=1 BEGIN SELECT 1; END; DELETE FROM t", False),
        ("IF @a=1 SELECT 1; DELETE FROM t", False),
        ("WHILE @a=1 SET @a=2; DELETE FROM t", False),
        ("CREATE PROCEDURE p AS IF @a=1 SELECT 1; DELETE FROM t", False),
        ("IF @a=1 BEGIN SELECT 1; DELETE FROM t END", True),
        ("IF @a=1 SELECT 1 ELSE DELETE FROM t", True),
        ("BEGIN\nWHILE @a < 9 BEGIN SELECT 1;\nDELETE FROM t\nEND\nEND", True),
        ("THROW\nIF @a=9\nDELETE FROM t", True),
    ],
)
def test_a_delete_is_under_an_if_only_as_written(sql, conditional):
    [delete] = [node for tree in trees(sql) for node in tree.find_all(exp.Delete)]
    assert (delete.find_ancestor(exp.IfBlock, exp.WhileBlock) is not None) == conditional


@pytest.mark.parametrize("sql", ["drop user u", "alter table t switch to u"])
def test_a_lower_case_command_shows_its_statement(sql):
    assert written(sql) == [sql]


def test_another_alter_command_hides_no_alter_table():
    with pytest.raises(ParseError):
        trees("ALTER PROCEDURE p AS SELECT 1;\nEND ELSE BEGIN ALTER TABLE t ADD b INT END")


@pytest.mark.parametrize(
    "sql, want, conditional",
    [
        (
            "CREATE PROCEDURE p AS BEGIN SET NOCOUNT ON; BEGIN TRY IF @a=1 BEGIN SELECT 1; DELETE FROM t; END; "
            "END TRY BEGIN CATCH THROW; END CATCH; END",
            [
                "CREATE PROCEDURE p AS BEGIN SET NOCOUNT ON; BEGIN TRY IF @a = 1 BEGIN SELECT 1; DELETE FROM t; END; "
                "END TRY BEGIN CATCH THROW; END CATCH; END"
            ],
            [True],
        ),
        (
            "CREATE PROCEDURE p AS BEGIN IF @@TRANCOUNT=0 BEGIN TRAN\nDELETE FROM t\nCOMMIT\nEND",
            [
                "CREATE PROCEDURE p AS BEGIN IF @@TRANCOUNT = 0 BEGIN BEGIN TRANSACTION; END; DELETE FROM t; "
                "COMMIT TRANSACTION; END"
            ],
            [False],
        ),
        (
            "CREATE PROCEDURE p AS BEGIN IF @@TRANCOUNT=0 BEGIN TRAN;\nDELETE FROM t\nCOMMIT\nEND",
            [
                "CREATE PROCEDURE p AS BEGIN IF @@TRANCOUNT = 0 BEGIN BEGIN TRANSACTION; END; DELETE FROM t; "
                "COMMIT TRANSACTION; END"
            ],
            [False],
        ),
        ("TRUNCATE TABLE t\nGO\nUPDATE u SET a=1", ["TRUNCATE TABLE t", "GO", "UPDATE u SET a = 1"], [False]),
        ("ALTER TABLE t ADD a INT\nGO\nSELECT 1", ["ALTER TABLE t ADD a INTEGER", "GO", "SELECT 1"], [False]),
        (
            "CREATE PROCEDURE p AS BEGIN TRUNCATE TABLE t\nEND",
            ["CREATE PROCEDURE p AS BEGIN TRUNCATE TABLE t; END"],
            [False],
        ),
        ("RETURN @r", ["RETURN @r"], []),
        ("CREATE VIEW v AS SELECT a FROM t\nGO", ["CREATE VIEW v AS SELECT a FROM t", "GO"], []),
        (
            "CREATE FUNCTION f() RETURNS INT AS BEGIN IF @a=1 BEGIN RETURN 1; END; RETURN 2; END",
            ["CREATE FUNCTION f() RETURNS INTEGER AS BEGIN IF @a = 1 BEGIN RETURN 1; END; RETURN 2; END"],
            [],
        ),
        (
            "WHILE @@FETCH_STATUS = 0 BEGIN DELETE FROM u WHERE a=@x; FETCH NEXT FROM c INTO @x\nEND",
            ["WHILE @@FETCH_STATUS = 0 BEGIN DELETE FROM u WHERE a = @x; FETCH NEXT FROM c INTO @x; END"],
            [True],
        ),
        (
            "OPEN c\nFETCH NEXT FROM c INTO @x\nWHILE @@FETCH_STATUS = 0\nBEGIN\nDELETE FROM u\n"
            "FETCH NEXT FROM c INTO @x\nEND",
            [
                "OPEN c",
                "FETCH NEXT FROM c INTO @x",
                "WHILE @@FETCH_STATUS = 0 BEGIN DELETE FROM u; FETCH NEXT FROM c INTO @x; END",
            ],
            [True],
        ),
        (
            "IF DB_ID(@x) IS NOT NULL BEGIN ALTER DATABASE x SET SINGLE_USER WITH ROLLBACK IMMEDIATE; "
            "DROP DATABASE x; END",
            [
                "IF NOT DB_ID(@x) IS NULL BEGIN ALTER DATABASE x SET SINGLE_USER WITH ROLLBACK IMMEDIATE; "
                "DROP DATABASE x; END"
            ],
            [True],
        ),
        ("SELECT 1\nIF @a = 1 BEGIN DELETE FROM t END", ["SELECT 1", "IF @a = 1 BEGIN DELETE FROM t; END"], [True]),
        (
            "SET @a=1\nIF @a=1 BEGIN SELECT 1;\nEND\nELSE BEGIN SELECT 2 END",
            ["SET @a = 1", "IF @a = 1 BEGIN SELECT 1; END; ELSE BEGIN SELECT 2; END"],
            [],
        ),
    ],
)
def test_the_new_reading_comes_first(sql, want, conditional):
    assert written(sql) == want
    assert split_written(sql) == want
    found = [node for tree in trees(sql) for node in tree.find_all(exp.Delete, exp.Drop, exp.TruncateTable, exp.Alter)]
    # An `ALTER DATABASE` is kept as text
    assert [node.find_ancestor(exp.IfBlock, exp.WhileBlock) is not None for node in found] == conditional


def test_statements_reads_an_open_block_with_the_rest():
    sql = "CREATE TRIGGER g ON t AFTER INSERT AS BEGIN\nIF @a = 1 BEGIN BEGIN TRAN;\nDELETE FROM d;\nEND\nEND"
    want = ["CREATE TRIGGER g ON t AFTER INSERT AS", "BEGIN IF @a = 1 BEGIN BEGIN TRANSACTION; DELETE FROM d; END; END"]
    assert written(sql) == want
    assert split_written(sql) == want


@pytest.mark.parametrize(
    "sql, want",
    [
        (
            "BEGIN IF @a=1 BEGIN TRAN SELECT 1 END",
            "BEGIN IF @a = 1 BEGIN BEGIN TRANSACTION; END; SELECT 1; END",
        ),
        (
            "IF @a=5 BEGIN SET @b=1\nCLOSE c; ALTER TABLE d ADD c INT END",
            "IF @a = 5 BEGIN SET @b = 1; CLOSE c; ALTER TABLE d ADD c INTEGER; END",
        ),
        (
            "CREATE PROCEDURE p AS BEGIN BEGIN WHILE @a<9 DELETE FROM d END END",
            "CREATE PROCEDURE p AS BEGIN BEGIN WHILE @a < 9 BEGIN DELETE FROM d; END; END; END",
        ),
        (
            "CREATE PROCEDURE p AS BEGIN WAITFOR DELAY '1'; DELETE FROM d; END",
            "CREATE PROCEDURE p AS BEGIN WAITFOR DELAY '1'; DELETE FROM d; END",
        ),
        (
            "IF @a=1 BEGIN DECLARE c CURSOR FOR SELECT a FROM t; DELETE FROM d; END",
            "IF @a = 1 BEGIN DECLARE c CURSOR FOR SELECT a FROM t; DELETE FROM d; END",
        ),
    ],
)
def test_blocks_without_separators(sql, want):
    assert written(sql) == [want]
    assert split_written(sql) == [want]


@pytest.mark.parametrize(
    "sql, want",
    [
        ("BEGIN DELETE FROM t WHERE a = 'UPDATE' END", "BEGIN DELETE FROM t WHERE a = 'UPDATE'; END"),
        (
            "IF @a = 1 BEGIN ALTER TABLE t ADD a INT DEFAULT 1; END",
            "IF @a = 1 BEGIN ALTER TABLE t ADD a INTEGER DEFAULT 1; END",
        ),
        # What differs from the older reading, which left each as `Command` text
        ("BEGIN IF @a = 1 EXEC (@s) END", "BEGIN IF @a = 1 BEGIN EXECUTE (@s); END; END"),
        ("BEGIN INSERT INTO t EXEC q; DELETE FROM u END", "BEGIN INSERT INTO t EXECUTE q; DELETE FROM u; END"),
        (
            "BEGIN WAITFOR DELAY '00:00:03'; DELETE FROM u END",
            "BEGIN WAITFOR DELAY '00:00:03'; DELETE FROM u; END",
        ),
    ],
)
def test_a_block_is_written_back_the_same(sql, want):
    assert written(sql) == [want]
    assert written(want) == [want]
    deletes = [node for tree in trees(sql) for node in tree.find_all(exp.Delete)]
    assert len(deletes) == sql.count("DELETE FROM")


def test_a_delete_with_output_in_a_block():
    assert written("BEGIN DELETE FROM t OUTPUT deleted.a END") == ["BEGIN DELETE FROM t OUTPUT deleted.a; END"]


def test_a_column_list_is_no_statement_of_its_own():
    with pytest.raises(ParseError):
        trees("IF @a = 1 BEGIN DELETE t OUTPUT deleted.a INTO @u (a) END")


@pytest.mark.parametrize("level", [ferrosql.ErrorLevel.IMMEDIATE, ferrosql.ErrorLevel.IGNORE])
def test_a_column_option_is_no_set_statement(level):
    sql = "CREATE TABLE t (a INTEGER REFERENCES u ON DELETE SET DEFAULT ON UPDATE NO ACTION)"
    assert [tree.sql("tsql") for tree in ferrosql.parse(sql, "tsql", error_level=level)] == [sql]


def test_a_stray_end_is_split_as_it_is_parsed():
    for piece, whole in zip(ferrosql.iter_statements("SELECT 1; END WHILE", "databricks"), ["SELECT 1", "END AS WHILE"]):
        assert [tree.sql("databricks") for tree in piece.expressions] == [whole]


def test_the_compact_path_reads_a_star_operand_as_the_parser():
    sql = "SELECT a > * REPLACE FROM t"
    assert ferrosql.transpile(sql, "duckdb", "duckdb") == [ferrosql.parse_one(sql, "duckdb").sql("duckdb")]


def shape(node):
    if isinstance(node, exp.IfBlock):
        other = node.args.get("false")
        return "IF(" + shape(node.args["true"]) + (" | " + shape(other) if other else "") + ")"
    if isinstance(node, exp.WhileBlock):
        return "WHILE(" + shape(node.args["body"]) + ")"
    if isinstance(node, exp.Block):
        inner = [shape(part) for part in node.expressions if not isinstance(part, exp.EndStatement)]
        return inner[0] if len(inner) == 1 else "[" + ", ".join(inner) + "]"
    if isinstance(node, exp.Create) and isinstance(node.expression, exp.Block):
        return "Create(" + shape(node.expression) + ")"
    if isinstance(node, exp.Command):
        return node.this.upper()
    return type(node).__name__


# Which statement stands under which: each is one of T-SQL's grammar
@pytest.mark.parametrize(
    "sql, want",
    [
        ("IF @a=1 SELECT 1; ELSE INSERT INTO u SELECT 1; EXEC p;", "IF(Select | Insert), Execute"),
        ("IF @a=1 SELECT 1; -- c\nELSE DELETE FROM t", "IF(Select | Delete)"),
        ("IF @a=1 SELECT 1;;\nELSE DELETE FROM t", "IF(Select | Delete)"),
        ("DECLARE @a INT\nIF (@a=1) TRUNCATE TABLE t", "Declare, IF(TruncateTable)"),
        ("SET @b = 1\nIF (@a = 1) TRUNCATE TABLE t", "Set, IF(TruncateTable)"),
        ("ALTER PROCEDURE p AS IF @a = 1 TRUNCATE TABLE t", "ALTER, IF(TruncateTable)"),
        ("IF @a=1 BEGIN x: BEGIN SELECT 1; END; DELETE FROM t; END", "IF([X:, Select, Delete])"),
        ("SET NOCOUNT ON\nDROP INDEX i ON dbo.t", "Set, Drop"),
        (
            "SET NOCOUNT ON\nDROP INDEX i ON dbo.t\nMERGE u USING t ON u.a = t.a WHEN MATCHED THEN DELETE;",
            "Set, Drop, Merge",
        ),
        (
            "ALTER PROCEDURE p AS BEGIN IF @a=1 BEGIN RETURN; END; DELETE FROM u; END",
            "ALTER, [IF(RETURN), Delete]",
        ),
        (
            "CREATE TRIGGER g ON t FOR INSERT AS BEGIN IF @a=1 BEGIN RETURN; END; DELETE FROM u; END",
            "CREATE, [IF(RETURN), Delete]",
        ),
        ("IF 1=1 IF 2=2 PRINT 1; ELSE DELETE t", "IF(IF(PRINT | Delete))"),
        ("IF 1=1 WHILE 2=2 BREAK; ELSE DROP TABLE t", "IF(WHILE(BREAK) | Drop)"),
        ("IF 1=1 BEGIN TRAN DELETE t", "IF(Transaction), Delete"),
        ("IF 1=1 PRINT CASE WHEN 1=1 THEN 1 ELSE 0 END ELSE DELETE t", "IF(PRINT | Delete)"),
        ('SELECT [if],"begin" FROM t', "Select"),
        ('SELECT [if], "begin", [end], [delete] FROM [else]', "Select"),
        ("DROP TABLE IF EXISTS t", "Drop"),
        ("IF 1=1 INSERT t EXEC p DELETE u", "IF(Insert), Delete"),
        ("DECLARE c CURSOR FOR SELECT a FROM t FOR UPDATE", "DECLARE"),
        ("CREATE PROC p AS SELECT 1; DELETE t", "Create([Select, Delete])"),
        ("CREATE TRIGGER r ON t AFTER DELETE AS DELETE u", "CREATE, Delete"),
        ("CREATE PROC p AS DELETE t\nGO\nDROP TABLE u", "Create(Delete), GO, Drop"),
        ("IF @a=1 SELECT 1; ELSE DELETE FROM t;", "IF(Select | Delete)"),
        ("IF @a=1 IF @b=1 SELECT 1; ELSE SELECT 2; ELSE DELETE FROM t", "IF(IF(Select | Select) | Delete)"),
        ("IF (CASE WHEN @a=1 THEN 1 ELSE 0 END)=1 DELETE FROM t ELSE SELECT 1", "IF(Delete | Select)"),
        ("CREATE PROC p AS BEGIN SELECT 1 END DELETE FROM t\nGO\nSELECT 2", "Create([Select, Delete]), GO, Select"),
        ("IF @a=1 PRINT 'a' ELSE DELETE FROM t", "IF(PRINT | Delete)"),
        (
            "ALTER TABLE a ADD CONSTRAINT f FOREIGN KEY(x) REFERENCES b(x) ON DELETE SET NULL ON UPDATE CASCADE",
            "Alter",
        ),
        (
            "BEGIN TRY DELETE FROM t END TRY BEGIN CATCH IF @@TRANCOUNT>0 ROLLBACK; THROW END CATCH",
            "[Delete, [IF(Rollback), THROW]]",
        ),
        ("IF @a=1 BEGIN BEGIN TRAN DELETE FROM t COMMIT END", "IF([Transaction, Delete, Commit])"),
        ("INSERT INTO t EXEC p\nMERGE u USING t ON u.a=t.a WHEN MATCHED THEN DELETE;", "Insert, Merge"),
        (
            "SELECT go FROM t ORDER BY 1 OFFSET 0 ROWS FETCH NEXT 1 ROWS ONLY\nGO\nFETCH NEXT FROM c",
            "Select, GO, FETCH",
        ),
        # A word of a script which starts statements is no alias, argument or query of the one before
        ("BEGIN SELECT a FROM #t\nFETCH NEXT FROM c INTO @b END", "[Select, FETCH]"),
        ("EXEC (@s)\nDEALLOCATE c\nRETURN @r", "Execute, DEALLOCATE, RETURN"),
        ("EXEC p\nIF @a = 1 DELETE FROM t", "Execute, IF(Delete)"),
        ("CREATE TABLE n (z INT)\nSELECT @m", "Create, Select"),
        ("INSERT INTO t DEFAULT VALUES\nSELECT a INTO u FROM v", "Insert, Select"),
        (
            "CREATE FUNCTION f() RETURNS INT AS BEGIN RETURN; DROP INDEX i ON #t; END",
            "Create([RETURN, Drop])",
        ),
        ("BEGIN WHILE @a=1 BEGIN SELECT 1;\nEND\nCREATE INDEX i ON t (a);\nEND", "[WHILE(Select), Create]"),
        ("RAISERROR('x', 16, 1) WITH NOWAIT\nSET @a += 1\nDELETE FROM t", "RAISERROR, Set, Delete"),
        ("ALTER PARTITION FUNCTION f() MERGE RANGE (1)\nDELETE FROM t", "ALTER, Delete"),
        ("GRANT SELECT ON t TO u WITH GRANT OPTION\nDELETE FROM t", "Grant, Delete"),
    ],
)
def test_each_statement_stands_where_it_is_written(sql, want):
    assert ", ".join(shape(tree) for tree in trees(sql)) == want
    assert split_written(sql) == written(sql)


@pytest.mark.parametrize("level", [ferrosql.ErrorLevel.IGNORE, ferrosql.ErrorLevel.WARN])
def test_a_quoted_name_is_no_keyword(level):
    sql = "DELETE FROM t WHERE [if] IN (SELECT a FROM u)"
    assert [tree.sql("tsql") for tree in ferrosql.parse(sql, "tsql", error_level=level)] == [sql]


@pytest.mark.parametrize("level", [ferrosql.ErrorLevel.IGNORE, ferrosql.ErrorLevel.WARN])
@pytest.mark.parametrize("sql", ["IF @a = 1; DELETE FROM t", "BEGIN DELETE FROM t", "SELECT 1; ELSE DELETE FROM t"])
def test_ignore_and_warn_keep_what_cannot_be_read(sql, level):
    with pytest.raises(ParseError):
        trees(sql)
    [tree] = ferrosql.parse(sql, "tsql", error_level=level)
    assert isinstance(tree, exp.Command) and tree.sql("tsql") == sql


@pytest.mark.parametrize(
    "sql",
    [
        "DELETE TOP (10) FROM t",
        "DELETE TOP (@n) PERCENT FROM t WHERE a = 1",
        "UPDATE TOP (10) t SET a = 1",
        "UPDATE TOP (@n + 1) PERCENT t SET a = 1",
        "INSERT TOP (5) INTO t SELECT a FROM u",
        "INSERT INTO t DEFAULT VALUES",
        "INSERT INTO t OUTPUT inserted.a DEFAULT VALUES",
    ],
)
def test_top_and_default_values_round_trip(sql):
    assert written(sql) == [sql]


@pytest.mark.parametrize("sql", ["DELETE TOP (10) FROM t", "UPDATE TOP (10) t SET a = 1"])
def test_top_of_a_change_is_never_dropped(sql):
    assert "LIMIT 10" in ferrosql.transpile(sql, "tsql", "mysql")[0]
    with pytest.raises(ferrosql.errors.UnsupportedError):
        ferrosql.transpile(sql, "tsql", "postgres", unsupported_level=ferrosql.ErrorLevel.RAISE)


@pytest.mark.parametrize("call", ["EXECUTE q", "EXECUTE q.r 1, @a AS OUTPUT"])
def test_execute_is_a_procedure_body(call):
    sql = f"CREATE PROCEDURE p AS {call}"
    assert written(sql) == [sql]


def test_statements_reads_on_after_a_bare_begin():
    sql = "BEGIN;\nDELETE FROM t;"
    with pytest.raises(ParseError):
        trees(sql)
    assert any(piece.error for piece in ferrosql.iter_statements(sql, "tsql"))


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT begin",
        "SELECT TOP 2 x FROM t ORDER BY x OFFSET 0 ROWS FETCH FIRST 1 ROWS ONLY",
        "SELECT x FROM t ORDER BY x OFFSET 0 ROWS FETCH FIRST 1 ROWS ONLY FETCH FIRST 2 ROWS ONLY",
    ],
)
def test_no_statement_of_a_word_which_starts_none(sql):
    with pytest.raises(ParseError):
        trees(sql)


def test_if_exists_without_parentheses_is_no_if():
    sql = "ALTER TABLE t DROP IF EXISTS COLUMN a"
    assert written(sql) == [sql]


def test_a_cursor_may_be_named_rows():
    sql = "SELECT 1\nFETCH NEXT FROM rows\nDELETE FROM t"
    assert written(sql) == ["SELECT 1", "FETCH NEXT FROM rows", "DELETE FROM t"]


def test_default_values_is_kept_elsewhere():
    assert ferrosql.transpile("INSERT INTO t DEFAULT VALUES", "tsql", "postgres") == ["INSERT INTO t DEFAULT VALUES"]


def test_the_time_grows_with_the_script_and_no_faster():
    sql = "\n".join(["CREATE PROCEDURE p AS BEGIN IF @a=1 PRINT 'x' END\nGO"] * 8000)
    start = time.process_time()
    assert len(trees(sql)) == 16000
    assert time.process_time() - start < 5


# One statement for each word of https://learn.microsoft.com/en-us/sql/t-sql/statements/statements
# and its cursor, transaction, backup, Service Broker, DBCC and control-of-flow pages
STATEMENTS = [
    "ADD SIGNATURE TO dbo.p BY CERTIFICATE c",
    "ADD SENSITIVITY CLASSIFICATION TO t.c WITH (LABEL = 'x')",
    "ALTER TABLE t ADD c INT",
    "BACKUP DATABASE d TO DISK = 'x'",
    "BEGIN TRAN",
    "BEGIN DIALOG @h FROM SERVICE a TO SERVICE 'b' ON CONTRACT c",
    "BEGIN CONVERSATION TIMER (@h) TIMEOUT = 1",
    "BREAK",
    "BULK INSERT t FROM 'x'",
    "CHECKPOINT",
    "CLOSE c",
    "CLOSE MASTER KEY",
    "COMMIT",
    "CONTINUE",
    "COPY INTO t FROM 'x'",
    "CREATE TABLE u (a INT)",
    "DBCC CHECKDB",
    "DEALLOCATE c",
    "DECLARE @x INT",
    "DELETE FROM t",
    "DENY SELECT ON t TO u",
    "DISABLE TRIGGER tr ON t",
    "DROP TABLE t",
    "ENABLE TRIGGER tr ON t",
    "END CONVERSATION @h",
    "EXEC p",
    "EXECUTE p 1",
    "EXECUTE AS USER = 'u'",
    "EXPLAIN SELECT 1",
    "FETCH NEXT FROM c INTO @x",
    "FETCH c INTO @x",
    "GET CONVERSATION GROUP @g FROM q",
    "GOTO lbl",
    "GRANT SELECT ON t TO u",
    "IF @b = 1 SELECT 2",
    "INSERT INTO t VALUES (1)",
    "KILL 5",
    "KILL STATS JOB 5",
    "KILL QUERY NOTIFICATION SUBSCRIPTION ALL",
    "MERGE INTO t USING s ON t.a = s.a WHEN MATCHED THEN DELETE",
    "MOVE CONVERSATION @h TO @g",
    "OPEN c",
    "OPEN SYMMETRIC KEY k DECRYPTION BY CERTIFICATE c",
    "PRINT 'a'",
    "RAISERROR('x', 16, 1)",
    "READTEXT t.c @p 0 10",
    "RECEIVE TOP (1) * FROM q",
    "RECONFIGURE",
    "RECONFIGURE WITH OVERRIDE",
    "RENAME OBJECT t TO u",
    "RESTORE DATABASE d FROM DISK = 'x'",
    "RETURN",
    "REVERT",
    "REVOKE SELECT ON t FROM u",
    "ROLLBACK",
    "SAVE TRAN s",
    "SELECT 2",
    "SEND ON CONVERSATION @h (@b)",
    "SET NOCOUNT ON",
    "SETUSER 'u'",
    "SHUTDOWN WITH NOWAIT",
    "THROW 50000, 'x', 1",
    "TRUNCATE TABLE t",
    "UPDATE t SET a = 1",
    "UPDATE STATISTICS t",
    "UPDATETEXT t.c @p 0 NULL 'x'",
    "USE d",
    "WAITFOR DELAY '00:00:01'",
    "WHILE @b = 1 SELECT 2",
    "WITH c AS (SELECT 1 AS a) SELECT a FROM c",
    "WRITETEXT t.c @p 'x'",
]


@pytest.mark.parametrize("statement", STATEMENTS)
@pytest.mark.parametrize(
    "before, shapes",
    [
        ("IF @a = 1 BEGIN SELECT 1 END", ["IF(Select)"]),
        ("WHILE @a = 1 BEGIN SELECT 1 END", ["WHILE(Select)"]),
        ("IF @a = 1 SELECT 1", ["IF(Select)"]),
        ("WHILE @a = 1 FETCH NEXT FROM c", ["WHILE(FETCH)"]),
        ("SELECT 1", ["Select"]),
        ("SELECT a FROM t", ["Select"]),
        ("SELECT 1\nGO", ["Select", "GO"]),
        ("SELECT 1;", ["Select"]),
    ],
)
def test_every_statement_stands_after_another(before, shapes, statement):
    # T-SQL wants a `;` before `WITH`
    if before.startswith("SELECT") and not before.endswith(("GO", ";")) and statement.startswith("WITH"):
        pytest.skip("needs a ;")
    [alone] = trees(statement)
    sql = f"{before}\n{statement}"
    found = trees(sql)
    assert [shape(tree) for tree in found] == [*shapes, shape(alone)]
    assert found[-1].sql("tsql") == alone.sql("tsql")
    assert split_written(sql) == written(sql)


@pytest.mark.parametrize("statement", STATEMENTS)
@pytest.mark.parametrize("head", ["IF @a = 1", "WHILE @a = 1"])
def test_every_statement_is_a_body(head, statement):
    [alone] = trees(statement)
    sql = f"{head} {statement}\nSELECT 99"
    body, after = trees(sql)
    assert shape(body) == f"{head.split()[0]}({shape(alone)})"
    assert after.sql("tsql") == "SELECT 99"
    assert split_written(sql) == written(sql)


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT JSON_OBJECTAGG(c1:c2) FROM t",
        "SELECT JSON_OBJECT('a':c1, b:c2) FROM t",
        "SELECT JSON_OBJECTAGG(t.c1:c2), JSON_OBJECTAGG(f(x):y) FROM t",
        "SELECT a FROM t AS send ON x",
        "SELECT copy, [get], move, receive, send, explain, enable, disable, rename, throw, go FROM t",
        "SELECT 1 AS copy, 2 AS send FROM get AS move",
    ],
)
def test_words_that_start_no_statement_here(sql):
    if " ON x" in sql:
        sql = "SELECT a FROM u JOIN t AS send ON send.a = u.a"
    assert len(trees(sql)) == 1
    assert written(sql) == split_written(sql)


@pytest.mark.parametrize(
    "sql, shapes",
    [
        ("IF @a = 1 BEGIN SELECT 1 END REVERT", ["IF(Select)", "REVERT"]),
        ("WHILE @a = 1 FETCH FROM c INTO @x KILL 5", ["WHILE(FETCH)", "Kill"]),
        ("SELECT 1\nGO\nCHECKPOINT", ["Select", "GO", "CHECKPOINT"]),
        ("SELECT 1\nGO\nsp_help", ["Select", "GO", "SP_HELP"]),
        ("SELECT 1\nGO 2\nsp_help", ["Select", "GO", "SP_HELP"]),
        ("IF @a = 1 BEGIN END CONVERSATION @h SELECT 1 END DROP TABLE t", ["IF([END, Select])", "Drop"]),
        ("lbl: SELECT 1\nGOTO lbl", ["LBL:", "Select", "GOTO"]),
        ("ALTER RESOURCE GOVERNOR RECONFIGURE", ["ALTER"]),
        ("EXECUTE AS USER = 'u' WITH NO REVERT", ["EXECUTE"]),
    ],
)
def test_review_of_the_reader(sql, shapes):
    assert [shape(tree) for tree in trees(sql)] == shapes


def test_a_drop_after_a_block_is_not_conditional():
    sql = "CREATE PROCEDURE p AS BEGIN IF @a = 1 BEGIN SET @x.modify('r') END DROP TABLE t END"
    try:
        [procedure] = trees(sql)
    except ParseError:
        return
    assert not [drop for block in procedure.find_all(exp.IfBlock) for drop in block.find_all(exp.Drop)]


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT 1 1;\nDROP TABLE u;",
        "BEGIN SELECT 1 1; SELECT 2 END;\nDROP TABLE u;",
        "IF @a = 1 BEGIN SELECT (; END;\nDROP TABLE u;",
    ],
)
def test_statements_reads_on_after_a_bad_one(sql):
    pieces = list(ferrosql.iter_statements(sql, "tsql"))
    assert pieces[0].error
    assert [tree.sql("tsql") for tree in pieces[-1].expressions] == ["DROP TABLE u"]


@pytest.mark.parametrize("level", [ferrosql.ErrorLevel.IGNORE, ferrosql.ErrorLevel.WARN])
def test_one_bad_statement_hides_no_other(level):
    sql = "DELETE FROM;\nDROP TABLE u;\nIF @a = 1; DELETE FROM v;\nDROP TABLE w;"
    pieces = list(ferrosql.iter_statements(sql, "tsql", error_level=level))
    found = [tree.sql("tsql") for piece in pieces for tree in piece.expressions if tree]
    assert "DROP TABLE u" in found and "DROP TABLE w" in found


@pytest.mark.parametrize(
    "sql",
    [
        "DELETE FROM t OUTPUT deleted.id WHERE a = 1",
        "DELETE FROM t OUTPUT deleted.id INTO @x WHERE a = 1",
        "DELETE t OUTPUT deleted.* FROM t JOIN u ON t.a = u.a WHERE a = 1",
        "DELETE FROM t OUTPUT deleted.id",
    ],
)
def test_delete_with_output(sql):
    [tree] = trees(sql)
    assert isinstance(tree, exp.Delete)
    assert "OUTPUT deleted." in tree.sql("tsql")
    assert written(tree.sql("tsql")) == [tree.sql("tsql")]


def test_the_time_of_altered_procedures_grows_with_the_script_and_no_faster():
    grows_linearly(lambda count: "ALTER PROCEDURE p AS SELECT 1\nGO\n" * count + "SELECT 1;" * count, 4000)


@pytest.mark.parametrize("tail", ["foo", "AS x", "sp_help 't'"])
def test_an_if_takes_no_alias(tail):
    with pytest.raises(ParseError):
        trees(f"IF @a = 1 BEGIN SELECT 1 END {tail}")


@pytest.mark.parametrize("option", ["SET NOCOUNT", "SET @x", "SET @x.value", "SET a.b"])
def test_an_end_is_no_value_of_a_set(option):
    block, drop, *_ = trees(f"BEGIN {option} END DROP TABLE t END")
    assert shape(drop) == "Drop" and not list(block.find_all(exp.Drop))


@pytest.mark.parametrize("word", ["copy", "get", "move", "send", "receive", "rename", "explain", "disable", "throw"])
@pytest.mark.parametrize(
    "sql, want",
    [
        ("SELECT 1 AS {0}\nSELECT 2", ["Select", "Select"]),
        ("SELECT a {0}\nDELETE FROM t", ["Select", "Delete"]),
        ("BEGIN SELECT a AS {0} END", ["Select"]),
    ],
)
def test_a_word_which_is_not_reserved_is_an_alias(sql, want, word):
    found = trees(sql.format(word))
    assert [shape(tree) for tree in found] == want
    assert [alias.alias for alias in found[0].find_all(exp.Alias)] == [word]


@pytest.mark.parametrize("head", ["ALTER PROCEDURE p @z INT WITH RECOMPILE AS", "CREATE PROCEDURE p AS"])
def test_throw_is_a_module_body(head):
    assert destructive(f"{head} THROW; DROP TABLE u") == ["Drop"]


@pytest.mark.parametrize(
    "sql",
    [
        "UPDATE t SET a = 1\nSELECT 2",
        "INSERT INTO t VALUES (1)\nSELECT 2",
        "INSERT INTO t SELECT a FROM u\nSELECT 2",
        "SELECT 1\nSELECT 2",
    ],
)
def test_two_queries_of_one_piece_are_two_statements(sql):
    assert len(trees(sql)) == 2
    assert split_written(f"BEGIN SELECT 1 END;\n{sql}")[1:] == written(sql)


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT 1 UNION ALL SELECT 2 EXCEPT SELECT 3",
        "INSERT INTO t (a) SELECT a FROM u UNION SELECT 1",
        "WITH c AS (SELECT 1 AS a) SELECT a FROM c",
        "UPDATE t SET a = (SELECT 1) FROM (VALUES (1)) AS v(a)",
    ],
)
def test_one_statement_of_several_queries(sql):
    assert len(trees(sql)) == 1


@pytest.mark.parametrize("level", [ferrosql.ErrorLevel.IMMEDIATE, ferrosql.ErrorLevel.IGNORE])
@pytest.mark.parametrize(
    "bad",
    [
        "SELECT CASE WHEN @a = 1 THEN 2;",
        "BEGIN SELECT 1;\nGO",
        "CREATE PROCEDURE p AS SELECT (;\nGO",
        "UPDATE t SET;",
    ],
)
def test_what_is_left_open_hides_no_later_statement(bad, level):
    pieces = list(ferrosql.iter_statements(f"{bad}\nDROP TABLE u;", "tsql", error_level=level))
    assert [tree.sql("tsql") for tree in pieces[-1].expressions if tree][-1] == "DROP TABLE u"


@pytest.mark.parametrize("sql", ["SELECT * FROM t throw", "SELECT * FROM t throw;", "BEGIN SELECT * FROM s.t throw END"])
def test_throw_may_name_a_table(sql):
    [tree] = trees(sql)
    assert [table.alias for table in tree.find_all(exp.Table)] == ["throw"]


@pytest.mark.parametrize("before", ["RETURN 1", "DECLARE @a INT", "FETCH NEXT FROM c INTO @x", "IF EXISTS (SELECT 1) PRINT 'x'", "TRUNCATE TABLE s.t"])
def test_a_bare_throw_needs_no_semicolon_before_it(before):
    assert "THROW" in [command.this.upper() for tree in trees(f"{before} THROW;") for command in tree.find_all(exp.Command)]


def test_a_bare_throw_on_its_own_line_is_the_statement():
    assert shape(trees('SELECT "set" FROM dbo.t\nTHROW;')[-1]) == "THROW"


@pytest.mark.parametrize(
    "sql",
    ["SELECT SELECT(1)", "SELECT SELECT 1\nDELETE FROM t", "BEGIN SELECT SELECT 1 END", "IF @a = 1 SELECT SELECT 1"],
)
def test_nothing_follows_a_bare_select(sql):
    with pytest.raises(ParseError):
        trees(sql)


def kinds(sql):
    return [shape(tree) for tree in trees(sql)]


# An option after a statement, `WITH`, which starts no common table: the statement stays as written
@pytest.mark.parametrize(
    "statement",
    [
        "EXEC p @a = DEFAULT, @b = @m3 OUT WITH RESULT SETS ((a INT NOT NULL, b VARCHAR(10)))",
        "execute sp_execute_external_script @language = N'R', @script = N'x' WITH RESULT SETS NONE",
        "EXEC p WITH RECOMPILE",
        "SELECT c1 FROM t GROUP BY c1, c2 WITH (DISTRIBUTED_AGG), c3",
        "INSERT INTO u SELECT c1 FROM t GROUP BY c1 WITH (DISTRIBUTED_AGG)",
    ],
)
@pytest.mark.parametrize("head", ["", "CREATE PROCEDURE q AS ", "CREATE PROCEDURE q AS BEGIN ", "DECLARE @a INT\n"])
def test_an_option_without_a_grammar_is_kept(head, statement):
    end = " END" if head.endswith("BEGIN ") else ""
    sql = f"{head}{statement}{end}"
    if not head and statement.startswith(("SELECT", "INSERT")):
        pytest.skip("one query is read as in any other dialect, which refuses the hint")
    assert statement in "; ".join(written(sql))
    assert split_written(sql) == written(sql)
    # a procedure runs to its `GO`
    assert kinds(f"{sql}\n{'GO' if head.startswith('CREATE') else ''}\nSELECT 2")[-1] == "Select"


@pytest.mark.parametrize("operator", ["+", "-", "*", "/", "%", "&", "|", "^"])
def test_a_compound_assignment_is_a_set(operator):
    [tree] = trees(f"SET @a {operator}= 1 + 2")
    assert isinstance(tree, exp.Set)
    assert tree.sql("tsql") == f"SET @a = @a {operator} (1 + 2)"
    assert kinds(f"SET @a {operator}= 1\nDELETE FROM t") == ["Set", "Delete"]


@pytest.mark.parametrize(
    "statement",
    [
        "ALTER TABLE t ALTER COLUMN c DROP PERSISTED",
        "ALTER TABLE t ALTER COLUMN c DROP MASKED",
        "ALTER TABLE t ALTER COLUMN c DROP NOT FOR REPLICATION",
        "ALTER TABLE t ALTER COLUMN c DROP ROWGUIDCOL",
        "ALTER FULLTEXT INDEX ON t ALTER COLUMN c DROP STATISTICAL_SEMANTICS",
        "ALTER LOGIN l DROP CREDENTIAL c",
        "ALTER SERVER AUDIT SPECIFICATION s DROP (FAILED_LOGIN_GROUP)",
        "ALTER DATABASE SCOPED CONFIGURATION SET x = ROLLBACK",
        "ALTER TABLE t ADD s DATETIME2 GENERATED ALWAYS AS ROW START NOT NULL, e DATETIME2 GENERATED ALWAYS AS ROW END NOT NULL, PERIOD FOR SYSTEM_TIME (s, e)",
        "CREATE SCHEMA AUTHORIZATION dev GRANT SELECT ON t TO u",
        "CREATE SCHEMA AUTHORIZATION dev DENY SELECT ON t TO u REVOKE SELECT ON t FROM v",
        "CREATE SCHEMA s GRANT SELECT, DELETE ON t TO u WITH GRANT OPTION",
        "CREATE SCHEMA s AUTHORIZATION dev CREATE TABLE t (a INT) CREATE VIEW v AS SELECT a FROM t GRANT SELECT ON v TO u",
    ],
)
def test_a_part_of_a_statement_is_no_statement(statement):
    assert written(statement) == [statement]
    assert written(f"SELECT 1\n{statement}\nSELECT 2") == ["SELECT 1", statement, "SELECT 2"]


@pytest.mark.parametrize(
    "first",
    [
        "ALTER LOGIN l ADD CREDENTIAL c",
        "ALTER CREDENTIAL c WITH IDENTITY = 'x'",
        "ALTER TABLE t ADD PERIOD FOR SYSTEM_TIME (s, e)",
        "ALTER TABLE dbo.t SWITCH TO dbo.u",
    ],
)
@pytest.mark.parametrize("second", ["ALTER CREDENTIAL d WITH IDENTITY = 'y'", "ALTER TABLE t SET (LOCK_ESCALATION = AUTO)", "ALTER SEQUENCE s RESTART", "DROP TABLE u"])
def test_an_alter_takes_no_second_statement(first, second):
    assert len(trees(f"{first}\n{second}")) == 2


@pytest.mark.parametrize("after", ["IF @a = 1 SELECT 2", "BEGIN SELECT 2 END", "WHILE @a = 1 SELECT 2"])
@pytest.mark.parametrize("action", ["SET NULL", "SET DEFAULT", "CASCADE", "NO ACTION"])
def test_a_constraint_takes_no_statement(action, after):
    sql = f"ALTER TABLE t ADD CONSTRAINT c FOREIGN KEY (a) REFERENCES u (a) ON DELETE {action} ON UPDATE {action}"
    assert written(f"{sql}\n{after}") == written(sql) + written(after)


@pytest.mark.parametrize("head", ["", "CREATE PROCEDURE p WITH NATIVE_COMPILATION, SCHEMABINDING AS "])
def test_an_atomic_block_is_a_block(head):
    atomic = "ATOMIC WITH (TRANSACTION ISOLATION LEVEL = SNAPSHOT, LANGUAGE = N'us_english')"
    [tree] = trees(f"{head}BEGIN {atomic} DELETE FROM t END")
    assert tree.sql("tsql") == f"{head}BEGIN {atomic}; DELETE FROM t; END"
    assert kinds(f"{head}BEGIN {atomic} DELETE FROM t END\n{'GO' if head else ''}\nSELECT 1")[-1] == "Select"


@pytest.mark.parametrize("option", ["RETURNS NULL ON NULL INPUT", "CALLED ON NULL INPUT"])
def test_a_null_option_keeps_the_body(option):
    [tree] = trees(f"CREATE FUNCTION f(@a INT) RETURNS INT WITH {option} AS BEGIN RETURN 1 END")
    assert shape(tree) == "Create(RETURN)"
    assert "NULL INPUT AS BEGIN RETURN 1; END" in tree.sql("tsql")


@pytest.mark.parametrize("sql", ["ALTER LOGIN l DROP CREDENTIAL c SELECT 1", "SET @x.modify('r') DROP TABLE t"])
def test_a_statement_after_one_on_its_line(sql):
    assert len(trees(sql)) == 2


@pytest.mark.parametrize(
    "tail", ["(a) SELECT 1", "SELECT 1", "(a) VALUES (1)", "(a) EXEC p", "DEFAULT VALUES", "(a) OUTPUT inserted.a SELECT 1"]
)
@pytest.mark.parametrize("head", ["", "CREATE PROCEDURE p AS ", "BEGIN "])
def test_a_table_hint_of_an_insert(head, tail):
    end = " END" if head == "BEGIN " else ""
    sql = f"{head}INSERT INTO s.t WITH (TABLOCK, HOLDLOCK) {tail}{end}"
    [tree] = trees(sql)
    [insert] = tree.find_all(exp.Insert)
    assert "WITH (TABLOCK, HOLDLOCK)" in insert.sql("tsql") and not insert.args.get("with_")
    assert kinds(f"{sql}\n{'GO' if head.startswith('CREATE') else ''}\nSELECT 2")[-1] == "Select"
    assert "TABLOCK" not in insert.sql("postgres")


@pytest.mark.parametrize(
    "call",
    [
        "sp_configure 'x', 1",
        "sp_help 't'",
        "sp_who",
        "master.dbo.sp_who",
        "[sys].[sp_executesql] N'SELECT 1'",
        "master..xp_cmdshell @command = 'dir'",
        "sp_addrolemember db_owner, joe",
        "WAITFOR (RECEIVE TOP (1) @h = conversation_handle FROM q), TIMEOUT 5",
    ],
)
@pytest.mark.parametrize("before", ["SELECT 1\nGO\n", "DELETE FROM t\nGO 5\n"])
def test_a_batch_may_start_with_a_call(before, call):
    tree = trees(f"{before}{call};")[-1]
    assert isinstance(tree, exp.Command) and tree.sql("tsql") == call
    assert split_written(f"{before}{call}\nSELECT 2")[-2:] == [call, "SELECT 2"]


@pytest.mark.parametrize("sql", ["SELECT 1\nsp_help 't'", "SELECT 1; foo 'x', 1"])
def test_a_call_inside_a_batch_needs_exec(sql):
    assert all(not isinstance(tree, exp.Command) for tree in ferrosql.parse(sql, "tsql", error_level=ferrosql.ErrorLevel.IGNORE))


@pytest.mark.parametrize("dialect", ["sqlite", "mysql"])
@pytest.mark.parametrize("statement", ["DELETE FROM t", "UPDATE t SET a = 1"])
def test_a_row_offset_of_a_change_is_never_dropped(statement, dialect):
    sql = f"{statement} LIMIT 1, 2"
    assert ferrosql.transpile(sql, dialect, "tsql") == [sql]
    with pytest.raises(ferrosql.UnsupportedError):
        ferrosql.transpile(sql, dialect, "tsql", unsupported_level=ferrosql.ErrorLevel.RAISE)


def grows_linearly(script, small=20000):
    def seconds(count):
        sql = script(count)
        start = time.process_time()
        ferrosql.parse(sql, "tsql")
        return time.process_time() - start

    seconds(100)
    # a loaded machine slows single runs; quadratic work fails every time
    assert any(seconds(8 * small) < 24 * max(seconds(small), 0.02) for _ in range(3))


def test_semicolons_after_a_module_head_are_read_once():
    grows_linearly(lambda count: "ALTER PROCEDURE p AS (SELECT 1)" + ";" * count)


def test_the_destructive_statements_are_counted_once():
    grows_linearly(lambda count: "PRINT 1\n" * count + "DELETE FROM t\n" * count)


UNRESERVED = "COPY DISABLE ENABLE EXPLAIN GET GO MOVE RECEIVE RENAME SEND THROW".split()
RESERVED = (
    "ADD ALTER BACKUP BEGIN BREAK BULK CHECKPOINT CLOSE COMMIT CONTINUE CREATE DBCC DEALLOCATE DECLARE DELETE DENY DROP ELSE "
    "END EXEC EXECUTE FETCH GOTO GRANT IF INSERT KILL MERGE OPEN PRINT RAISERROR READTEXT RECONFIGURE RESTORE RETURN REVERT "
    "REVOKE ROLLBACK SAVE SELECT SET SETUSER SHUTDOWN TRUNCATE UPDATE UPDATETEXT USE WAITFOR WHILE WITH WRITETEXT"
).split()
# every place of a column, alias, table and function name
NAMES = [
    "SELECT a, {w} FROM t",
    "SELECT a, {w} INTO #t FROM t",
    "SELECT {w} FROM t",
    "SELECT 1 + {w} * 2 FROM t",
    "SELECT a AS {w} FROM t",
    "SELECT a AS {w} INTO #t FROM t",
    "SELECT a FROM {w}",
    "SELECT a FROM t AS {w}",
    "SELECT a FROM t {w}",
    "SELECT {w}(1) FROM t",
    "SELECT a FROM t WHERE {w} = 1",
    "SELECT a FROM t WHERE x = {w}",
    "SELECT a FROM t ORDER BY {w}",
    "SELECT a FROM t GROUP BY {w}",
    "SELECT CASE WHEN {w} = 1 THEN {w} ELSE {w} END FROM t",
    "SET @a = {w}",
    "UPDATE t SET {w} = 1",
    "UPDATE t SET a = {w}",
    "INSERT INTO t ({w}) VALUES (1)",
    "INSERT INTO {w} (a) VALUES (1)",
]


@pytest.mark.parametrize("template", NAMES)
@pytest.mark.parametrize("word", UNRESERVED)
def test_a_word_which_is_not_reserved_is_a_name(word, template):
    if template.startswith("SELECT {w}(") and word in ("COPY", "RENAME"):
        pytest.skip("no function name in any dialect's parser")
    sql = "DECLARE @x INT\n" + template.format(w=word.lower())
    want = written("DECLARE @x INT\n" + template.format(w="zz"))
    assert [one.upper() for one in written(sql)] == [one.upper().replace("ZZ", word) for one in want]


# T-SQL refuses these unquoted: read as a name or refused, never a statement of its own
@pytest.mark.parametrize("template", NAMES)
@pytest.mark.parametrize("word", RESERVED)
def test_a_reserved_word_in_a_name_s_place_is_no_statement(word, template):
    if template == "SELECT a FROM t {w}" or word == "END" and "CASE" in template:
        pytest.skip("T-SQL reads the statement or the block's end there")
    try:
        got = written("DECLARE @x INT\n" + template.format(w=word.lower()))
    except ParseError:
        return
    assert len(got) == 2


@pytest.mark.parametrize("word", UNRESERVED)
@pytest.mark.parametrize("statement", STATEMENTS)
def test_an_unreserved_word_names_a_table_of_every_statement(statement, word):
    named = re.sub(r"\bt\b", word.lower(), statement)
    if named == statement or word == "GO" and f"\n{word.lower()}" in named:
        pytest.skip("no table to rename")
    assert len(trees(f"{named}\nDELETE FROM u")) == len(trees(f"{statement}\nDELETE FROM u"))


@pytest.mark.parametrize(
    "sql",
    [
        "DECLARE c CURSOR FOR WITH cte AS (SELECT 1 AS a) SELECT a FROM cte",
        "DECLARE c CURSOR FOR WITH x AS (SELECT 1 AS a), y AS (SELECT a FROM x) SELECT a FROM y",
        "EXPLAIN WITH cte AS (SELECT 1 AS a) SELECT a FROM cte",
        "ALTER TABLE dbo.t ADD s DATETIME2 GENERATED ALWAYS AS ROW START NOT NULL DEFAULT SYSUTCDATETIME(), e DATETIME2 GENERATED ALWAYS AS ROW END NOT NULL DEFAULT '9999', PERIOD FOR SYSTEM_TIME (s, e)",
        "ALTER /* c */ TABLE dbo.t SWITCH TO dbo.t2",
        "ALTER -- c\nTABLE dbo.t SWITCH TO dbo.t2",
    ],
)
def test_review_statements_stay_whole(sql):
    assert len(trees(sql)) == 1
    assert len(trees(f"SELECT 1\n{sql}\nSELECT 2")) == 3


@pytest.mark.parametrize("operator", ["-", "+", "*", "/", "%", "&", "|", "^"])
def test_a_condition_goes_on_after_parentheses(operator):
    [tree] = trees(f"IF (1 + 1) {operator} 5 > 0 DELETE FROM t")
    assert isinstance(tree, exp.IfBlock) and tree.args["this"].sql("tsql").startswith("(1 + 1)")


def test_only_the_xml_method_is_kept_as_written():
    assert ferrosql.transpile("SET @a = dbo.modify(GETDATE())", "tsql", "postgres")[0].endswith("CURRENT_TIMESTAMP)")


@pytest.mark.parametrize("sql", ["DELETE", "DROP", "MERGE", "IF", "TRUNCATE", "ALTER", "WHILE"])
def test_a_lone_word_is_a_command_at_ignore(sql):
    [tree] = ferrosql.parse(sql, "tsql", error_level=ferrosql.ErrorLevel.IGNORE)
    assert tree.sql("tsql") == sql


def pieces(sql, **options):
    return list(ferrosql.iter_statements(sql, "tsql", **options))


def test_row_end_ends_no_block_of_statements():
    table = "CREATE TABLE t (s DATETIME2 GENERATED ALWAYS AS ROW START NOT NULL, e DATETIME2 GENERATED ALWAYS AS ROW END NOT NULL, PERIOD FOR SYSTEM_TIME (s, e))"
    read = pieces(f"BEGIN {table}; SELECT 1; END\nSELECT 3")
    assert not [piece.error for piece in read if piece.error]
    assert read[0].sql.endswith("END\nSELECT 3")


@pytest.mark.parametrize("permission", ["GRANT CREATE PROCEDURE TO u", "DENY SELECT, ALTER FUNCTION TO u", "REVOKE GRANT OPTION FOR CREATE TRIGGER FROM u"])
def test_a_permission_defines_no_module(permission):
    assert [piece.sql for piece in pieces(f"{permission};\nSELECT 1;\nSELECT 2;")][1:] == ["SELECT 1;", "SELECT 2;"]


def test_statements_keeps_what_follows_a_stray_end():
    read = pieces("SELECT 1; END IF @a = 1", error_level=ferrosql.ErrorLevel.IGNORE)
    assert [tree.sql("tsql") for piece in read for tree in piece.expressions if tree] == ["SELECT 1", "END IF @a = 1"]


@pytest.mark.parametrize("head", ["CREATE PROC", "CREATE PROCEDURE"])
def test_a_cte_of_a_procedure_is_written_once(head):
    [tree] = trees(f"{head} dbo.p AS BEGIN WITH cte AS (SELECT 1 AS a) SELECT a FROM cte END")
    assert tree.sql("tsql").count("WITH cte") == 1


@pytest.mark.parametrize("table", ["rows", "row"])
def test_a_table_named_rows_takes_no_fetch(table):
    assert written(f"SELECT a FROM {table}\nFETCH NEXT FROM c INTO @a") == [f"SELECT a FROM {table}", "FETCH NEXT FROM c INTO @a"]


@pytest.mark.parametrize("module", ["CREATE PROCEDURE p AS SELECT 1", "ALTER PROCEDURE p AS SELECT 1;", "CREATE TRIGGER g ON t FOR INSERT AS DELETE FROM u"])
def test_statements_keeps_the_count_of_a_go(module):
    assert pieces(f"{module}\nGO 2\nSELECT 2")[-1].sql == "GO 2\nSELECT 2"


@pytest.mark.parametrize("statement", ["DELETE FROM u", "DROP TABLE u", "TRUNCATE TABLE u"])
def test_a_reserved_word_after_a_comma_stays_a_statement(statement):
    assert statement in written(f"DECLARE @x INT\nSELECT a,\n{statement}")


@pytest.mark.parametrize(
    "statement",
    [
        "GRANT SELECT,\nDELETE ON t TO u",
        "CREATE TRIGGER g ON t AFTER INSERT,\nUPDATE,\nDELETE AS SELECT 1",
        "MERGE INTO t USING u ON t.a = u.a WHEN MATCHED THEN\nDELETE;",
    ],
)
def test_a_listed_word_on_its_own_line_is_no_statement(statement):
    assert len(trees(f"DECLARE @x INT\n{statement}")) == 2
