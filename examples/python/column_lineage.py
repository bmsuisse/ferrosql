from ferrosql.lineage import lineage

node = lineage(
    "total",
    "WITH c AS (SELECT amount + tax AS gross FROM orders) SELECT SUM(gross) AS total FROM c",
    schema={"orders": {"amount": "INT", "tax": "INT"}},
)

# The output column first, then what it is computed from
assert [step.name for step in node.walk()] == ["total", "c.gross", "orders.amount", "orders.tax"]

for step in node.walk():
    print(f"{step.name:15} {step.expression.sql()}")
