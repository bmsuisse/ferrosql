"""Over a tree of its own, lineage copies the query for `source` only when the tree is first looked at.
With `copy=False` it copies at once, so both must read the same."""

import pytest

import ferrosql
from ferrosql import exp
from ferrosql.lineage import lineage

QUERIES = [
    ("WITH c AS (SELECT x AS a, y AS b FROM t) SELECT a + b AS s, a FROM c", {}),
    ("SELECT a FROM (SELECT a, b FROM t UNION SELECT c, d FROM u) AS s", {}),
    ("SELECT (SELECT MAX(u.b) FROM u WHERE u.k = t.k) AS m, * FROM t", {}),
    # The same select followed for two sources, and columns qualified only while following them
    ("WITH c AS (SELECT a FROM t) SELECT x.a + y.a AS s FROM c AS x, c AS y", {}),
    ("SELECT a FROM (SELECT b AS a, a AS z FROM (SELECT c AS b, d AS a FROM t) AS i) AS o", {"qualify_columns": False}),
    ("SELECT u FROM t, UNNEST(t.arr) AS _(u)", {}),
    ("SELECT a_x FROM (SELECT k, a, v FROM t) PIVOT (SUM(v) AS a FOR a IN ('x'))", {}),
]


def graph(sql, copy, **options):
    query = sql if copy else ferrosql.parse_one(sql)
    roots = lineage(None, query, {}, copy=copy, **options)
    return [node for root in roots.values() for node in root.walk()]


def read(nodes):
    def shown(tree):
        return None if tree is None else tree.sql()

    return [
        (n.name, n.expression.sql(), n.source.sql(), n.expression.parent is n.source, shown(n.expression.parent))
        for n in nodes
    ]


@pytest.mark.parametrize("sql, options", QUERIES)
def test_late_copies_read_like_copies_made_at_once(sql, options):
    expected = read(graph(sql, copy=False, **options))
    assert read(graph(sql, copy=True, **options)) == expected
    # Whatever is read first
    nodes = graph(sql, copy=True, **options)
    sources = [n.source.sql() for n in reversed(nodes)]
    assert sources[::-1] == [row[2] for row in expected]
    assert read(nodes) == expected


@pytest.mark.parametrize("sql, options", QUERIES)
def test_edit_through_one_node_before_another_is_read(sql, options):
    found = []
    for copy in (True, False):
        nodes = graph(sql, copy, **options)
        nodes[-1].expression.root().find(exp.Identifier).set("this", "edited")
        found.append(read(nodes))
    assert found[0] == found[1]
