# External corpora: mismatches by root cause

2026-12-24, branch `port/corpus-fix`: 481 of 480,432 statements differ (959 on `main` at `6db41e5`), none
of them "not ported". How to run: PLAN.md, "External corpora". Full findings are in `--out`, outside the
repository. A statement is counted once, under its first differing operation.

## Deliberately not reproduced (468)

| Count | What sqlglot does |
|---|---|
| 320 | `AttributeError`, mostly transpiling to tsql |
| 90 | `KeyError`, e.g. `ON CLUSTER` written to a dialect without it |
| 20 | internal `ValueError` (`JSONPathRecursive`, unpacking) |
| 14 | `IndexError`, `UnicodeDecodeError`, `AssertionError` |
| 24 | hits its recursion limit |

## Open real differences (13)

| Count | Where | Difference |
|---|---|---|
| 2 | clickhouse to duckdb, `ceil(x, 18446744073709551614)` | the port adds `CAST(... AS INT)` |
| 2 | duckdb to tsql, `CREATE TABLE IF NOT EXISTS a.b.c.s AS ...` | `TABLE_NAME = ''` instead of `'s'` |
| 2 | duckdb to tsql, `json_extract(j, '$.**')` | sqlglot raises "Unsupported expression type JSONPathWildcard" |
| 1 | clickhouse to postgres, `SELECT timestamp()` | `ValueError` instead of `ParseError: SQL cannot be None` |
| 1 | clickhouse to postgres | a different `ParseError` |
| 1 | clickhouse to tsql | `<> 0` missing around `NOT` in a `BIT` cast |
| 1 | duckdb to databricks | `BIGNUM` kept instead of `BIGINT` |
| 1 | duckdb, `UNPIVOT ... INTO NAME` with several groups | a different `ParseError` |
| 1 | spark, `map('a' COLLATE UTF8_LCASE, 'b', 'c')` | the error message gains a position |
| 1 | spark, `ORDER BY ALL` in a window | `Column` instead of `Var(ALL)` |

## Not covered

- `pretty=True` on the corpora, and transpilation to other dialects than the four priority ones.
- 300 SQLAlchemy `assert_compile` calls without a literal string, one file that needs Python 3.14, 6 statements
  over 100,000 characters, non UTF-8 engine test files.
- The SQL splitter cuts procedural `BEGIN ... END` blocks at semicolons; both parsers get the same pieces.
- `port/testing`'s CI workflow was not brought over; `main` has no CI job for these tools.
