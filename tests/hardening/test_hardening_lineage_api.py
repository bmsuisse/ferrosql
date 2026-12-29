"""The dependency lineage: it may name a table too many, never one too few while `complete`."""

import pytest

import ferrosql
import ferrosql.lineage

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


BY_NAME = {"t1": {"a": "INT", "b": "INT"}, "t2": {"a": "INT", "b": "INT"}, "t3": {"c": "INT", "a": "INT"}}


@pytest.mark.parametrize(
    ("sql", "column", "expected"),
    [
        ("SELECT a, b FROM t1 UNION ALL BY NAME SELECT b, a FROM t2", "b", ["t1.b", "t2.b"]),
        ("WITH u AS (SELECT a, b FROM t1 UNION ALL BY NAME SELECT b, a FROM t2) SELECT b FROM u", "b", ["t1.b", "t2.b"]),
        ("SELECT a FROM t1 UNION ALL BY NAME SELECT b FROM t2", "b", ["t2.b"]),
        ("SELECT a FROM t1 UNION ALL BY NAME SELECT b FROM t2", "a", ["t1.a"]),
        ("SELECT * FROM (SELECT * FROM t1 UNION BY NAME SELECT c AS b FROM t3) AS s", "b", ["t1.b", "t3.c"]),
        ("SELECT a, b FROM t1 UNION BY NAME SELECT b, a FROM t2 UNION BY NAME SELECT c, a FROM t3", "c", ["t3.c"]),
        # the names a `UNION BY NAME` below a positional one adds
        (
            "((SELECT a FROM t1 UNION BY NAME SELECT b FROM t2) UNION ALL SELECT a, b FROM t2) "
            "UNION BY NAME SELECT c AS b FROM t3",
            "b",
            ["t2.b", "t2.b", "t3.c"],
        ),
        # a narrower right operand below the query asked about fills the column with NULL
        (
            "SELECT b, a FROM t1 UNION BY NAME (SELECT a, b FROM t2 UNION ALL BY NAME SELECT a FROM t1)",
            "b",
            ["t1.b", "t2.b"],
        ),
    ],
)
def test_union_by_name_is_followed_by_name(sql, column, expected):
    """sqlglot #9605: by position, `b` of the first query reads `t2.a`."""

    def leaves(node):
        return [name for child in node.downstream for name in leaves(child)] if node.downstream else [node.name]

    assert leaves(ferrosql.lineage.lineage(column, sql, BY_NAME, dialect="duckdb")) == expected
    columns = ferrosql.partial_lineage(sql, BY_NAME, "duckdb").columns
    assert sources(next(found for found in columns if found.name == column)) == set(expected)


def test_union_by_name_lists_every_column():
    sql = "SELECT a FROM t1 UNION ALL BY NAME SELECT b FROM t2"
    assert list(ferrosql.lineage.lineage(None, sql, BY_NAME, dialect="duckdb")) == ["a", "b"]
    with pytest.raises(ferrosql.errors.SqlglotError):
        # pinned by sqlglot's tests: a narrower right operand lacks a column of the left one
        ferrosql.lineage.lineage("b", "SELECT a, b FROM t1 UNION ALL BY NAME SELECT a FROM t2", BY_NAME, dialect="duckdb")
