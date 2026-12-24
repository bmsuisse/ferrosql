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

## Open

- `StarRocksParser._parse_pivot`: column names need `node.sql(dialect)` from inside the parser.
- `SingleStoreParser._parse_vector_expressions`, `SingleStoreGenerator` `CastToStrType` and `Describe`.
- `DorisParser._parse_alter_table_modify` with a comment (needs the raw literal text in node meta).
- `DorisGenerator` comment statements (`comment_sql`, `_comment_value_sql`) and `schemacommentproperty_sql`.
- Partition values given as tuples in Doris; `dayofweek_sql` with `zero_based`.
- `match_against`, `ordered_sql` NULL ordering simulation and `DescribeStmt` belong to the base.

## Known differences (not in the MySQL files)

- `DATE_ADD()` and `DATE_SUB()` report `'this'` missing; sqlglot reports `'expression'`.
- `CREATE DEFINER=`a`@`%``: base `parse_definer` drops the quoting sqlglot keeps (`"a"@"%"`).
- `DATE_SUB(.., INTERVAL .. HOUR)` to Spark does not become `TIMESTAMPADD` (Spark generator).
- A `ClickHouse`/`BigQuery`/`Presto` side of a transpile pair is often still unported.
