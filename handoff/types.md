# Scope, schema and type annotation

In `crates/ferrosql-core/src/optimizer/`: `scope.rs`, `schema.rs`, `annotate_types.rs`,
`normalize_identifiers.rs`, `typing/`.

## Rules

- `optimizer/scope.py::Scope`: scopes live in a `Scopes` arena and name each other by `ScopeId`;
  the tree is an argument, so it can be rewritten while scopes are held. `traverse_scope` returns
  children first, root last. Call `clear_cache` after a rewrite, as Python does.
- `schema.py::MappingSchema`: the schema owns the arena of its types (`types`); copy a looked up
  node with `copy_from`. Example: `get_column_type(ast, table, column)` returns `None` for UNKNOWN.
  Pitfall: `depth` is `dict_depth - 1`, taken from the first entry only.
- `typing/*.py::EXPRESSION_METADATA`: `tools/gen_typing.py` writes `typing/data.rs`. A new lambda
  upstream makes the generator fail with its name; a new named function is a missing `rules::` item.
  `PYTHONHASHSEED=0 python3 tools/gen_typing.py SQLGLOT_CHECKOUT && cargo fmt`.
- `annotate_types.py::_maybe_coerce`: parameterized and non member types win as they are.
- `generator.py::Generator._with_inferred_type`: use `annotate_types::inferred_type`. It leaves
  `_type` on the tree, which is observable.
- Integer literals beyond `i128` saturate at `i128::MIN` or `i128::MAX`; `int_of` keeps those two
  values for them and the generated bounds are clamped to match.

## Open

- `qualify_tables`, `qualify_columns` with `resolver.py`, `isolate_table_selects`, `qualify`, and
  their `check_file` cases. `normalize_identifiers` is ported but no scorer op calls it.
- The `schema` op (recorded `MappingSchema` method calls) is not wired in the scorer.
- `annotate_types` cases still failing stop mostly in parser stubs other areas own
  (`ClickHouseParser._parse_types`, `Parser.TYPE_CONVERTERS`).
- `parser.py` line 2522 (`annotate_types(qualified, schema=schema)`) is not wired.

## Known differences from sqlglot

- `annotate_types` takes no `expression_metadata` or `coerces_to` argument, and Python subclasses
  cannot change either.
- `NormalizationStrategy.CASE_INSENSITIVE_UPPERCASE` does not exist in the port yet.
- No warning is logged for a badly formed binary expression.
- `Schema` is one struct; a user's own `Schema` subclass is not supported.
- `add_table` takes a parsed table node and an ordered column list, not `str` or `dict` mappings.
- `MappingSchema.find` without a match through `raise_on_missing` names the ambiguity only.
