# Hive, Spark2, Spark, Databricks

Files: `parsers/` and `generators/` `{hive,spark2,spark,databricks}.rs`. Rules are in the `// py:`
comments.

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parsers/hive.py::HiveParser._parse_types` | `CHAR`/`VARCHAR` become `TEXT` outside schemas | `CAST(x AS VARCHAR(2))` | Nested types too. |
| `dialect.py::build_formatted_time(default=True)` | `TIME_FORMAT` loses its quotes first | `FROM_UNIXTIME(x)` | `helpers::build_formatted_time` takes the unquoted text. |
| `dialect.py::build_date_delta` | `default_unit` defaults to `DAY` | `DATEDIFF(a, b)` | |
| `generators/hive.py::HiveGenerator.format_time` | Strict dialects parse with non padded `M/d` | `TO_DATE(x, 'yyyy-MM-dd')` | `helpers::time_format` calls the base method, not this one. |

## Base methods added for this family
- Parser: `_parse_distinct_arg_function` (`parsers/hive.rs`), `_parse_join_hint` and
  `_parse_connector_function` (`parsers/spark2.rs`), `_parse_cluster` as a query modifier,
  `PARTITION BY ... EXCLUDING`, `dialect.py::pivot_column_names` (`dialects/helpers.rs`; the DuckDB
  parser still has its own inline copy).
- Generator (`generator/hive_base.rs`): `optimize_sql`, `multitableinserts_sql`,
  `querytransform_sql`, `arrayinsert_sql`, `unixseconds_sql`, `dayofweek_sql`; in `expr.rs`,
  `EXISTS` with a lambda and `DISTINCT` with several arguments.

## Open
- `SparkParser.EXTRACT_FUNCTIONS` (`DAYOFWEEK`, `DOW`).
- Hive `_jsonpathkey_sql` (wildcard is unsupported): needs a hook in `generator/jsonpath.rs`.
- Base `convert_sql`, `toarray_sql`, `unixdate_sql`, `format_time`, `_add_arrayagg_null_filter`.

## Hooks added to base code
`parse_drop_column`, `parse_generated_as_identity`, `parse_primary_key_part`,
`parse_cluster_property`, `parse_parameter`, `parse_field_def`, `parse_range_rhs`,
`parse_substring`, `build_cast`, `parse_partition_and_order`; `parse_pivot_aggregation`, `pivot_column_names`; `cast_sql_base` is `pub(crate)`.

## Known differences
- `_add_date_sql` with a number that is not a plain integer or decimal raises `NotPorted`.
- `columndef_sql` inside a struct replaces the separator after the base method ran.
- `_parse_key_value_property(optional=True)` is a copy in `parsers/spark2.rs`.
