"""`ferrosql.lineage`: sqlglot's lineage nodes over the graph the Rust core builds."""

import json
import logging
import sys

exp = _parent.expressions
Node = exp._LineageNode
del exp._LineageNode
logger = logging.getLogger("sqlglot")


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


_schema_mod = sys.modules["ferrosql.schema"]
_Schema = _schema_mod.Schema
_ensure_schema = _schema_mod.ensure_schema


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
    if not isinstance(schema, _Schema) and not (schema is None or type(schema) is dict):
        schema = _ensure_schema(schema, dialect=dialect)
    if column is not None and not isinstance(column, str):
        column = column.sql(dialect=dialect)
    return exp._lineage(
        column,
        scope.expression if scope else sql,
        schema,
        list(sources.items()) if sources else [],
        dialect,
        trim_selects,
        copy,
        bool(scope),
        on_node,
        kwargs,
    )


_module("lineage", lineage, Node=Node, GraphHTML=GraphHTML, logger=logger)
