"""What a new user meets: the messages of `check`, `format` and the executor."""

import pytest

import ferrosql

USERS = {"users": ["id"]}


@pytest.mark.parametrize(
    "sql,names",
    [
        ("SELECT id FROM users u, users v", ["u", "v"]),
        ("SELECT id FROM users u JOIN users v ON 1 = 1", ["u", "v"]),
        ("SELECT id FROM users, users v", ["users", "v"]),
        # different tables keep their names
        ("SELECT id FROM users u, orders o", ["users", "orders"]),
    ],
)
def test_ambiguous_column_names_the_relations_apart(sql, names):
    (found,) = ferrosql.check(sql, USERS | {"orders": ["id"]})
    assert found.message == f"column 'id' is ambiguous between {', '.join(names)}"
    assert found.suggestions == names


@pytest.mark.parametrize(
    "sql,line,message",
    [
        ("SELECT a FORM t", 1, "col 15: Invalid expression / Unexpected token"),
        # the error's line, not the first of its statement
        ("SELECT 1;\n\nSELECT\n  a,\n  b FORM t", 5, "col 10: Invalid expression / Unexpected token"),
        ("SELECT 1;\r\nSELECT 'ü';\r\nSELECT\r\n 'abc", 4, "col 5: Error tokenizing"),
    ],
)
def test_format_says_where_a_statement_does_not_parse(sql, line, message):
    (found,) = ferrosql.format_sql(sql, "databricks").unchanged
    assert found.line == line
    assert found.reason.startswith(f"it does not parse, {message}"), found.reason
    assert "\n" not in found.reason and "\r" not in found.reason


ROWS = {"t": [{"n": 1}]}


@pytest.mark.parametrize(
    "sql,table",
    [
        ("SELECT * FROM nope", "nope"),
        ("SELECT * FROM t JOIN nope ON 1 = 1", "nope"),
        ("SELECT * FROM db.nope", "db.nope"),
        ("WITH x AS (SELECT * FROM t) SELECT * FROM x, Nope", "nope"),
        ("SELECT * FROM t WHERE n IN (SELECT * FROM nope)", "nope"),
        ("SELECT n FROM nope", "nope"),
    ],
)
def test_execute_names_the_table_which_tables_lacks(sql, table):
    with pytest.raises(ferrosql.OptimizeError, match=f"^table '{table}' is not in `tables`$"):
        ferrosql.executor.execute(sql, tables=ROWS)


def test_execute_names_a_table_which_only_the_schema_has():
    with pytest.raises(ferrosql.ExecuteError, match="table 'nope' is not in `tables`"):
        ferrosql.executor.execute("SELECT * FROM nope", schema={"nope": {"a": "int"}}, tables=ROWS)


def test_execute_keeps_other_errors():
    with pytest.raises(ferrosql.OptimizeError, match="Column 'm' could not be resolved"):
        ferrosql.executor.execute("WITH x AS (SELECT n FROM t) SELECT m FROM x", tables=ROWS)
    assert ferrosql.executor.execute("WITH x AS (SELECT * FROM t) SELECT * FROM x", tables=ROWS).rows == [(1,)]


@pytest.mark.parametrize("call", [ferrosql.parse_one, ferrosql.parse, ferrosql.transpile, ferrosql.tokenize])
def test_token_error_says_where(call):
    sql = "select 1,\n 'ab"
    with pytest.raises(ferrosql.TokenError) as raised:
        call(sql)
    # as sqlglot: the offsets of the quoted context
    start, end = raised.value.start, raised.value.end
    assert str(raised.value) == f"Error tokenizing '{sql[start:end]}'"
