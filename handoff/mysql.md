# MySQL, Doris, StarRocks, SingleStore

Parsers and generators: `parsers/{mysql,doris,starrocks,singlestore}.rs`, `generators/` likewise.
Each function carries its `// py:` comment.

## Rules worth knowing

- `dialects/dialect.py::build_json_extract_path` does `del args[2:]`, so the arity check never sees the
  path arguments. `BSON_EXTRACT_BSON(a, 'b', 2)` parses. Rust mirrors it in `parsers/tsql.rs::builder_arg_count`.
- A class method listed in `dialects/data.rs` for a node kind must be in `method(kind)`, even if it is also
  a hook slot (`DorisGenerator.join_sql` for `Join`), or the call fails with `NotPorted`.
- `generators/mysql.py::MySQLGenerator.cast_sql` rewrites `to.this` to a string (`CHAR`, `SIGNED`);
  Doris and StarRocks have an empty `CAST_MAPPING`. Example: `CAST(x AS INT)` gives `CAST(x AS SIGNED)`.
- `VARCHAR_REQUIRES_SIZE`, `CAST_MAPPING`, `TIMESTAMP_FUNC_TYPES` and unsigned types are not in `data.rs`;
  `generators/mysql.rs` tests the class lineage.
- `generators/singlestore.py`: `DECIMAL32(..)` takes the first character of the joined sizes (kept bug);
  `Repeat` puts the generated `LENGTH(..)` into the tree as a string.
- `UNICODE_SUBSTITUTE` is an attribute, not a method, so nothing fails if it is missed:
  `U&'d\0061'` must give `'da'` for SingleStore.
- `parsers/mysql.py::_parse_charset_name` keeps quoting only for names that need it.

## Shared changes

- New hook slots: `parse_column_constraint`, `parse_primary_key` (same as Postgres), `parse_foreign_key`,
  `parse_alter_table_rename`, `parse_alter_drop_action`, `parse_partitioned_by`, `parse_refresh`,
  `parse_charset_name`, generator `locate_properties`, `refresh_options`.
- Base methods added: `SET`/`SetItem` parsing and generation, `REFRESH`, build/refresh-trigger/rollup/
  key properties, dynamic range partitions. `table_sql_sep` and `columndef_sql_sep` take Python's `sep`.

## Third pass

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parsers/starrocks.py::StarRocksParser._parse_pivot` | columns are `value_agg`; unaliased multiple aggregates give none | `PIVOT (SUM(a) AS s FOR k IN ('x'))` | names come from `node.sql(dialect, comments=False)`. |
| `parsers/doris.py::DorisParser._parse_alter_table_modify` | raw comment text kept in `meta["doris_modify_comment"]` | `MODIFY COMMENT 'a\'b'` | used only while the literal is unchanged. |
| `expressions/core.py::Expr.error_messages` | missing keys come in CPython set order (`PYTHONHASHSEED=0`) | `DATE_ADD()` reports `expression` | checked equal for all 1091 classes. |
| `generators/hive.py::HiveGenerator.datesub_sql` | calls `self.dateadd_sql` | Spark `TIMESTAMPADD(HOUR, -n, ts)` | use `class_method_sql(Kind::DateAdd)`. |
| `generator.py::Generator.expressions` | `prefix` goes before every item | `WITH SYNC MODE WITH 5 BUCKETS` | |

## Open

- `TYPE_LITERAL_PARSERS` (`TIMESTAMP '..'`) and `match_sql`: `port/small3` has them.
- `ExasolGenerator.show_sql` (`SHOW ..` to Exasol).
- Cases that record warnings or logs do not pass: the port has no logging.

## Known differences (not in the MySQL files)

- A `ClickHouse`/`BigQuery` side of a transpile pair may still be unported.
