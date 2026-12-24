# DuckDB (`parsers/duckdb.rs`, `generators/duckdb.rs`, `generators/duckdb/`)

## Ported
| sqlglot | What it does | Example | Pitfalls |
|---|---|---|---|
| parsers/duckdb.py, all of `DuckDBParser` | prefix aliases, lambdas, ATTACH/INSTALL/SHOW, functions | `SELECT foo: 1` | `SET VARIABLE` waits for the base `_parse_set` |
| dialects/duckdb.py::DuckDB.to_json_path | a bare string is one key | `x -> 'a.b'` | `[#-i]` and `/a` stay literals |
| dialect.py::date_trunc_to_time | argument order differs by node | `DATE_TRUNC('day', x)` | `TimestampTrunc` is `this, unit`; `DateTrunc` is `unit, this` |
| dialect.py::arrow_json_extract_sql | wraps `Binary`, `Predicate`, `Not`, `Concat` paths | `a -> ('x' \|\| 'y')` | fixed in `helpers.rs` |
| generators/duckdb.py::TRANSFORMS, many `_sql` methods | see the two files | | a `_sql` override that calls `super()` must be listed in `ported` |

## Generator, second pass
The template and builder methods are in `generators/duckdb/extra.rs`, the templates verbatim in
`templates.rs`. Base `attach_sql` is in `generator/port.rs`.

## Not ported
- `connect_by_to_recursive_cte` with `PRIOR`.
- Branches: float approx quantile, brackets before DuckDB 1.2, unsupported collations, NANOSECOND
  extract of a TIME.
- What the recorded cases still hit is base code (`--dialect duckdb --failures 400` names it):
  `_like_sql` quantifiers, `PIVOT` statements, `SET`, `_rewrite_extremum_sql`, `ARRAY_AGG` null
  filter, `format_sql`, data type bounds, `bytestring_sql` and single node generator methods.

## Files (generators/duckdb/)
`methods.rs` (first batch and dispatch), `arrays.rs`, `temporal.rs`, `scalar.rs`, `more.rs` (casts,
JSON, random), `build.rs` (Python builders: `template` covers `replace_placeholders` and `exp.func`),
`transform.rs` (`TRANSFORMS`).

## Found, not this area (parser)
- BigQuery and Snowflake parsers do not annotate types as sqlglot does (`_type`), which changes the
  tree and `TRUNC(x, 2)`; Snowflake `MAX_BY`/`MIN_BY` lack `include_nulls`.

## Known differences from sqlglot
- `Install.from_` is generated with `self.sql`; sqlglot formats the node object into the string.
- `is_int` accepts ASCII digits only (crate helper).

## Found, outside this area
- `generator/jsonpath.rs::jsonpath_sql` ignores a class's JSON path `TRANSFORMS`. Snowflake maps
  `JSONPathRoot` to `''`, so `duckdb -> snowflake` of `x -> 'a'` prints `GET_PATH(x, '$.a')` where
  sqlglot prints `GET_PATH(x, 'a')` (two `test_duckdb` cases).
