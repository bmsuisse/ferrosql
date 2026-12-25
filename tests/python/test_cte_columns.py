"""A column list on a reference to a CTE: `lineage` keeps what sqlglot does, which is to ignore it."""

from ferrosql.lineage import lineage


def test_lineage_ignores_the_list_on_a_cte_reference():
    sql = "WITH c AS (SELECT x AS a, y AS b FROM s.t) SELECT r.a FROM c AS r(b, a)"
    leaves = [node.name for node in lineage("a", sql, schema=None, dialect="databricks").walk() if not node.downstream]
    assert leaves == ["t.x"]
