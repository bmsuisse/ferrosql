import ferrosql
from ferrosql.dialects.duckdb import DuckDB

# The import name is ferrosql; `import ferrosql` replaces `import sqlglot`
assert ferrosql.parse_one("SELECT 1").sql() == "SELECT 1"


# A Tokenizer override that would change how the generator quotes or escapes is not ported
class MyTokenizer(DuckDB):
    class Tokenizer(DuckDB.Tokenizer):
        QUOTES = ["|"]


try:
    ferrosql.transpile("SELECT 1", read=MyTokenizer)
except NotImplementedError as error:
    assert "Tokenizer.QUOTES" in str(error)
else:
    raise AssertionError("no error")


# A custom dialect is not found by its name
try:
    ferrosql.transpile("SELECT 1", write="mytokenizer")
except ValueError as error:
    assert "Unknown dialect" in str(error)
else:
    raise AssertionError("no error")
