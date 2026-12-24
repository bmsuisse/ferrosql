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

## Branch `port/diff`

The 13 open differences are fixed: 453 of 480,432 differ with the four priority targets, all of them in the
"deliberately not reproduced" class. `--pretty` went from 730 real differences to 0 the same way.

`--targets all` found these (fixed): `transpile(write="")` used the read dialect; LEAST/GREATEST rewritten for
dialects with no NULL rule; nested ROW field types lost in the presto family.

Still open, from `--targets all` on the postgres, spark, sqlfluff and SQLAlchemy inputs (biggest first):

| Count | Difference |
|---|---|
| 108 | not ported: `show_sql`, `ExasolGenerator._native_dayofweek_sql` and others |
| 103 | starrocks keeps a table-level PRIMARY KEY in place |
| 44 | athena, dune, trino: `ELSE ;` of an empty IF branch is dropped |
| 19 | mysql `NATURAL FULL JOIN`: another internal error than sqlglot's `TypeError` |
| 8 | doris adds `TO_DATE` around `DATE_ADD` |
| rest | dune `DELETE`, snowflake parentheses, sqlite `JULIANDAY` |

ClickHouse and DuckDB inputs have only had a partial run with all targets.

## Lineage child order

The three recorded cases depend on the order of a Python set. It is identical from run to run with
`PYTHONHASHSEED=0` (six runs of three sample queries of the same shape). Matching it needs CPython's string and tuple hashes, `Expression.__hash__`
and set probing in `lineage.rs`; not done (`ast/core.rs` emulates the string case only).

## Not covered

- 300 SQLAlchemy `assert_compile` calls without a literal string, one file that needs Python 3.14, 6 statements
  over 100,000 characters, non UTF-8 engine test files.
- The SQL splitter cuts procedural `BEGIN ... END` blocks at semicolons; both parsers get the same pieces.
- `port/testing`'s CI workflow was not brought over; `main` has no CI job for these tools.
