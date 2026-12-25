"""`ferrosql.output_schema`: names and types, `None` where not known."""

import ferrosql
import pytest

SCHEMA = {"main.t": {"a": "int", "u": None}, "names": ["n"], "gone": None}


@pytest.mark.parametrize("dialect", ["databricks", "duckdb"])
def test_output_schema(dialect):
    found = ferrosql.output_schema("SELECT a, u, n FROM t CROSS JOIN names", SCHEMA, dialect)
    assert found["complete"]
    assert [name for name, _ in found["columns"]] == ["a", "u", "n"]
    assert [kind is None for _, kind in found["columns"]] == [False, True, True]

    found = ferrosql.output_schema("SELECT * FROM gone", SCHEMA, dialect)
    assert found == {"columns": [("*", None)], "complete": False}

    found = ferrosql.output_schema("SELECT * FROM t", SCHEMA, dialect, incomplete=["main.t"])
    assert found == {"columns": [("*", None)], "complete": False}


def test_errors():
    with pytest.raises(TypeError):
        ferrosql.output_schema("SELECT 1", {"t": "abc"})
    with pytest.raises(ferrosql.errors.ParseError):
        ferrosql.output_schema("SELECT (", {})
