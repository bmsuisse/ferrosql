"""lineage.py: the node graph, on_node order, HTML and errors, against sqlglot."""

import importlib
import re
import unittest

from parity import Differences, ferrosql, sqlglot  # noqa: F401

PACKAGES = ("sqlglot", "ferrosql")

SCHEMA = {"x": {"a": "INT", "b": "INT", "c": "INT"}, "y": {"b": "INT", "c": "INT", "d": "INT"}, "t": {"k": "TEXT", "v": "INT", "w": "INT"}}

# (column, sql, keyword arguments)
CASES = [
    ("a", "SELECT a FROM x", {}),
    ("a", "SELECT a FROM x", {"nope": True}),
    ("a", "SELECT ((( a FROM x", {}),
    ("a", "SELECT a FROM x", {"sources": {"x": "SELECT ((( a"}}),
    ("m", "SELECT (SELECT b FROM y WHERE y.c = x.c UNION SELECT c FROM y) AS m FROM x", {"trim_selects": False}),
    ("m", "SELECT a IN (WITH q AS (SELECT b FROM y) SELECT b FROM q) AS m FROM x", {}),
    ("m", "SELECT ((SELECT b FROM y)) AS m FROM x", {}),
    ("a", "SELECT a FROM (SELECT a FROM x) AS s PIVOT(SUM(a) FOR a IN (1))", {}),
    ("a", "SELECT a FROM x AS q(a) PIVOT(SUM(a) FOR b IN (1)) AS p", {"qualify_columns": False}),
    ("a", "SELECT a FROM x", {"schema": {}}),
    (None, "SELECT a, b AS z, b + b AS s FROM x", {}),
    (None, "SELECT a, a FROM x", {}),
    ("A", "SELECT a FROM x", {"dialect": "snowflake"}),
    ("nope", "SELECT a FROM x", {}),
    ("a", "INSERT INTO z SELECT a FROM x", {}),
    ("a", "DELETE FROM x", {}),
    ("a", "CREATE TABLE z AS SELECT a FROM x", {}),
    ("a", "UPDATE x SET a = 1", {}),
    ("a", "VALUES (1)", {}),
    (None, "SELECT 1", {}),
    (None, "SELECT * FROM x", {"qualify_columns": False}),
    (None, "SELECT 1, a FROM x", {"qualify_columns": False}),
    (None, "SELECT a + 1, b FROM x", {"qualify_columns": False}),
    ("a", "SELECT a FROM x, y", {"schema": {}}),
    ("a", "SELECT a FROM x", {"schema": {}, "qualify_columns": False}),
    ("a", "SELECT a FROM z.x", {"qualify_columns": False}),
    ("a", "SELECT a FROM (SELECT a FROM x) AS s", {"qualify_columns": False}),
    ("a", "SELECT a FROM x", {"identify": True, "quote_identifiers": True}),
    ("a", "SELECT a FROM x", {"isolate_tables": True}),
    ("a", "SELECT nope AS a FROM x", {"validate_qualify_columns": True}),
    ("a", "SELECT * FROM x", {"expand_stars": False}),
    ("a", "SELECT a FROM x", {"trim_selects": False}),
    ("a", "(SELECT a FROM x)", {}),
    ("a", "((SELECT a, b FROM x))", {}),
    ("a", "SELECT a FROM x UNION SELECT b FROM y", {}),
    (None, "SELECT a, b FROM x UNION ALL SELECT b, c FROM y INTERSECT SELECT c, d FROM y", {}),
    ("a", "SELECT * FROM (SELECT a FROM x UNION SELECT b FROM y UNION SELECT c FROM y) AS u", {}),
    ("a", "WITH u AS (SELECT a FROM x UNION SELECT a FROM u) SELECT a FROM u", {}),
    ("a", "SELECT a FROM x UNION SELECT * FROM unknown", {"schema": {}}),
    ("b", "SELECT a, b FROM x UNION SELECT b FROM y", {}),
    ("z", "SELECT a AS z FROM x UNION SELECT b, c FROM y", {}),
    ("a", "SELECT * FROM unknown UNION SELECT b FROM y", {"schema": {}}),
    ("a", "SELECT a, (SELECT MAX(b) FROM y WHERE y.c = x.c) AS m FROM x", {}),
    ("m", "SELECT a, (SELECT MAX(b) FROM y WHERE y.c = x.c) AS m FROM x", {}),
    ("m", "SELECT (SELECT b FROM y UNION SELECT c FROM y) AS m FROM x", {}),
    ("m", "SELECT EXISTS(SELECT 1 FROM y) AS m, a FROM x", {}),
    ("m", "SELECT a IN (SELECT b, c FROM y) AS m FROM x", {}),
    ("m", "SELECT ARRAY(SELECT b FROM y) AS m FROM x", {"dialect": "bigquery"}),
    ("a", "WITH c AS (SELECT a FROM x) SELECT a FROM c AS d", {}),
    ("a", "WITH c AS (SELECT a FROM x), e AS (SELECT a FROM c) SELECT e.a FROM e", {}),
    (None, "WITH c AS (SELECT a, b FROM x) SELECT c1.a, c2.b FROM c AS c1 JOIN c AS c2 ON c1.a = c2.a", {}),
    ("a", "SELECT s.a FROM (SELECT * FROM unknown) AS s", {"schema": {}}),
    ("a", "SELECT * FROM unknown", {"schema": {}}),
    ("a", "SELECT * FROM unknown, x", {"schema": {}}),
    ("a", "SELECT * FROM (SELECT * FROM unknown) AS s, (SELECT 1 AS q) AS r", {"schema": {}}),
    ("*", "SELECT * FROM unknown", {"schema": {}}),
    ("a", "SELECT a FROM x", {"sources": {"x": "SELECT q AS a FROM w"}}),
    ("a", "SELECT a FROM x AS z", {"sources": {"x": "SELECT q AS a FROM w", "w": "SELECT r AS q FROM v"}}),
    ("a", "SELECT a FROM db.x", {"sources": {"db.x": "SELECT q AS a FROM w"}}),
    ("a", "SELECT a FROM X", {"sources": {'"X"': "SELECT q AS a FROM w", "x": "SELECT p AS a FROM v"}}),
    ("a", "SELECT a FROM x", {"sources": {"x": "SELECT a FROM x"}}),
    ("a", "SELECT a FROM y", {"sources": {"x": "SELECT q AS a FROM w"}}),
    ("a", "SELECT x.a FROM x CROSS JOIN LATERAL (SELECT x.a AS q) AS l", {}),
    ("a", "SELECT a FROM UNNEST([1, 2]) AS t(a)", {}),
    ("a", "SELECT u AS a FROM x CROSS JOIN UNNEST(x.b) AS t(u)", {"dialect": "presto"}),
    ("a", "SELECT u AS a FROM (SELECT b FROM x) AS s CROSS JOIN UNNEST(s.b) AS t(u)", {"dialect": "presto"}),
    ("a", "SELECT a FROM x LATERAL VIEW EXPLODE(b) t AS a", {"dialect": "spark"}),
    ("a", "SELECT t.a FROM (SELECT b FROM x) AS s LATERAL VIEW EXPLODE(s.b) t AS a", {"dialect": "spark"}),
    ("a", "SELECT a FROM (VALUES (1), (2)) AS t(a)", {}),
    ("f", "SELECT f.value AS f FROM x, LATERAL FLATTEN(input => x.b) AS f", {"dialect": "snowflake"}),
    ("col", "SELECT col FROM x, TABLE(f(x.a)) AS t(col)", {}),
    ("a", "SELECT a FROM x WHERE a > 1 GROUP BY a ORDER BY a", {}),
    ("s", "SELECT SUM(a) OVER (PARTITION BY a ORDER BY x.a) AS s FROM x", {}),
    ("s", "SELECT a + a + x.a AS s FROM x", {}),
    ("s", "SELECT STRUCT(a AS p, a AS q) AS s FROM x", {"dialect": "bigquery"}),
    ("a", "SELECT a FROM x AS x(a, b)", {}),
    ("q", "WITH c(q) AS (SELECT a FROM x) SELECT q FROM c", {}),
    ("a_s", "SELECT * FROM t PIVOT(SUM(v) AS s, MAX(w) FOR k IN ('a', 'b'))", {}),
    (None, "SELECT * FROM t PIVOT(SUM(v) FOR k IN ('a', 'b')) AS p", {}),
    (None, "SELECT * FROM t PIVOT(SUM(v) AS s, MAX(w) AS m FOR k IN ('a' AS p, 'b'))", {}),
    (None, "SELECT * FROM t PIVOT(SUM(v + w) FOR k IN ('a')) AS p(q, r)", {}),
    (None, "SELECT * FROM unknown PIVOT(SUM(v) FOR k IN ('a')) AS p(q, r)", {"schema": {}}),
    (None, "SELECT p.w, p.a FROM unknown PIVOT(SUM(v) FOR k IN ('a')) AS p", {"schema": {}}),
    (None, "SELECT * FROM (SELECT k, v, w FROM t) PIVOT(SUM(v) FOR k IN ('a', 'b'))", {}),
    (None, "SELECT * FROM (SELECT * FROM unknown) PIVOT(SUM(v) FOR k IN ('a')) AS p", {"schema": {}}),
    (None, "WITH c AS (SELECT k, v, w FROM t) SELECT * FROM c PIVOT(SUM(v) FOR k IN ('a', 'b')) AS p", {}),
    (None, "WITH c AS (SELECT k, v, w FROM t) SELECT * FROM c PIVOT(SUM(v) FOR k IN ('a')) AS p(q, r)", {}),
    (None, "SELECT * FROM t UNPIVOT(val FOR name IN (v, w)) AS u", {}),
    (None, "SELECT * FROM t UNPIVOT((m, n) FOR name IN ((v, w), (k, w))) AS u", {}),
    (None, "SELECT * FROM t UNPIVOT((m, n) FOR name IN (v, w)) AS u", {}),
    (None, "SELECT * FROM t UNPIVOT(val FOR name IN (v AS 'p', w)) AS u(h, i, j)", {}),
    (None, "SELECT * FROM t PIVOT(SUM(v) FOR k IN ('a', 'b')) UNPIVOT(val FOR name IN (a, b))", {}),
    (None, "SELECT * FROM t UNPIVOT(val FOR name IN (v)) PIVOT(MAX(val) FOR name IN ('v')) AS z", {}),
    (None, "SELECT * FROM t UNPIVOT(val FOR name IN (v)) AS a(g, h, i, j) UNPIVOT(z FOR y IN (i)) AS b(l, m, n, o, p)", {}),
    (None, "SELECT * FROM t PIVOT(SUM(v) FOR k IN ('a')) AS p JOIN t AS q PIVOT(SUM(v) FOR k IN ('b')) AS r ON 1", {}),
    ("a", "SELECT a FROM t PIVOT(SUM(v) FOR k IN (a))", {"dialect": "bigquery"}),
    ("a", "SELECT a FROM t PIVOT(SUM(v) FOR k IN ('a'))", {"dialect": "bigquery", "qualify_columns": False}),
    ("a", "SELECT p.a FROM t PIVOT(SUM(v) FOR k IN ('a')) AS p", {"qualify_columns": False}),
    ("w", "SELECT p.w FROM t PIVOT(SUM(v) FOR k IN ('a')) AS p", {"qualify_columns": False}),
    ("a", "SELECT p.a FROM db.t PIVOT(SUM(v) FOR k IN ('a')) AS p", {"qualify_columns": False}),
    (None, "SELECT * FROM t PIVOT(SUM(v) FOR k IN (SELECT 1)) AS p", {}),
    (None, "SELECT * FROM t UNPIVOT(val FOR name IN (v)) AS u WHERE val > 1", {"dialect": "spark"}),
]

