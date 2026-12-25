"""`ferrosql.query_facts`: plain data, redacted unless asked, and silent about nothing."""

import pytest

import ferrosql
from ferrosql.errors import SqlglotError


@pytest.mark.parametrize("dialect", ["databricks", "duckdb"])
def test_plain_data(dialect):
    sql = "SELECT a, (SELECT max(v.x) FROM v) AS m FROM s.t WHERE a = 'secret' AND EXISTS (SELECT 1 FROM u)"
    [facts] = ferrosql.query_facts(sql, dialect)
    assert facts["kind"] == "query"
    assert facts["reads"] == [(None, None, "u"), (None, None, "v"), (None, "s", "t")]
    assert facts["writes"] == []
    assert facts["complete"] and facts["incomplete"] == []
    assert [(c["name"], c["reads"]) for c in facts["columns"]] == [
        ("a", [(None, "s", "t")]),
        ("m", [(None, None, "v")]),
    ]
    assert "secret" not in repr(facts)
    assert facts["predicates"][0]["clause"] == "where"
    assert "'secret'" in ferrosql.query_facts(sql, dialect, redact=False)[0]["predicates"][0]["sql"]


def test_errors_do_not_quote_the_sql():
    with pytest.raises(SqlglotError) as error:
        ferrosql.query_facts("SELECT 'secret' FROM (", "duckdb")
    assert "secret" not in str(error.value)


def test_a_command_is_incomplete_and_not_quoted():
    [facts] = ferrosql.query_facts("VACUUM secret_value", "databricks")
    assert not facts["complete"]
    assert "secret_value" not in repr(facts)


def test_nested_predicates_are_not_all_written():
    inner = " OR ".join(["a = 1"] * 2000)
    sql = "SELECT a FROM t WHERE a IN (" * 120 + f"SELECT a FROM t WHERE {inner}" + ")" * 120
    [facts] = ferrosql.query_facts(sql, "duckdb")
    written = [p["sql"] for p in facts["predicates"]]
    assert None in written and any(written)
