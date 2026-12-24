# Presto, Trino, Athena, Dune

Files: `parsers/` and `generators/` `{presto,trino,athena,dune}.rs`. Rules are in the `// py:`
comments.

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parsers/presto.py::PrestoParser._parse_show` | `SHOW` of 5 names, anything else a `Command` | `SHOW STATS FOR t` | The `Command` keeps trailing comments up to the delimiter. |
| `parsers/presto.py::_build_format_datetime` | Joda format mapped, else `Anonymous` | `FORMAT_DATETIME(d, 'yyyy')` | Every letter run must be mapped. |
| `generators/presto.py::_schema_sql` | Identifiers become strings inside `ARRAY[...]` | `partitioned_by=ARRAY['ds']` | `self.sql(str)` returns the string. |
| `parsers/trino.py::TrinoParser._parse_routine_statements` | Crosses statement chunks | `BEGIN ...; END` | Needs `advance_chunk`. |
| `generators/athena.py::AthenaGenerator.generate` | Hive or Trino generator by statement | `CREATE EXTERNAL TABLE` is Hive | `_HiveGenerator.alter_sql` is applied to the tree first. |
| `parsers/athena.py::AthenaParser.parse` | Hive parser after `HIVE_TOKEN_STREAM` | `DESCRIBE t` | `parse_into` follows the same rule. |

## Hooks and base changes
- New slots: `parse_ddl_select` (ddl), `set_operation` (generator query).
- `Parser::with_class`, `Generator::with_class` for Athena.
- `parser/expr.rs`: Trino's temporal `TYPE_LITERAL_PARSERS`.
- Fixed: `_parse_as_command` no longer attaches the last comments to the `Command`;
  `helpers::explode_to_unnest_sql` kept an empty `SELECT` for `POSEXPLODE`.

## Open (base methods missing, raise `NotPorted`)
- Parser: `_parse_declare`, `_parse_set` (routine statements), `DESCRIBE`.
- Generator: `dayofweek_sql` (then `PrestoGenerator._native_dayofweek_sql`), `transaction_sql`,
  `show_sql` and `execute_sql` for other targets, `executeimmediate_sql`, `jsonextractquote_sql`,
  `oncondition_sql`, `functionspecification_sql` for other targets.

## Known differences
- No annotator: `_date_delta_sql`, `jsonformat_sql` and `struct_sql` raise `NotPorted` for a type
  that is not a literal, cast, column or on the node; `amend_exploded_column_table` raises on an
  annotated `Select`.
- `ELEMENT_AT(x)` with one argument, written to a dialect other than Presto's, prints `x[]` where
  sqlglot raises `AttributeError`.
- `SHOW` as a `Command` logs no warning.
- The `variant_extract_is_json_extract` setting is not supported (dialect settings).