ERRORS = ("SqlglotError", "OptimizeError", "SchemaError", "ParseError")


def error(e):
    name = type(e).__name__
    return ("error", name, str(e)) if name in ERRORS else ("error", "other")


def rows_of(root):
    nodes = list(root.walk())
    at = {id(node): i for i, node in enumerate(nodes)}
    rows = [
        (n.name, repr(n.expression), repr(n.source), [at[id(d)] for d in n.downstream], n.source_name,
         n.reference_node_name, n.payload)
        for n in nodes
    ]
    return rows


def html_of(root, dialect):
    ids = [id(node) for node in root.walk()]
    html = str(root.to_html(dialect=dialect))
    for i, node in enumerate(ids):
        html = re.sub(rf"\b{node}\b", f"#{i}", html)
    # known difference: sqlglot's to_html leaves its Tag in the tree, so a node shared with a set
    # operation is tagged twice there; ferrosql writes one tag (tag_sql is not ported)
    return html.replace("<b><b>", "<b>").replace("</b></b>", "</b>").replace("sqlglot-lineage", "lineage")


def dump(found, dialect):
    # every tree before the first to_html, which edits them in sqlglot
    roots = found if isinstance(found, dict) else {None: found}
    rows = {name: rows_of(node) for name, node in roots.items()}
    return rows, {name: html_of(node, dialect) for name, node in roots.items()}


