# DuckDB (`parsers/duckdb.rs`, `generators/duckdb.rs`, `generators/duckdb/`)

## Ported
| sqlglot | What it does | Example | Pitfalls |
|---|---|---|---|
| parsers/duckdb.py, all of `DuckDBParser` | prefix aliases, lambdas, ATTACH/INSTALL/SHOW, functions | `SELECT foo: 1` | `SET VARIABLE` waits for the base `_parse_set` |
| dialects/duckdb.py::DuckDB.to_json_path | a bare string is one key | `x -> 'a.b'` | `[#-i]` and `/a` stay literals |
| dialect.py::date_trunc_to_time | argument order differs by node | `DATE_TRUNC('day', x)` | `TimestampTrunc` is `this, unit`; `DateTrunc` is `unit, this` |
| dialect.py::arrow_json_extract_sql | wraps `Binary`, `Predicate`, `Not`, `Concat` paths | `a -> ('x' \|\| 'y')` | fixed in `helpers.rs` |
| generators/duckdb.py::TRANSFORMS, many `_sql` methods | see the two files | | a `_sql` override that calls `super()` must be listed in `ported` |

## Not ported (each raises `NotPorted`, naming the function)
- Parser: none of `DuckDBParser`; base `_parse_set`, `_parse_simplified_pivot` (`PIVOT` statements).
- Transforms: `connect_by_to_recursive_cte` with `PRIOR`, `_seq_to_range_in_generator`.
- Methods: `pad`, `posexplode`, `aliases`, `onconflict`, `similarto`, `regexpinstr`, `unicodestring`,
  `bytestring` without `is_bytes` (base method missing), `strtok`, `arrayszip`, `mapinsert`,
  `tablefromrows`, `bitmapconstructagg`, `minhash`, `minhashcombine`, `approximatesimilarity`,
  `length` of a blob, `autoincrementcolumnconstraint`.
- Branches: blob `~`, `strposition` of a blob, REGEXP_EXTRACT `empty_if_group_missing`, float
  approx quantile, `UUID_V5_TEMPLATE`, brackets before DuckDB 1.2, unsupported collations, NANOSECOND
  extract of a TIME, nameless INLINE alias (needs `Lateral.index`).
- `generator.py::Generator._add_arrayagg_null_filter` (base) blocks ARRAY_AGG IGNORE NULLS.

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
