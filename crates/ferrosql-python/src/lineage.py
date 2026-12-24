"""`ferrosql.lineage`: sqlglot's lineage nodes over the graph the Rust core builds."""

import json
import logging
import sys
from dataclasses import dataclass, field

exp = _parent.expressions
logger = logging.getLogger("sqlglot")


@dataclass(frozen=True)
class Node:
    name: str
    expression: exp.Expr
    source: exp.Expr
    downstream: list = field(default_factory=list)
    source_name: str = ""
    reference_node_name: str = ""
    # Caller-injected per-node data, populated via the `on_node` hook on lineage()
    payload: dict = field(default_factory=dict)

    # py: lineage.py::Node.walk
    def walk(self):
        visited = set()
        queue = [self]
        while queue:
            node = queue.pop()
            if id(node) in visited:
                continue
            visited.add(id(node))
            yield node
            queue.extend(reversed(node.downstream))

    # py: lineage.py::Node.to_html
    def to_html(self, dialect=None, **opts):
        nodes = {}
        edges = []
        for node in self.walk():
            label, title, group = exp._lineage_html_node(node.name, node.expression, node.source, dialect)
            nodes[id(node)] = {"id": id(node), "label": label, "title": title, "group": group}
            edges.extend({"from": id(node), "to": id(d)} for d in node.downstream)
        return GraphHTML(nodes, edges, **opts)


class GraphHTML:
    """Node to HTML generator using vis.js.

    https://visjs.github.io/vis-network/docs/network/
    """

    def __init__(self, nodes, edges, imports=True, options=None):
        self.imports = imports
        self.options = {
            "height": "500px",
            "width": "100%",
            "layout": {"hierarchical": {"enabled": True, "nodeSpacing": 200, "sortMethod": "directed"}},
            "interaction": {"dragNodes": False, "selectable": False},
            "physics": {"enabled": False},
            "edges": {"arrows": "to"},
            "nodes": {"font": "20px monaco", "shape": "box", "widthConstraint": {"maximum": 300}},
            **(options or {}),
        }
        self.nodes = nodes
        self.edges = edges

    def __str__(self):
        return exp._graph_html(
            json.dumps(list(self.nodes.values())),
            json.dumps(self.edges),
            json.dumps(self.options),
            bool(self.imports),
        )

    def _repr_html_(self):
        return self.__str__()


# py: lineage.py::lineage
def lineage(
    column,
    sql,
    schema,
    sources=None,
    dialect=None,
    scope=None,
    trim_selects=True,
    copy=True,
    on_node=None,
    **kwargs,
):
    schema = sys.modules["ferrosql.schema"].ensure_schema(schema, dialect=dialect)
    if column is not None and not isinstance(column, str):
        column = column.sql(dialect=dialect)
    rows, roots, finished = exp._lineage(
        column,
        scope.expression if scope else sql,
        schema,
        list((sources or {}).items()),
        dialect,
        trim_selects,
        copy,
        bool(scope),
        kwargs,
    )
    nodes = [
        Node(name, expression, source, [], source_name, reference_node_name)
        for name, expression, source, _, source_name, reference_node_name in rows
    ]
    for node, row in zip(nodes, rows):
        node.downstream.extend(nodes[i] for i in row[3])
    if on_node:
        for i in finished:
            on_node(nodes[i])
    if column is not None:
        return nodes[roots[0][1]]
    return {name: nodes[i] for name, i in roots}


_module("lineage", lineage, Node=Node, GraphHTML=GraphHTML, logger=logger)
