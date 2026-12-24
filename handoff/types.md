# Scope, schema, type annotation and qualify

In `crates/ferrosql-core/src/optimizer/`: `scope.rs`, `schema.rs`, `annotate_types.rs`,
`normalize_identifiers.rs`, `typing/`, `resolver.rs`, `qualify_tables.rs`, `qualify_columns.rs`,
`isolate_table_selects.rs`, `qualify.rs`.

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

- `optimizer/qualify.py::qualify`: normalize_identifiers, qualify_tables, isolate (off by default),
  qualify_columns, quote_identifiers, validate. Example: `SELECT col FROM tbl` gives
  `SELECT "tbl"."col" AS "col" FROM "tbl" AS "tbl"`. Pitfall: `check_file` passes `identify=False`.
- `resolver.py::Resolver`: it holds only its scope; tree, schema and scopes come in a `Context`.
  Outer resolvers are moved out with `mem::take` while the chain is walked.
- `qualify_columns.py`: dialect methods (`column_alias_precedence`, `pseudocolumn_in_scope`,
  `generate_values_aliases`) are matches on the dialect name beside their caller.
- `scope.py::Scope.columns`: the `rename` test is on the parent's `arg_key`.
- `schema.py::MappingSchema.add_table`: the mismatch message is written in the schema's own dialect,
  also when the call names another.

## Open

- `check_file` `qualify_then_canonicalize` (77) needs `canonicalize_internal_names.py`.
- Remaining qualify cases stop in the generator or parser of a dialect: `ROWS FROM`, BROADCAST
  hint, `Pseudocolumn`, DuckDB `ignorenulls`, `unnest`, `Lateral`; Snowflake `CONNECT BY PRIOR`.
- `annotate_types` cases still failing stop mostly in parser stubs other areas own
  (`ClickHouseParser._parse_types`, `Parser.TYPE_CONVERTERS`).
- `parser.py` line 2522 (`annotate_types(qualified, schema=schema)`) is not wired.

## Known differences from sqlglot

- `annotate_types` takes no `expression_metadata` or `coerces_to` argument, and Python subclasses
  cannot change either.
- `NormalizationStrategy.CASE_INSENSITIVE_UPPERCASE` does not exist in the port yet.
- No warning is logged for a badly formed binary expression.
- `Schema` is one struct; a user's own `Schema` subclass is not supported.
- `add_table` takes a parsed table node and an ordered column list; `parse_table` and
  `column_mapping` turn strings into them.
- `qualify` takes the schema as a `MappingSchema`, never a dict or `None`; `MappingSchema::empty`
  and `from_mapping` make one.
- `qualify_tables` takes `db` and `catalog` as strings only.
- The `ilike` star filter is matched by hand instead of with `re`.
- Snowflake, Oracle, DuckDB and ClickHouse hooks are chosen by dialect name, so a user's own
  subclass of a dialect cannot override them.
