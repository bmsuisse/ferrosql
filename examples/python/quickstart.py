import ferrosql

sql = ferrosql.transpile("SELECT TOP 5 name FROM users", read="tsql", write="postgres")
assert sql == ["SELECT name FROM users LIMIT 5"]

tree = ferrosql.parse_one("SELECT IFNULL(a, 0) FROM t", read="mysql")
assert tree.sql("postgres") == "SELECT COALESCE(a, 0) FROM t"
print(sql[0])
