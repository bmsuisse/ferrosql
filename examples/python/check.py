import ferrosql

# A table's columns as a list or a dict of types; None where they are not known.
schema = {
    "shop.items": {"sku": "STRING", "price": "DECIMAL"},
    "shop.sales": ["sku", "qty"],
    "shop.events": None,
}

sql = "SELECT items.sku, price, added FROM shop.items JOIN shop.sales ON items.sku = sales.sku, shop.events"
found = ferrosql.check(sql, schema, dialect="databricks")
for d in found:
    print(d.kind, repr(sql.encode()[d.start : d.end].decode()), d.message, d.suggestions)

assert [d.kind for d in found] == []

found = ferrosql.check("SELECT sku, prise FROM shop.items JOIN shop.sales USING (sku)", schema, "duckdb")
assert [(d.kind, d.suggestions) for d in found] == [("unknown_column", ["price"])]

kinds = [d.kind for d in ferrosql.check("SELECT sku FROM shop.items, shop.sale", schema, "duckdb")]
assert kinds == ["unknown_table"]

# `incomplete` tables may have columns beyond those listed
assert not ferrosql.check("SELECT added FROM shop.sales", schema, "duckdb", incomplete=["shop.sales"])
