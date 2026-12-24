# DDL, DML and properties (parser/{ddl,dml}.rs, generator/{ddl,dml,properties}.rs)

Every function carries a `// py:` comment naming its sqlglot source. Rules that are easy to get wrong:

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| parser `_match(..) and value` | `False` without the keyword, not `None`. Use `after(matched, value)` or `Value::Bool(false)`. | `DROP TABLE t` has `temporary=False` | The tree dump prints `False` and drops `None`. |
| parser `x or None` arguments (`Drop.exists`, `compound`, `schema_evolution`) | `None` when not matched | `ALTER SORTKEY` | Check each Python call site; both forms occur. |
| `parser.py::Parser._parse_schema` | `_parse_constraint() or _parse_field_def()`, always in that order | `CREATE TABLE t (title TEXT, check INT)` | A constraint keyword is also a column name; the constraint parser returns nothing and retreats. |
| `parser.py::Parser._parse_create` (sequences) | Arguments of all `SequenceProperties` merge in the order they were given (`dict` order) | `CREATE SEQUENCE s AS INT START WITH 3 INCREMENT BY 2` | Do not merge in a fixed key order. |
| `parser.py::Parser._parse_trigger_execute` | Base accepts only `EXECUTE FUNCTION/PROCEDURE`, anything else makes the statement a `Command` | `... EXECUTE FUNCTION f()` | DuckDB overrides it (statement bodies): its owner must turn it into a `ddl` hook. |
| `generator.py::Generator.create_sql` | Properties are split by `PROPERTIES_LOCATION`, each group rendered through a temporary `Properties` node (`detached_properties`) | `CREATE VOLATILE TABLE` puts `VOLATILE` after `CREATE` | Property `parent` is visible to `likeproperty_sql`. |
| `generator.py::Generator.alter_sql` | `ADD` items go through `add_column_sql`; `options` are split into partition options and the rest | `ALTER TABLE t ADD COLUMN a INT` | |
| `generator.py::Generator._update_from_joins_sql` | Without `UPDATE ... FROM`, the tables become joins and `SET` columns are qualified | MySQL `UPDATE t JOIN u ON TRUE SET t.a = 1` | It edits the tree, as Python does. |
| `generator.py::Generator.merge_sql` | A T-SQL table hint moves before the alias | `MERGE INTO t WITH (HOLDLOCK) AS x` | |

## Open

- `_parse_partition_by` (functions.rs, not mine) lacks `EXCLUDING`.
- `_parse_wrapped_options` (stage file format and copy options), `_parse_set_item` (MergeTree `TTL ... SET`)
  and `ORDER BY ... WITH FILL` on an opclass are not ported.
- Computed columns in `_parse_column_def` are not ported (primary.rs).
- `Generator.block_sql` and `multitableinserts_sql` are not ported.
- Most remaining DDL cases wait on dialect parser and generator methods.

## Known differences

- Nested lists from `_parse_wrapped_properties` are flattened.
- `generatedasidentity` renders its numbers with the target dialect, where Python uses `str(node)`.
