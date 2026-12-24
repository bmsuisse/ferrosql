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

## Open: parser
- Needs base methods that do not exist yet: _parse_show and _parse_show_snowflake (SHOW), _parse_put
  and _parse_get (`_parse_properties`, `_parse_as_command`), _parse_listagg (`_parse_string_agg`),
  _parse_create, _parse_describe, _parse_use, _parse_set, _parse_position, _parse_copy_property,
  _parse_property_before, _parse_with_property, _parse_foreign_key, _parse_file_location, the
  PROPERTY, CONSTRAINT, ALTER and DESCRIBE_QUALIFIER parser tables.
- TYPE_CONVERTERS (`DECIMAL` -> `DECIMAL(38, 0)`) is not reachable from a class port.

## Open: generator
- Need `optimizer/scope.py`: _transform_generate_date_array, _unnest_generate_date_array,
  _qualify_unnested_columns, _eliminate_dot_variant_lookup. A Select with an UNNEST in scope raises.
- Not ported: unnest_sql, describe_sql, createable_sql, with_properties, arrayagg_sql,
  altercolumn_sql, array_sql of `SELECT AS STRUCT`.
- Need missing base methods: log_sql with a base, format_sql with `is_fmt`, VALUES as a union.

## Known differences
- `capture_groups` only counts parentheses: a pattern invalid for another reason (`a**`) counts.
- Python's TRUNC and TO_CHAR builders annotate types on the tree; `known_type` leaves no `_type`, so
  those trees differ in that field (SQL is the same).
- `parse_undrop` raises `NotPorted` where Python falls back to a Command.
