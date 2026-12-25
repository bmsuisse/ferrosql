import ferrosql
from ferrosql.dialects.duckdb import DuckDB
from ferrosql.tokens import Tokenizer

# The import name is ferrosql; `import ferrosql` replaces `import sqlglot`
assert ferrosql.parse_one("SELECT 1").sql() == "SELECT 1"


# Overriding the tokenizer of a dialect is not ported
class MyTokenizer(DuckDB):
    class Tokenizer(Tokenizer):
        pass


try:
    ferrosql.transpile("SELECT 1", read=MyTokenizer)
except Exception as error:
    print(type(error).__name__, error)
else:
    raise AssertionError("no error")


# A custom dialect is not found by its name
try:
    ferrosql.transpile("SELECT 1", write="mytokenizer")
except ValueError as error:
    assert "Unknown dialect" in str(error)
else:
    raise AssertionError("no error")