def run(package, column, sql, kwargs):
    module = importlib.import_module(f"{package}.lineage")
    kwargs = dict(kwargs)
    schema = kwargs.pop("schema", SCHEMA)
    dialect = kwargs.get("dialect")
    seen = []

    def on_node(node):
        node.payload["at"] = len(seen)
        seen.append((node.name, len(node.downstream)))

    try:
        found = module.lineage(column, sql, schema, on_node=on_node, **kwargs)
    except Exception as e:  # noqa: BLE001
        return error(e)
    return "ok", dump(found, dialect), seen


class TestLineage(Differences, unittest.TestCase):
    def test_cases(self):
        for column, sql, kwargs in CASES:
            expected, got = (run(package, column, sql, kwargs) for package in PACKAGES)
            if expected[:2] == ("error", "SqlglotError") and got[:2] == ("error", "OptimizeError"):
                # known difference: lineage.rs raises the subclass for some of the base class's errors
                expected = ("error", "OptimizeError", expected[2])
            self.check((column, sql, kwargs), expected, got)

    def test_arguments(self):
        for package_case in ("column", "node", "scope", "no_copy", "html"):
            results = []
            for package in PACKAGES:
                module = importlib.import_module(f"{package}.lineage")
                glot = importlib.import_module(package)
                tree = glot.parse_one("SELECT x.a AS a FROM x")
                if package_case == "column":
                    found = module.lineage(importlib.import_module(f"{package}.expressions").column("a"), tree, SCHEMA)
                elif package_case == "node":
                    found = module.lineage("a", tree, SCHEMA, sources={"x": glot.parse_one("SELECT 1 AS a")})
                elif package_case == "scope":
                    scope = importlib.import_module(f"{package}.optimizer.scope").build_scope(tree)
                    found = module.lineage("a", tree, SCHEMA, scope=scope)
                elif package_case == "no_copy":
                    found = module.lineage("a", tree, SCHEMA, copy=False)
                else:
                    found = module.lineage("a", tree, SCHEMA)
                    html = str(found.to_html(imports=False, options={"height": "1px"}))
                    results.append((re.sub(r"\d{6,}", "#", html).replace("sqlglot-lineage", "lineage"),))
                    continue
                results.append((dump(found, None), tree.sql(), repr(tree)))
            self.check(package_case, results[0], results[1])


if __name__ == "__main__":
    unittest.main()
