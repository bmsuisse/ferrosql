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
