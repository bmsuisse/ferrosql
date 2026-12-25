import ferrosql

sql = """
INSERT INTO mart.totals
SELECT i.sku, sum(s.qty) AS qty
FROM shop.items i JOIN shop.sales s ON i.sku = s.sku
WHERE s.region = 'north' AND EXISTS (SELECT 1 FROM shop.open o WHERE o.sku = i.sku)
GROUP BY i.sku
"""
[facts] = ferrosql.query_facts(sql, dialect="databricks")

assert facts["kind"] == "insert"
assert facts["writes"] == [(None, "mart", "totals")]
# `open` only filters, and is read all the same
assert [name for _, _, name in facts["reads"]] == ["items", "open", "sales"]
assert [(c["name"], [name for _, _, name in c["reads"]]) for c in facts["columns"]] == [
    ("sku", ["items"]),
    ("qty", ["sales"]),
]
for predicate in facts["predicates"]:
    print(predicate["clause"], predicate["sql"], [c["sources"] for c in predicate["columns"]])
assert not any("north" in predicate["sql"] for predicate in facts["predicates"])

# Do not allow or deny on the tables alone unless the facts are complete
[facts] = ferrosql.query_facts("SELECT load_rows(a) FROM t", dialect="databricks")
assert not facts["complete"]
assert facts["incomplete"] == ["unknown function: load_rows"]
