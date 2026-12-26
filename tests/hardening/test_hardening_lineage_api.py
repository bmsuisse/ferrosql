"""The dependency lineage: it may name a table too many, never one too few while `complete`."""

import pytest

import ferrosql

PARTIAL = {"a": ["k", "x"], "b": ["k", "y"]}


def sources(column):
    return {str(source) for source in column.sources}


@pytest.mark.parametrize("join", ["JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"])
def test_using_key_behind_a_star(join):
    for sql in [
        f"SELECT * FROM a {join} b USING (k)",
        f"SELECT d.k FROM (SELECT * FROM a {join} b USING (k)) AS d",
    ]:
        first = ferrosql.partial_lineage(sql, PARTIAL, "databricks").columns[0]
        assert sources(first) == {"a.k", "b.k"}, sql


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT x.id FROM s1.x, s2.x",
        "SELECT x.id AS id FROM s1.x JOIN s2.x ON true",
        "SELECT x.a FROM (SELECT a FROM p) x, s2.x",
    ],
)
def test_two_relations_of_one_name(sql):
    column = ferrosql.partial_lineage(sql, None, "databricks").columns[0]
    assert not column.complete and column.unresolved[0].kind == "ambiguous"


def test_two_relations_of_one_name_behind_a_star():
    for sql in ["SELECT x.* FROM s1.x, s2.x", "SELECT struct(x.*) FROM s1.x, s2.x"]:
        columns = ferrosql.partial_lineage(sql, None, "databricks").columns
        assert set().union(*map(sources, columns)) == {"s1.x.*", "s2.x.*"}, sql
    exact = ferrosql.partial_lineage("SELECT s1.x.id FROM s1.x, s2.x", None, "databricks").columns[0]
    assert exact.complete and sources(exact) == {"s1.x.id"}
