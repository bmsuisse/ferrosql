"""What plain `import ferrosql` makes reachable, as `import sqlglot` does."""

import subprocess
import sys
import textwrap

# A fresh interpreter: an earlier `import ferrosql.x` or `from ferrosql import x` would hide a missing name.
SCRIPT = """
import ferrosql

top = '''Dialect Dialects ErrorLevel Expr Generator MappingSchema ParseError Parser Schema Token TokenError TokenType
Tokenizer UnsupportedError alias and_ case cast column condition delete except_ exp find_tables from_ func insert
intersect logger maybe_parse merge not_ or_ parse parse_one select subquery table to_column to_identifier to_table
tokenize transpile union __version__'''.split()
modules = '''dialects dialects.dialect errors expressions expressions.core expressions.query expressions.json
dialects.databricks generator helper jsonpath optimizer optimizer.annotate_types optimizer.qualify_columns
optimizer.scope parser parsers parsers.base schema serde time tokens trie'''.split()
for path in top + modules:
    value = ferrosql
    for part in path.split("."):
        value = getattr(value, part)
assert not set(top) - set(ferrosql.__all__), set(top) - set(ferrosql.__all__)

assert ferrosql.exp is ferrosql.expressions is ferrosql.expressions.core
assert ferrosql.exp.array(1).sql() == "ARRAY(1)"  # the builder, not the submodule of that name
assert ferrosql.select("a").from_("t").sql() == "SELECT a FROM t"
assert ferrosql.table("t", db="d").sql() == ferrosql.alias("d.t", None).sql() == "d.t"
assert [t.text for t in ferrosql.tokenize("SELECT 1")] == ["SELECT", "1"]
one, two = ferrosql.parse_one("a + b"), ferrosql.parse_one("a + c")
assert ferrosql.diff(one, two) == ferrosql.diff.diff(one, two)
assert ferrosql.parser.Parser is ferrosql.Parser and ferrosql.schema.exp is ferrosql.exp
assert ferrosql.dialects.dialect.Tokenizer is ferrosql.Tokenizer and ferrosql.time.in_trie is ferrosql.trie.in_trie
assert ferrosql.parser.logger is ferrosql.generator.logger is ferrosql.logger

import ferrosql.exp, ferrosql.expressions.builders, ferrosql.parser, ferrosql.generator, ferrosql.time
import ferrosql.dialects.dialect, ferrosql.dialects.databricks
import ferrosql.optimizer.annotate_types, ferrosql.optimizer.qualify_columns
from ferrosql.dialects.databricks import Databricks
assert Databricks is ferrosql.dialects.Databricks is ferrosql.dialects.databricks.Databricks
from ferrosql.diff import Insert, diff
"""


def test_plain_import():
    run = subprocess.run([sys.executable, "-c", textwrap.dedent(SCRIPT)], capture_output=True, text=True)
    assert run.returncode == 0, run.stderr
