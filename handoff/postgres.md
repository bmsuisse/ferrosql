# Postgres, Redshift, Materialize, RisingWave

Files: `parsers/` and `generators/` `{postgres,redshift,materialize,risingwave}.rs`. Each function
carries a `// py:` comment.

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parsers/postgres.py::_parse_interval_span` | ISO 8601 text becomes number and unit | `INTERVAL 'PT2.50S'` | `M` is `MONTH` without `T`. |
| `parsers/postgres.py::_build_regexp_replace` | a text last argument is `modifiers` | `REGEXP_REPLACE(a, b, c, 'g')` | `annotate_types` leaves `_type` on the node. |
| `parsers/postgres.py::JSON_OPERATORS` | `->` binds like `\|\|` | `a -> 'x'` | Dispatched by `parse_operator_entry`. |
| `dialect.py::merge_without_target_sql` | target names are dropped in `WHEN` | `MERGE INTO T ...` | `normalize_identifier` rewrites the identifiers in place. |
| `generators/postgres.py::_json_extract_sql` | infix for one non literal segment | `a -> x` | |
| `generators/redshift.py::datatype_sql` | `TEXT` becomes `VARCHAR(MAX)` | | |

## Hooks added
`parse_unique`, `parse_primary_key`, `parse_interval_span`, `parse_operator_entry`, `build_extract`,
`parse_convert`, `parse_function_parameter`, `parse_hex_string`, `parse_table_hints`,
`parse_user_defined_type` (now takes the identifier), generator `with_properties`.
`parse_unique` and `parse_convert` have the same signature as on `port/tsql`: keep one line each.

Small base fixes: `explodinggenerateseries_sql` added; `arrow_json_extract_sql` wraps
`WRAPPED_JSON_PATH_EXPRESSIONS`; `JSONPath` parts use the dialect's `TRANSFORMS`.

## Open (needs base code that is missing)
- `PROPERTY_PARSERS["SET"]` (`_parse_set`), the `END` statement (`_parse_commit_or_rollback`, on
  `port/tsql`; add `(Table::Statement, END)` to `parsers/postgres.rs` after the merge).
- `bytestring_sql` of the base generator (Postgres text byte strings).
- `strtotime_sql` of the base generator, `_implicit_unnests_to_explicit` (Redshift), `GRANT`,
  `REVOKE`, `COMMENT`, `BEGIN`, `TRUNCATE`.
- `annotate_types` and `simplify` cases (`ROUND(f(x), 2)`, `REGEXP_REPLACE(.., NULL + 1)`).

## Known differences
- `DIV` with fewer than two arguments raises; `LEVENSHTEIN_LESS_EQUAL()` raises `ValueError`
  for Python's `IndexError`.
- `0x` literals beyond 128 bits, `_date_add_sql` with an exponent literal: `NotPorted`.
