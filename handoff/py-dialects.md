# py-dialects: dialect classes, subclassing, tokens in the Python package

## Rules (sqlglot file::function)
- `dialects/dialect.py::_Dialect.__new__`: a body's `Parser`/`Generator` becomes `parser_class`/
  `generator_class`, and tests patch those (`Snowflake.parser_class = X`). Pitfall: `_overrides`
  must read `*_class`, not `.Parser`.
- `dialects/dialect.py::Dialect.get_or_raise`: a name stands for its class, so what users put into
  `SnowflakeParser.FUNCTIONS` applies to `dialect="snowflake"` too (`overrides::attach`).
- Built in parsers and generators keep empty `FUNCTIONS`/`TRANSFORMS`: only user entries. The core
  has sqlglot's own. Example: `{**SnowflakeParser.FUNCTIONS, "DOUBLE_IT": f}`.
- Class attributes read by name come from `ferrosql_core::dialects::class_attribute`. Add an arm
  there for another one; never copy a table into Python.

## Known differences from sqlglot
- `FUNCTIONS` and `TRANSFORMS` hold only user entries: reading a built in one raises `KeyError`.
- A `Parser` that derives from another dialect's (`class Parser(SnowflakeParser)` in a plain
  `Dialect`) parses as its own dialect plus the user's functions.
- Overriding a data attribute (`DATE_PART_MAPPING`, `NORMALIZATION_STRATEGY`) in a subclass is
  ignored.
- A user dialect cannot be named by string (`dialect="mydialect"`), and has no settings.
- `Tokenizer.tokenize` is not called by parsing, so patching it has no effect
  (`test_athena` counts the calls).

## Open, outside these files
- Core generators and parsers that raise `NotPorted`: the largest group of failing dialect tests.
- `optimizer`, `lineage` bindings and `schema=` on parsing (owners A, D, lead).
- `Expression.parts` is a method, sqlglot's is a property (owner C).
