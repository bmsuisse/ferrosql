from ferrosql import OptimizeError, parse_one
from ferrosql.optimizer import optimize

# Tables, their columns and types
schema = {"x": {"a": "INT", "b": "INT"}, "y": {"a": "INT", "c": "TEXT"}}

tree = parse_one("SELECT * FROM (SELECT * FROM x) AS s JOIN y USING (a) WHERE 1 = 1 AND b > 1 + 1")
optimized = optimize(tree, schema=schema)

assert optimized.sql() == (
    'SELECT COALESCE("x"."a", "y"."a") AS "a", "x"."b" AS "b", "y"."c" AS "c" '
    'FROM "x" AS "x" JOIN "y" AS "y" ON "x"."a" = "y"."a" WHERE "x"."b" > 2'
)

try:
    optimize(parse_one("SELECT nope FROM x"), schema=schema)
except OptimizeError as error:
    assert "nope" in str(error)
else:
    raise AssertionError("no error")
