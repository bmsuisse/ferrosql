from ferrosql import exp, transpile
from ferrosql.dialects.duckdb import DuckDB


class MyDuckDB(DuckDB):
    class Generator(DuckDB.Generator):
        TRANSFORMS = {
            **DuckDB.Generator.TRANSFORMS,
            exp.ApproxDistinct: lambda self, e: self.func("MY_DISTINCT", e.this),
        }


# Pass the class itself, not its name
assert transpile("SELECT APPROX_DISTINCT(b) FROM t", read="duckdb", write=MyDuckDB) == [
    "SELECT MY_DISTINCT(b) FROM t"
]
