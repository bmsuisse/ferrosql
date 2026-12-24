# snowflake: `parsers/snowflake.py`, `generators/snowflake.py`

Each ported function carries a `// py:` comment naming its sqlglot source.

## Rules and pitfalls
- SnowflakeParser._parse_function_call: a `DynamicIdentifier` followed by `(` takes the list as its
  arguments. Example: `IDENTIFIER('f')(1, 2)`.
- _build_datetime: literal, `Neg` or two arguments decide between cast, UnixToTime, StrToTime,
  TsOrDsTo* and `Anonymous`. Example: `TO_TIMESTAMP(1, 3)` is UnixToTime.
- _build_regexp_extract: a pattern Python cannot count (column, invalid regex) gives group 1 with `e`.
- SnowflakeGenerator.TRANSFORMS[Array] runs first and then reaches `array_sql`.
- generators/snowflake.py::select_sql: `OFFSET` without `LIMIT` gets `LIMIT NULL`.
- Base slots added: negate_range, build_cast, parse_substring, parse_bracket_key_value, parse_lateral.

- parsers/snowflake.py::_parse_show_snowflake: `_match_text_seq` answers `False`, so `history`,
  `for_metric`, `starts_with` and `privileges` are `False`, not absent. Example: `SHOW TABLES`.
- generators/snowflake.py::altercolumn_sql: `expression.index` is the list position, not an arg.
  Example: `ALTER TABLE a ALTER COLUMN b COMMENT 'x', COLUMN c DROP NOT NULL`.
- generators/snowflake.py::createable_sql pops from `create_sql`'s locations; the
  `createable_sql` hook therefore takes them as `located`.

## Unnest rewrites
`generators/snowflake/unnest.rs` holds `_transform_generate_date_array`, `_qualify_unnested_columns`,
`_eliminate_dot_variant_lookup` and `unnest_sql`. Example: `SELECT * FROM UNNEST([1])`.
- `walk_in_scope` has no `include_udtfs`; `columns_with_udtfs` walks into the skipped UDTFs.
- `_parse_connect_with_prior`: the column fast path must also refuse `PRIOR` (`c = PRIOR d`).

## Open
- What the recorded cases still hit is base code, plus the `variant_extract_is_json_extract`
  dialect setting (Presto, `dialects/mod.rs`).

## Known differences
- `capture_groups` only counts parentheses: a pattern invalid for another reason (`a**`) counts.
- `parse_undrop` raises `NotPorted` where Python falls back to a Command.

## Closing pass (port/close-duck, includes port/base3)
- parsers/snowflake.py::_parse_with_constraint: a masking policy without `USING` has
  `expressions=False`. Example: `CREATE TABLE t (id INT MASKING POLICY p.q.r)`.

### Open
- `format_sql`, `log_sql`, dialect settings, `_rewrite_extremum_sql` (on port/small3),
  `changes_sql`, `getextract_sql`, `_parse_wrapped_options`, `values_sql` as a union,
  `use_sql` (exists in `generator/commands.rs`, not dispatched), `TYPE_LITERAL_PARSERS`,
  `conditionalinsert_sql`, `TRANSFORMS[CredentialsProperty]`, `dynamicidentifier_sql`,
  `lockingstatement_sql` (on port/small3), `pseudocolumn_sql`.
