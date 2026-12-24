# Base gaps: one-off statements (`parser/commands.rs`, `generator/commands.rs`) and query gaps

Every function carries a `// py:` comment. `SET` and `REFRESH` live where the dialect ports put them
(`parser/statement.rs`, `parser/ddl.rs`, `generator/dml.rs`).

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parser.py::_parse_grant`, `_parse_revoke`, `_parse_comment`, `_parse_truncate_table`, `_parse_declare` | fall back to `Command` | `GRANT x TO y` | `parse_as_command` needs the statement's first token. |
| `parser.py::_implicit_unnests_to_explicit` | `FROM t, t.arr` becomes `UNNEST` | redshift, bigquery | Names are compared after `normalize_identifier`; BigQuery keeps qualified table names. |
| `parser.py::_parse_colon_as_variant_extract` | `c:a.b` builds `JSONExtract` | snowflake, databricks | A `::` cast splits the path. |
| `generator.py::_embed_ignore_nulls` | wraps the modifier's argument, marked `inline` | `ARRAY_AGG(x IGNORE NULLS ORDER BY y)` | It edits the tree. |

## Open (base)
`_parse_simplified_pivot` (`PIVOT`/`UNPIVOT` statements), `_parse_partition_by` `EXCLUDING`,
`ordered_sql` NULL ordering simulation, `TYPE_CONVERTERS` for Snowflake, `TYPE_LITERAL_PARSERS` of
Presto, Trino, Oracle and Doris, `FOR` ranges, `CAST ... FORMAT`, `format_time`, LIKE quantifiers,
`values_sql` as a union, `bytestring_sql`, `convert_sql`, `_parse_show` of the base class,
`_parse_whileblock`, `annotate_types`, `simplify`.

## Known differences
- `_parse_colon_as_variant_extract` with a subscript that is not a 64 bit integer raises `NotPorted`.
- A number after `BUFFER_USAGE_LIMIT` or before `BUCKETS` is written as its text, not as `str(node)`.
- `_implicit_unnests_to_explicit` normalizes only the names it compares, and ignores the
  `case_sensitive` comment marker.
