import asyncio

import ferrosql

queries = ["SELECT TOP 1 a FROM t", "SELECT TOP 2 b FROM u"]
expected = [["SELECT a FROM t LIMIT 1"], ["SELECT b FROM u LIMIT 2"]]

# Batch: all CPUs, GIL released, results in input order
assert ferrosql.transpile_many(queries, read="tsql", write="duckdb") == expected
assert [tree.sql() for tree in ferrosql.parse_many(["SELECT 1", "SELECT 2"])] == ["SELECT 1", "SELECT 2"]
optimized = ferrosql.optimize_many(["SELECT a FROM x"], schema={"x": {"a": "INT"}})
assert [tree.sql() for tree in optimized] == [
    'SELECT "x"."a" AS "a" FROM "x" AS "x"'
]

# return_errors puts the exception in place of the failed item
ok, failed = ferrosql.transpile_many(["SELECT 1", "SELECT ("], return_errors=True)
assert ok == ["SELECT 1"]
assert isinstance(failed, ferrosql.ParseError)

# Cache: dialects and options are fixed, so the SQL text is the key
transpiler = ferrosql.Transpiler("tsql", "duckdb", cache=1000)
assert transpiler.transpile(queries[0]) == expected[0]
assert transpiler.transpile_many(queries) == expected

optimizer = ferrosql.Optimizer(schema={"x": {"a": "INT"}}, cache=1000)
assert optimizer.optimize("SELECT a FROM x") == 'SELECT "x"."a" AS "a" FROM "x" AS "x"'


async def main():
    assert await ferrosql.atranspile(queries[0], read="tsql", write="duckdb") == expected[0]
    assert await ferrosql.atranspile_many(queries, read="tsql", write="duckdb") == expected
    assert (await ferrosql.aparse_one("SELECT 1")).sql() == "SELECT 1"


asyncio.run(main())
