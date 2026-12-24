# Dremio, Drill, Druid, Solr, DAX, PRQL, Tableau

Files: `parsers/` and `generators/` `{dremio,drill,druid,solr,dax,prql,tableau}.rs`, and
`parsers/dax/translator.rs` (`_Table`, `_Translator`). Rules are in the `// py:` comments. Solr needs
no code of its own.

| sqlglot | Rule | Example | Pitfall |
|---|---|---|---|
| `parsers/dax.py::_parse_batch_statements` | `EVALUATE`s need no semicolon and share one `DEFINE` | `DEFINE VAR t = ... EVALUATE t EVALUATE t` | Other input takes the base path. |
| `parsers/dax.py::_Table.scope` | An unknown name where measures can be computed is `AGG(name)` | `ROW("m", [Revenue])` | Copy or in place follows Python's `copy=` argument. |
| `parsers/prql.py::_parse_query` | Every transform rewrites one `SELECT *` | `from x derive a + 1` | `TAKE` without a number leaves no query. |
| `generators/dremio.py::cast_sql` | `CAST(CURRENT_TIMESTAMP AT TIME ZONE 'UTC' AS DATE)` | `CURRENT_DATE_UTC` | |
| `generators/drill.py::escape_sql` | The escape is ILIKE's third argument | `ILIKE(x, 'a', '#')` | |

## Base code touched
New slots: `parse_in`, `parse_batch_statements`. New methods: `Parser::build_function`,
`has_function`. `chunks`, `chunk_index`, `advance_chunk`, `check_errors` are `pub(crate)`.

## Open (base code)
`dateadd_sql`, `strtodate_sql`, `_parse_partition_by` (EXCLUDING), `distinct_sql` with several
arguments, `_with_inferred_type`, `simplify`.

## Known differences
- DAX has no `schema`: model tables have unknown columns and nothing is checked as a measure.
- `TO_CHAR(12345, '#')` in Dremio lacks the `_type` that `annotate_types` leaves on the literal.
- Drill's byte string error message for non latin-1 text is shorter than Python's.
