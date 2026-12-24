# T-SQL and Fabric

Files: `parsers/` and `generators/` `{tsql,fabric}.rs`. Rules are in the `// py:` comments.

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parsers/tsql.py::TSQLParser._parse_table_parts` | A leading `#`/`##` moves to `temporary`/`global_` | `SELECT * FROM [#t]` | The fast table path runs it too (`parse_table_parts_fast` slot). |
| `parsers/tsql.py::_build_hashbytes` | `MD5`/`SHA1` pop the algorithm before the argument count is checked | `HASHBYTES('MD5', x)` | `builder_arg_count`, called from `parser/functions.rs`. |
| `generators/tsql.py::qualify_derived_table_outputs` | Projections of CTEs and subqueries get aliases | `WITH t AS (SELECT a FROM x) ...` | `qualify_outputs` here covers only what this caller needs. |
| `generators/tsql.py::TSQLGenerator.set_operations` | A limit, or a non projected order key, wraps in `_l_0` | `a UNION b ORDER BY 1 LIMIT 1` | |
| `generators/tsql.py::TSQLGenerator.create_sql` | CTAS becomes `SELECT ... INTO`; `IF NOT EXISTS` becomes `EXEC` | `CREATE TABLE a AS SELECT 1` | |

## Base code touched
- New slots: `parse_alter_table_alter`, `parse_alter_table_set`, `parse_unique`, `parse_returns`,
  `parse_transaction`, `parse_commit_or_rollback`, `parse_convert`, `parse_partition`,
  `parse_into_clause`, `parse_table_parts_fast`; generator `set_operations`, `options_modifier`,
  `createable_sql`, `scope_resolution`; `chr_sql_named`.
- Ported base: `_parse_transaction`, `_parse_commit_or_rollback`, `withtablehint_sql`,
  `xmlkeyvalueoption_sql`, `block_sql`.
- Fixed base: `_parse_block` skips the leading `BEGIN`; list values such as `options` move to a set
  operation; `timestrtotime_sql` casts with the dialect's type mapping.

## Open
- `FOR JSON/XML` parses through `_parse_comprehension`, which now returns `None` and retreats.
- Cases left: Snowflake, DuckDB, Spark generators, `annotate_types`, `simplify`, `partitionrange_sql`.
- `parsers/tsql.py::_parse_next_value_for` is ported for T-SQL only; Oracle needs it too.
- The base `setitem_sql` body sits in `generators/tsql.rs`, because the base method is not ported.

## Known differences
- `PARSENAME` / `SPLIT_PART` with a part index that is not an integer raises `NotPorted`.
- `TRUNC` builders of Oracle, Snowflake, Teradata and Exasol leave no `_type` (tree mismatches).
- `CREATE ... IF NOT EXISTS` for a table without a table node raises `NotPorted`.
- Not yet compared with Python beyond sqlglot's own cases.
