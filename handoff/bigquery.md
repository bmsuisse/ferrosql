# BigQuery

Files: `parsers/bigquery.rs`, `generators/bigquery.rs` and `generators/bigquery/`. Rules are in the
`// py:` comments.

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parsers/bigquery.py::_parse_column`, `_parse_table_parts` | A quoted name with dots is split and marked `quoted_column` / `quoted_table` | `` `p.d.t`.c `` | `_parse_table_parts(fast=True)` needs the same rewrite (`parse_table_parts_fast` hook). |
| `parsers/bigquery.py::_parse_unnest` | Arrays of structs set `explode_array` | `UNNEST([STRUCT(1 AS a)])` | `annotate_types` also writes `_type` into the tree. |
| `generators/bigquery.py::__init__` | Identifiers also get the string escapes | `` `a\nb` `` | `Generator::identifier_escapes`. |
| `generator.py::ordered_sql` | `NULL_ORDERING_SUPPORTED is False` keeps or drops the clause | `ORDER BY a NULLS LAST` | The `None` simulation is still missing. |

## Hooks added to base code
Parser: `parse_table_parts_fast`, `pivot_column_value_name`, `parse_json_object`; `OPTIONS` of
BigQuery runs `_parse_with_property` in `run_property`. Generator: `in_unnest_op`, the
`quote_json_path_keys` field.

## Open (base code, by cases blocked)
`_implicit_unnests_to_explicit` (100), `_embed_ignore_nulls` before `ORDER` (60), `annotate_types`,
`DECLARE`, `bytestring_sql`, `CAST ... FORMAT`, `dayofweek_sql` (and BigQuery's
`_native_dayofweek_sql`).

## Known differences
- There is no `annotate_types`: `UNNEST` arguments lack the `_type` sqlglot leaves in the tree, and
  an argument whose type needs inference raises `NotPorted`.
- `tools/gen_dialects.py::text` rewrites a backslash followed by `b` or `f` into `\u{8}` / `\u{c}`,
  so `'\f'` is printed as `'\u{c}'` (every dialect with escaped sequences).
- `JSON_QUERY` to Snowflake keeps `$.` in the path.
- A `VECTOR_SEARCH`, `MAKE_INTERVAL` or `JSON_STRIP_NULLS` argument name unknown to the node raises
  `NotPorted`, as does a non keyword `AI.FORECAST` argument.
- `DATE_ADD()` without arguments reports `this` first.
