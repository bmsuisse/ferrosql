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
