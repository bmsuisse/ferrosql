# Base parser and generator (parser.py, generator.py: queries, expressions, functions, types)

## Ported in this pass
| sqlglot | What it does | Example | Pitfalls |
|---|---|---|---|
| parser.py FUNCTIONS, FUNCTION_PARSERS | function-specific syntax | `JSON_OBJECT('a': 1)` | DuckDB `to_json_path` is not ported |
| parser.py `_parse_pivot*`, `_parse_match_recognize*`, `_parse_connect*`, `_parse_hint*`, `_parse_with_fill` | query clauses | `FROM t PIVOT (SUM(a) FOR b IN ('x'))` | `_match_recognize_joins` is a stub |
| parser.py `_parse_pipe_syntax_*` | rewrites `\|>` steps into CTEs | `FROM t \|> WHERE a` | CTE names `__tmpN` come from a per-parser counter |
| parser.py `_parse_user_defined_type`, datatypes.py `DataType.from_str` | types named by text | `CAST(x AS a.b)` | a failed `_advance_any` appends `None` to the name |
| generator.py `jsonpath_sql`, `json_path_part` | JSON path printing | `'$.a[0]'` | `SAFE_JSON_PATH_KEY_RE` differs for BigQuery and Hive |
| generator.py `concat_sql`, `concatws_sql`, `dpipe_sql`, `div_sql`, `intdiv_sql` | typed concat and division | `a / b` across `typed_division` | `_with_inferred_type` needs the annotator |
| builders.py `apply_index_offset` | shifts subscripts between bases | `offset=True` prints `x[0]` as `x[-1]` | `offset` is a bool after `EXPLODE_OUTER`; `source_offset` counts too |

## Open
- Parser: `_parse_changes`, time travel `AT`, `CAST ... FORMAT` for temporal types, `EXTRACT_FUNCTIONS`,
  `_parse_as_command` for `IF`, `TYPE_CONVERTERS`, vector expressions, `TYPE_LITERAL_PARSERS` other than JSON,
  dialect `JSON_OPERATORS`, `PARTITION BY ... EXCLUDING`.
- Generator: `bytestring_sql`, extremum rewrite, single-value variance, ignore nulls before order,
  arrayagg null filter, `convert_sql`, `arrayinsert`, `dateadd`, `unixdate`, `unixseconds`, `timeslice`,
  `explodinggenerateseries`, `getextract`, `tsordsto*` with a format, `ROWS FROM`, `AS STRUCT`,
  several-argument `DISTINCT`, modifiers on a subquery in set operations.

## Known differences from sqlglot
- Everything listed under Open raises `NotPorted`.
- Without the annotator, `apply_index_offset` (no `OFFSET`), `_with_inferred_type` and `_literal_type`
  raise `NotPorted` when the type decides the output and is not on the node.
- No log warning for an invalid JSON path or an applied index offset.
- `unicodestring_sql` matches `\d` with `is_numeric`; SingleStore `UNICODE_SUBSTITUTE` is not ported.
- An empty hint gives a `ParseError` without the structured error list.
- `PRIOR` in `CONNECT BY` is a parser flag, where sqlglot adds a temporary `FUNCTIONS`-style entry.
- `DataType.from_str` on text with several statements raises `NotPorted`.
- A pipe `LIMIT`/`OFFSET` whose count is not an integer literal raises `NotPorted`.
