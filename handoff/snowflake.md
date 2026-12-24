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

## Open: parser
- `SELECT ... START WITH (...) CONNECT BY PRIOR id = parent_id` fails to parse (11 cases); not
  analysed.

## Open: generator
- Need `optimizer/scope.py`: _transform_generate_date_array, _unnest_generate_date_array,
  _qualify_unnested_columns, _eliminate_dot_variant_lookup.
- Not ported: unnest_sql, array_sql of `SELECT AS STRUCT`.
- Need missing base methods: log_sql with a base, format_sql with `is_fmt`, VALUES as a union,
  format_time, annotate_types.

## Known differences
- `capture_groups` only counts parentheses: a pattern invalid for another reason (`a**`) counts.
- Python's TRUNC and TO_CHAR builders annotate types on the tree; `known_type` leaves no `_type`, so
  those trees differ in that field (SQL is the same).
- `parse_undrop` raises `NotPorted` where Python falls back to a Command.
