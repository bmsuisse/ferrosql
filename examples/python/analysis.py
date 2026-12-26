import ferrosql

tables = {"sales.orders": {"id": "bigint", "amount": "double"}, "sales.lines": ["order_id", "sku"]}
schema = ferrosql.AnalysisSchema(tables, "databricks")  # load once

found = schema.partial_lineage("WITH c AS (SELECT id AS k FROM sales.orders) SELECT k, nope FROM c")
assert [str(s) for s in found.columns[0].sources] == ["sales.orders.id"]
assert found.columns[1].unresolved[0].kind == "unknown_column"

blocks = schema.query_blocks(
    "SELECT o.id, count(*) FROM sales.orders o LEFT JOIN sales.lines l ON o.id = l.order_id GROUP BY 1"
)
join = blocks.blocks[0].joins[0]
assert join.kind == "left"
assert join.on[0].expression.render_physical(lambda c: f"{c.table}.{c.column}") == "orders.id = lines.order_id"

written = schema.join_lineage(["CREATE TABLE t AS SELECT id + 1 AS n FROM sales.orders"])
assert str(written[0].sources[0]) == "sales.orders.id"

# All cores, without the GIL: one result or exception per query
results = schema.partial_lineage_many(["SELECT id FROM sales.orders", "SELECT ("], return_errors=True)
assert isinstance(results[1], ferrosql.ParseError)
