# Hive, Spark2, Spark, Databricks

Files: `parsers/` and `generators/` `{hive,spark2,spark,databricks}.rs`. Rules are in the `// py:`
comments.

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parsers/hive.py::HiveParser._parse_types` | `CHAR`/`VARCHAR` become `TEXT` outside schemas | `CAST(x AS VARCHAR(2))` | Nested types too. |
| `dialect.py::build_formatted_time(default=True)` | `TIME_FORMAT` loses its quotes first | `FROM_UNIXTIME(x)` | `helpers::build_formatted_time` takes the unquoted text. |
| `dialect.py::build_date_delta` | `default_unit` defaults to `DAY` | `DATEDIFF(a, b)` | |
| `generators/hive.py::HiveGenerator.format_time` | Strict dialects parse with non padded `M/d` | `TO_DATE(x, 'yyyy-MM-dd')` | `helpers::time_format` calls the base method, not this one. |

## Base methods that are missing (their owner to port; the dialect side then needs adding)
- Parser: `_parse_distinct_arg_function` (`PERCENTILE`, `PERCENTILE_APPROX`, `REGR_*`),
  `_parse_join_hint`, `_parse_connector_function`, `_parse_string_agg`,
  `_parse_set_item_assignment`, pivot (`_pivot_column_names`, `_parse_pivot_aggregation`).
- Generator: `ignorenulls_sql`, `struct_sql`, `format_sql`, `version_sql`, `optimize_sql`,
  `jsonpath_sql` and `_jsonpathkey_sql` as `Generator` methods, `bracket_offset_expressions`
  (`apply_index_offset`), `arrayinsert_sql`.

## Hooks added to base code
`parse_drop_column`, `parse_generated_as_identity`, `parse_primary_key_part`,
`parse_cluster_property`, `parse_parameter`, `parse_field_def`, `parse_range_rhs`,
`parse_substring`, `build_cast`, `parse_partition_and_order`; `cast_sql_base` is `pub(crate)`.

## Known differences
- `_add_date_sql` with a number that is not a plain integer or decimal raises `NotPorted`.
- `columndef_sql` inside a struct replaces the separator after the base method ran.
- `_parse_key_value_property(optional=True)` is a copy in `parsers/spark2.rs`.
