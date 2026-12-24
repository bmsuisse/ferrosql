# SQLite, Oracle, Exasol, Teradata

Files: `parsers/{sqlite,oracle,exasol,teradata}.rs` and the same under `generators/`.
Each ported function carries its `// py:` comment.

Hook slots added: `parse_is`, `parse_is_rhs`, `parse_factor_operand`, `parse_string_agg`,
`parse_atom`, `parse_index_params`, `parse_hint_function_call`, `parse_connect_with_prior`,
`parse_insert_table`, `root_properties`. Also `TokenSet::without`, `jsonobject_sql_named`,
`table_sql_sep`, `subquery_sql_sep`, `columndef_sql_sep`.

Second pass added the hooks `parse_ddl_on_conflict`, `parse_batch_end`, `parse_type_literal`,
`match_recognize_binds_to_join` and `extremum_coalesce_sql`, plus `optimizer/helpers.rs`.

Every recorded case of the four dialects passes except those the scorer cannot run
(`NotImplemented`: expected log warnings and the like).

## Rules worth keeping

- `generators/sqlite.py::_coerce_date_comparison`: `exp.func` copies its arguments, so the
  operand stays inside its own replacement (`t.d` becomes `JULIANDAY(t.d)`). Copy before replace.
- `generator.py::datatype_sql`: a type that is a node (`Interval`) is rendered by `str(node)`,
  so with the base dialect, not the target one (`CAST(x AS INTERVAL DAY TO SECOND)`).
- `parser.py::_parse_group` stops at `QUERY_MODIFIER_TOKENS`; other loops use the keys of
  `QUERY_MODIFIER_PARSERS`. Oracle's two differ (`GROUP BY sample`, `WITH READ ONLY`).
- `parser.py::_parse_connect_with_prior` adds `PRIOR` to the no paren functions, which the
  column fast path reads too.
- `parser.py::_advance_chunk`: Python keeps consumed chunks; `_parse_batch_end` of SQLite
  reads them, so the port puts each back.

## Open

- Exasol `SHOW` other than `TABLES` and `DATABASES` has no base `show_sql` (Python raises too).
- Exasol other day of week spellings.

## Pitfalls and differences

- Exasol `_qualify_unscoped_star` reads `FROM` and `JOIN` sources instead of `build_scope`;
  lateral and CTE cases are not checked against Python.
- Exasol `_key` follows `normalization_strategy` only.
- Decimal arithmetic on sample sizes (Teradata) handles plain decimals; other spellings raise
  `NotPorted`.
- Teradata hex character literals do not record `meta` positions.
- Not yet compared with the Python on extra or random inputs, and coverage not measured.
