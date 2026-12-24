# BigQuery

Files: `parsers/bigquery.rs`, `generators/bigquery.rs` and `generators/bigquery/`. Rules are in the
`// py:` comments.

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parsers/bigquery.py::_parse_column`, `_parse_table_parts` | A quoted name with dots is split and marked `quoted_column` / `quoted_table` | `` `p.d.t`.c `` | `_parse_table_parts(fast=True)` needs the same rewrite (`parse_table_parts_fast` hook). |
| `parsers/bigquery.py::_parse_unnest` | Arrays of structs set `explode_array` | `UNNEST([STRUCT(1 AS a)])` | `annotate_types` also writes `_type` into the tree. |
| `generators/bigquery.py::__init__` | Identifiers also get the string escapes | `` `a\nb` `` | `Generator::identifier_escapes`. |
| `generator.py::ordered_sql` | `NULL_ORDERING_SUPPORTED is False` keeps or drops the clause | `ORDER BY a NULLS LAST` | The `None` simulation is still missing. |
| `generator.py::div_sql` | Operand tests use the node from before `nullif_zero_divisor`; the output uses the new divisor | SQLite `a / b` to BigQuery gives `DIV(a, NULLIF(b, 0))` | `generator/expr.rs`. |
| `parser.py::_parse_cast` | A temporal `CAST ... FORMAT` becomes `StrToDate` / `StrToTime` | `CAST(x AS DATE FORMAT 'YYYY')` | `cast_with_format`; an empty format is the string `None`. |
| `parsers/bigquery.py::_parse_generate`, `_parse_export_data` | An absent `params_struct`, `connection` or `this` is `False`, not missing | `AI.GENERATE_BOOL(MODEL m, 'x')` | Visible in trees only. |

## Hooks added to base code
Parser: `parse_table_parts_fast`, `pivot_column_value_name`, `parse_json_object`; `OPTIONS` of
BigQuery runs `_parse_with_property` in `run_property`. Generator: `in_unnest_op`, the
`quote_json_path_keys` field, `native_dayofweek_sql`.

Base methods for ML and table functions live in `generator/ml.rs`; byte strings and day of week
are in `generator/extras.rs`.

## Open
3791 of 4021 BigQuery cases pass after the merge with `main` at `be2a165`. The remaining failures
have not been sorted again since that merge.

## Known differences
- A `VECTOR_SEARCH`, `MAKE_INTERVAL` or `JSON_STRIP_NULLS` argument name unknown to the node raises
  `NotPorted`; sqlglot sets it on the node and drops it from the SQL.
- `DATE_ADD()` and its siblings without arguments report `this` first; sqlglot reports `expression`
  first (set order, hash seed 0).
