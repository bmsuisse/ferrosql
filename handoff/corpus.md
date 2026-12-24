# External corpora: mismatches by root cause

2026-12-24, port at `70d705f`. 1,152 of 480,432 statements differ. How to run: PLAN.md, "External corpora".
Full findings (SQL, both outputs) are in `--out`, outside the repository. A statement is counted once, under
its first differing operation, so fixing one cause can uncover another. Nothing here is fixed yet.
Examples below are minimal SQL written for this note or trivial one-liners.

## 1. Not ported: the port raises NotImplementedError (554)

| Count | Function | Example (read dialect) |
|---|---|---|
| 174 | `Generator.bytestring_sql` | `SELECT E'\''` (postgres) |
| 132 | `show_sql` | `SHOW TABLES` (duckdb) |
| 75 | integers beyond the Rust integer width in `generator.py` | `SELECT 0x_1` (clickhouse) |
| 64 | `install_sql` | `INSTALL icu` (duckdb) |
| 26 | `execute_sql` | `EXECUTE sp_helpdb` (tsql) |
| 17 | `storedprocedure_sql` | `CREATE PROCEDURE p` (tsql) |
| 15 | `connect_by_to_recursive_cte` (duckdb generator) | `CONNECT BY PRIOR` (oracle) |
| 14 | `dynamicidentifier_sql` | `USE SCHEMA IDENTIFIER($s)` (snowflake) |
| 13 | `ifblock_sql` | `IF @x IS NULL BEGIN ... END` (tsql) |
| 8 | `usingproperty_sql` | `CREATE FUNCTION f AS 'C'` (databricks) |
| 16 | `changes_sql`, `CredentialsProperty`, `collate_sql`, `_parse_as_command`, `_date_add_sql`, pipe `LIMIT` | |

## 2. sqlglot itself fails with an internal Python exception (444)

sqlglot has a bug here. Parity still means failing the same way; decide whether to copy it or list an exception.

| About | sqlglot | Port | Trigger |
|---|---|---|---|
| 285 | `AttributeError` | returns SQL | transpiling to tsql: `JSON_OBJECTAGG ... FILTER`, named windows and similar rewrites |
| 87 | `KeyError` | `ValueError` | `ON CLUSTER` written to a dialect without it (clickhouse) |
| 34 | `AttributeError` | `ValueError` | `DATETIME(4)` and similar to duckdb |
| 15 | `ValueError` (`JSONPathRecursive`) | returns SQL | `json_extract(j, '$..*')` (duckdb) |
| rest | `IndexError`, `ValueError`, `UnicodeDecodeError`, `AssertionError` | returns SQL or another class | `POSEXPLODE` to duckdb, `LIKE ALL ()`, bad `U&''` surrogates, pipe syntax, `SHOW ALL` |

## 3. `ParseError.errors` is missing (97)

"No expression was parsed from ..." has `errors == []` in sqlglot and no list (`None`) in the port. Comment-only
or empty input shows it. Probably one constructor in the bindings; the cheapest fix here.

## 4. Recursion limit (24)

On deeply nested input (hundreds of brackets or calls) sqlglot raises `ParseError: Maximum recursion depth
exceeded`. The port parses it, reports another error, or raises `RecursionError`.

## 5. Real differences in trees or output (33)

| About | Where | Difference |
|---|---|---|
| 8 | parser, duckdb and postgres | `SELECT - @`: sqlglot parses `Neg(Abs())`, the port raises. With `- @ )` the messages differ |
| 6 | `strptime('', '')` | empty format: sqlglot has the literal `'None'`, the port `''` |
| 6 | duckdb to databricks | array index inside `CASE`: the port subtracts 1 again, `(x + 1) - 1` |
| 2 | clickhouse `log(a, NULL)` | `Log.this` and `Log.expression` are swapped |
| 2 | duckdb to tsql `CREATE TABLE IF NOT EXISTS a.b.c.s` | the port writes `TABLE_NAME = ''` instead of `'s'` |
| 2 | clickhouse to duckdb, integer above int64 | the port adds `CAST(... AS INT)` |
| 1 | spark `ORDER BY ALL` in a window | `Var(ALL)` in sqlglot, a `Column` in the port |
| 1 | duckdb to databricks | `BIGNUM` kept instead of `BIGINT` |
| 1 | clickhouse to tsql | `<> 0` missing around `NOT` in a `BIT` cast |
| 4 | error messages | map constructor without position, `chr()` range text, two different `ParseError`s |

## Not covered

- `pretty=True` on the corpora, and transpilation to other dialects than the four priority ones.
- 300 SQLAlchemy `assert_compile` calls without a literal string, one file that needs Python 3.14, 6 statements
  over 100,000 characters, non UTF-8 engine test files.
- The SQL splitter cuts procedural `BEGIN ... END` blocks at semicolons; both parsers get the same pieces.
- `port/testing`'s CI workflow was not brought over; `main` has no CI job for these tools.
