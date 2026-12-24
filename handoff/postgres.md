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

## Base methods ported for the priority dialects

`generator/extras.rs` holds most; `ordered_sql` simulation is in `generator/query.rs`.

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `generator.py::ordered_sql` | no `NULLS FIRST/LAST` becomes a `CASE` sort key | `ORDER BY c DESC` -> T-SQL | The window function list is BigQuery's only. |
| `transforms.py::eliminate_join_marks` | `(+)` becomes `LEFT JOIN` | `WHERE a.x = b.x(+)` | Needs `traverse_scope` and `normalize`. |
| `generator.py::select_sql` | `EXCLUDE` wraps in `SELECT * EXCEPT` | `SELECT *, 4 EXCLUDE (a) FROM t` | CTEs move inside the subquery. |
| `generator.py::bytestring_sql`, `convert_sql`, `variance_over` | see `// py:` comments | `e'x'` | `convert_sql` reads T-SQL's style table. |

## Open
- `annotate_types` / `simplify` cases, `_type` left on nodes by BigQuery `UNNEST`.
- `Spark2Generator.struct_sql`, `_rewrite_extremum_sql`, several argument `DISTINCT`,
  `TYPE_LITERAL_PARSERS`, `TimeSlice`, and cases that stop in DuckDB, Snowflake, Doris generators.

## Known differences
- `DIV` with fewer than two arguments raises; `LEVENSHTEIN_LESS_EQUAL()` raises `ValueError`
  for Python's `IndexError`.
- `0x` literals beyond 128 bits, `_date_add_sql` with an exponent literal: `NotPorted`.
- A join mark whose new `FROM` could be several tables takes the first in join order; sqlglot
  takes the first of a set.
- The new base methods are checked by the recorded cases only, not on extra inputs.

## Closing pass (port/close-pg)
| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `generator.py::Generator.datatype_param_bound_limiter` | caps parameters above the class bound | BigQuery `BIGNUMERIC(76, 38)` to DuckDB `DECIMAL(38, 38)` | Compared as `f64`; a fraction just above the bound is not capped. |
| `dialects/duckdb.py`, `doris.py`, `starrocks.py::INT_LITERAL_TYPES` | bounds beyond `i128` | `2**127` is `UNKNOWN` in Doris | `int_of` and `gen_typing.py::clamped` must map alike. |
| `typing/*.py` `returns` data types | parsed in the base dialect | DuckDB `SPLIT` is `ARRAY<VARCHAR>`, not `ARRAY<TEXT>` | `Rule::BaseType`, apart from `Rule::Type`. |

Known difference: the two `test_lineage` cases (`all_columns_shares_nodes_across_outputs`,
`subquery`) expect the CPython set order of `source_columns` in `lineage.py`.

