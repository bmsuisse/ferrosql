import ferrosql

# Needs Python 3.14+ for the t-string.
name = "x' OR '1'='1"
query = ferrosql.sql(
    t"SELECT * FROM {'sales.customers':table} WHERE name = {name} AND id IN {[1, 2, 3]}",
    dialect="databricks",
)
# Always generate for the database that runs it: that dialect's escaping applies.
written = query.sql("databricks")
assert written == (
    "SELECT * FROM `sales`.`customers` WHERE name = 'x\\' OR \\'1\\'=\\'1' AND id IN (1, 2, 3)"
)
print(written)
