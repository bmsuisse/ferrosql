# SQLite, Oracle, Exasol, Teradata

Files: `parsers/{sqlite,oracle,exasol,teradata}.rs` and the same under `generators/`.
Each ported function carries its `// py:` comment.

Hook slots added: `parse_is`, `parse_is_rhs`, `parse_factor_operand`, `parse_string_agg`,
`parse_atom`, `parse_index_params`, `parse_hint_function_call`, `parse_connect_with_prior`,
`parse_insert_table`, `root_properties`. Also `TokenSet::without`, `jsonobject_sql_named`,
`table_sql_sep`, `subquery_sql_sep`, `columndef_sql_sep`.

## Open, needs a base method that is not ported

| Where | Needs | Example |
|---|---|---|
| SQLite `_parse_batch_end` | the base parser drops consumed chunks | trigger body with `;` |
| SQLite `ON CONFLICT` after `NOT NULL`, `PRIMARY KEY`, `UNIQUE` | `_parse_ddl_on_conflict` calls in the base constraint parsers | `x INT UNIQUE ON CONFLICT FAIL` |
| SQLite `GROUP BY ()` without `HAVING` | `optimizer/helpers.py::projection_has_aggregate` | |
| SQLite multi argument `GREATEST`/`LEAST` | `_rewrite_extremum_sql` (also Oracle `_extremum_coalesce_sql`) | |
| Oracle `NEXT VALUE FOR` | `_parse_next_value_for` | |
| Oracle `DATE '..'`, `TIMESTAMP '..'` | `TYPE_LITERAL_PARSERS` in the port tables | |
| Oracle `_match_recognize_binds_to_join` | match recognize on joins in the base | |
| Teradata `SET QUERY_BAND` | base `SET` statement | |
| Exasol `SHOW`, other day of week, `USE <kind>` | `show_sql`, `dayofweek_sql`, `use_sql` | |

## Pitfalls and differences

- Exasol `_qualify_unscoped_star` reads `FROM` and `JOIN` sources instead of `build_scope`;
  lateral and CTE cases are not checked against Python.
- Exasol `_key` follows `normalization_strategy` only.
- Decimal arithmetic on sample sizes (Teradata) handles plain decimals; other spellings raise
  `NotPorted`.
- Teradata hex character literals do not record `meta` positions.
- Not yet compared with the Python on extra or random inputs, and coverage not measured.
