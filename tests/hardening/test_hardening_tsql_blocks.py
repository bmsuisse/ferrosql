"""T-SQL statements a destructive-statement check must see, and related parse gaps."""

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
    assert not any(tree.find(exp.Command) and not tree.sql("tsql").startswith("GO") for tree in trees(sql))
    round_trips(sql)


@pytest.mark.parametrize(
    "sql",
    [
        "DECLARE @a INT;\nSELECT f(x) DELETE FROM t",
        "SELECT 1\nDELETE FROM t",
        "SET RECOVERY FULL\nDELETE FROM t",
        "PRINT 'a' DROP USER u",
        "CREATE TRIGGER g ON t FOR INSERT AS BEGIN\nFETCH NEXT FROM c DELETE FROM t\nEND",
        "CREATE TRIGGER g ON t FOR INSERT AS SELECT 1 AS after\nDELETE FROM t",
        "SHOW x\nSELECT 1 AS after\nDELETE FROM t",
        "PRINT 'a' DROP LOGIN u",
        "PRINT 'a' DROP ROLE r",
        "CREATE TRIGGER tr ON t AFTER INSERT AS BEGIN DELETE FROM u END",
        "BEGIN TRY DELETE FROM t",
        "BEGIN DELETE FROM t",
    ],
)
def test_unparsed_statements_are_errors(sql):
    with pytest.raises(ParseError):
        ferrosql.parse(sql, "tsql")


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


@pytest.mark.parametrize("word", ["after", "of", "for_"])
def test_trigger_keeps_a_delete_after_an_alias(word):
    with pytest.raises(ParseError):
        trees(f"CREATE TRIGGER g ON t FOR INSERT AS SELECT a {word}\nDELETE FROM t")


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


@pytest.mark.parametrize("target", ["[t]", '"t"', "WITH (TABLOCK) FROM t"])
def test_trigger_keeps_a_delete_of_any_target(target):
    with pytest.raises(ParseError):
        trees(f"CREATE TRIGGER g ON t FOR INSERT AS SELECT a after\nDELETE {target}")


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
        *["PRINT 'a' SELECT 2", "SELECT 1; ELSE SELECT 2"],
    ],
)
def test_without_a_destructive_statement_nothing_new_is_an_error(sql):
    assert trees(sql)
    with pytest.raises(ParseError):
        trees(sql + "\nIF @a = 1 DELETE FROM t ELSE ELSE")


# What the older parser gives: main's outputs, saved.
AS_BEFORE = [
    ('ALTER PROCEDURE p AS BEGIN TRY SELECT 1 END TRY BEGIN CATCH THROW; END CATCH', [('Command', 'ALTER PROCEDURE p AS BEGIN TRY SELECT 1 END TRY BEGIN CATCH THROW'), ('Command', 'END CATCH')]),
    ('CREATE TRIGGER g ON t FOR INSERT AS BEGIN TRY SELECT 1 END TRY BEGIN CATCH THROW; END CATCH', [('Command', 'CREATE TRIGGER g ON t FOR INSERT AS BEGIN TRY SELECT 1 END TRY BEGIN CATCH THROW'), ('Command', 'END CATCH')]),
    ('CREATE TRIGGER g ON t FOR INSERT AS BEGIN TRY SELECT 1; END TRY BEGIN CATCH SELECT 2; END CATCH', [('Command', 'CREATE TRIGGER g ON t FOR INSERT AS BEGIN TRY SELECT 1'), ('Command', 'END TRY BEGIN CATCH SELECT 2'), ('Command', 'END CATCH')]),
    ('ALTER PROCEDURE p AS IF @a=1 BEGIN SELECT 1;\nEND\nELSE BEGIN SELECT 2 END', [('Command', 'ALTER PROCEDURE p AS IF @a=1 BEGIN SELECT 1'), ('Command', 'END ELSE BEGIN SELECT 2 END')]),
    ("PRINT 'a' SELECT 2", [('Command', "PRINT 'a' SELECT 2")]),
    ('UPDATE t SET a=1\nSET @x = 1', [('Update', 'UPDATE t SET @x = 1')]),
]


@pytest.mark.parametrize("sql, want", AS_BEFORE)
def test_the_fallback_reads_as_before(sql, want):
    assert [(type(tree).__name__, tree.sql("tsql")) for tree in trees(sql)] == want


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
        ("BEGIN IF @a = 1 SET @b = 1\nEXEC q; END", ["BEGIN IF @a = 1 SET @b = 1\nEXEC q", "END"]),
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


@pytest.mark.parametrize(
    "sql",
    [
        "BEGIN INSERT INTO t\nDELETE FROM u END",
        "IF @a=1 GRANT SELECT ON t TO u\nDELETE FROM t",
    ],
)
def test_a_destructive_statement_it_cannot_read_is_an_error(sql):
    with pytest.raises(ParseError):
        trees(sql)
    assert any(piece.error for piece in ferrosql.iter_statements(sql, "tsql"))


def test_a_delete_after_a_trigger_kept_as_text_is_an_error():
    # `statements()` reads the `DELETE` on its own, as unconditional
    with pytest.raises(ParseError):
        trees("CREATE TRIGGER t ON x FOR DELETE AS IF @@ROWCOUNT > 1 BEGIN ROLLBACK; DELETE FROM y; END")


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
    # The trigger is kept as text: a `DELETE` read on its own would be shown as unconditional
    sql = "CREATE TRIGGER g ON t AFTER INSERT AS BEGIN\nIF @a = 1 BEGIN BEGIN TRAN;\nDELETE FROM d;\nEND\nEND"
    with pytest.raises(ParseError):
        trees(sql)
    pieces = list(ferrosql.iter_statements(sql, "tsql"))
    assert any(piece.error for piece in pieces)
    assert not [node for piece in pieces for tree in piece.expressions if tree for node in tree.find_all(exp.Delete)]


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
    # Written as sqlglot writes it, which is not T-SQL's order
    assert written("BEGIN DELETE FROM t OUTPUT deleted.a END") == ["BEGIN DELETE OUTPUT deleted.a FROM t; END"]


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
