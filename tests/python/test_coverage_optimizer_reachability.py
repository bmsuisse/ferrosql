"""projection_reachability and prune_projections per root output, against sqlglot."""

import importlib
import unittest

from parity import Differences, outcome

PACKAGES = ("sqlglot", "ferrosql")
QUERIES = [
    "SELECT x.a AS a FROM x AS x",
    "SELECT q.a AS x, q.b AS y FROM (SELECT t.a AS a, t.b AS b, t.c AS c FROM t AS t) AS q WHERE q.c > 0",
    "WITH q AS (SELECT t.a AS a, t.b AS b FROM t AS t), r AS (SELECT t.c AS c FROM t AS t) "
    "SELECT q.a AS a, (SELECT MAX(r.c) AS _col_0 FROM r AS r) AS m FROM q AS q",
    "SELECT y.a AS a, y.b AS b FROM (SELECT x.a AS a, x.b AS b FROM x AS x UNION ALL SELECT z.a AS a, z.b AS b FROM z AS z) AS y",
    "WITH q AS (SELECT 1 AS n, COUNT(*) AS m, t.a AS a FROM t AS t GROUP BY 1, 3) SELECT q.n AS n, q.m AS m FROM q AS q",
    "SELECT q.s AS s, q.n AS n FROM (SELECT SUM(t.a) AS s, 1 AS n FROM t AS t) AS q",
    "SELECT q.a AS a FROM (SELECT DISTINCT t.a AS a, t.b AS b FROM t AS t ORDER BY 2) AS q",
    "SELECT a AS a FROM x",
    "SELECT q.a AS a, q.a AS b FROM (SELECT x.a AS a, x.b AS b FROM x AS x UNION BY NAME SELECT z.b AS b, z.a AS a FROM z AS z) AS q",
    "SELECT " + ", ".join(f"q.c{i} AS c{i}" for i in range(70)) + " FROM (SELECT "
    + ", ".join(f"t.c{i} AS c{i}" for i in range(70)) + " FROM t AS t) AS q",
    "SELECT * FROM x",
    "SELECT y.a AS a FROM (SELECT * FROM x) AS y",
    "SELECT 1 AS a UNION SELECT 1 AS a, 2 AS b",
    "DELETE FROM x WHERE x.a IN (SELECT y.b AS b FROM y AS y)",
    "CREATE TABLE t AS WITH q AS (SELECT x.a AS a FROM x AS x) SELECT q.a AS a FROM q AS q",
    "DROP TABLE x",
]


def run(package, sql, whole_query, roots):
    glot = importlib.import_module(package)
    module = importlib.import_module(f"{package}.optimizer.pushdown_projections")
    journal = importlib.import_module(f"{package}.optimizer.journal")
    tree = glot.parse_one(sql)
    found = module.projection_reachability(tree, whole_query=whole_query)
    result = [
        (
            scope.expression.sql(),
            found.live[scope],
            found.selections[scope],
            found.is_agg.get(scope),
            [(a.sql(), b.sql()) for a, b in found.group_by_ordinals.get(scope, [])],
            found.set_names.get(scope),
        )
        for scope in found.scopes
    ]
    for root in roots:
        for remove_ctes in (True, False):
            entries = []
            module.prune_projections(found, root, journal=entries, remove_ctes=remove_ctes)
            result.append((root, remove_ctes, tree.sql(), repr(tree), [(n.sql(), key) for n, key, _ in entries]))
            journal.revert(entries)
            result.append(tree.sql())
    module.prune_projections(found, roots[0])
    return result, tree.sql()


class TestReachability(Differences, unittest.TestCase):
    def test_roots(self):
        for sql in QUERIES:
            for whole_query, roots in ((False, (0, 1, 69)), (True, (0,))):
                self.check((sql, whole_query), *(outcome(run, p, sql, whole_query, roots) for p in PACKAGES))


if __name__ == "__main__":
    unittest.main()
