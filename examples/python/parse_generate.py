import ferrosql
from ferrosql import ParseError, parse, parse_one

# parse returns one tree per statement
trees = parse("SELECT 1; SELECT 2")
assert [tree.sql() for tree in trees] == ["SELECT 1", "SELECT 2"]

tree = parse_one("SELECT a, b FROM t WHERE a > 1", read="duckdb")
assert tree.sql("duckdb", pretty=True) == "SELECT\n  a,\n  b\nFROM t\nWHERE\n  a > 1"
assert tree.sql("tsql", identify=True) == "SELECT [a], [b] FROM [t] WHERE [a] > 1"

# A syntax error raises ParseError, with the position in `errors`
try:
    parse_one("SELECT (1")
except ParseError as error:
    assert (error.errors[0]["line"], error.errors[0]["col"]) == (1, 9)
else:
    raise AssertionError("no error")

# Build a query without SQL text
query = ferrosql.select("a", "COUNT(*) AS n").from_("t").group_by("a").order_by("n DESC")
assert query.sql() == "SELECT a, COUNT(*) AS n FROM t GROUP BY a ORDER BY n DESC"
