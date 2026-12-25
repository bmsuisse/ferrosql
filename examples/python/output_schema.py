import ferrosql

schema = {"shop.sales": {"sku": "string", "qty": "int", "note": None}}

sql = "SELECT sku, sum(qty) AS qty, max(note) AS note FROM shop.sales GROUP BY sku"
found = ferrosql.output_schema(sql, schema, dialect="databricks")
# `note` has no type in the schema, so it has none here
assert found["columns"] == [("sku", "STRING"), ("qty", "BIGINT"), ("note", None)]
assert found["complete"]

# `*` stands where the columns of an unknown table would be
found = ferrosql.output_schema("SELECT *, 1 AS n FROM other", schema, dialect="duckdb")
assert found == {"columns": [("*", None), ("n", "INT")], "complete": False}
