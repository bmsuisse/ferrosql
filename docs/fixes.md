# Fixes beyond sqlglot

Open sqlglot issues that ferrosql fixes, so its output differs there on purpose. `FIXES` in
`tools/differential.py` tolerates exactly these; drop both entries when the upstream pin has the fix.

- [#9685](https://github.com/tobymao/sqlglot/issues/9685): a table named like a parameter (`"$t"`) keeps its name as alias; `parse_identifier` always returns an `Identifier`.
- [#9691](https://github.com/tobymao/sqlglot/issues/9691): `DROP FUNCTION f()` and `DROP PROCEDURE p()` keep `()` where the dialect has routine signatures.
- [#9707](https://github.com/tobymao/sqlglot/issues/9707): `pushdown_predicates` leaves a subquery alone whose `ORDER BY` has a window or set returning function.
- [#9706](https://github.com/tobymao/sqlglot/issues/9706): `merge_subqueries` keeps the inner `ORDER BY`: no merge under an outer window without `ORDER BY`, and an ordered window is not an aggregate.
- [#9704](https://github.com/tobymao/sqlglot/issues/9704): the optimizer keeps the joins of a `FROM` first query (`qualify_tables` moves them to the `SELECT`).
- [#9695](https://github.com/tobymao/sqlglot/issues/9695): `qualify` accepts ClickHouse `SETTINGS`: it turns the setting names from `Column` into `Var`.
- [#9700](https://github.com/tobymao/sqlglot/issues/9700): Presto/Trino `EXTRACT(DOW ...)` is the ISO weekday; Trino writes it back as `DAY_OF_WEEK(d)`.
- [#9698](https://github.com/tobymao/sqlglot/issues/9698): ClickHouse gets `quantileExactInclusive` / `quantileExactWeighted` for `PERCENTILE_CONT` / `PERCENTILE_DISC`. `MEDIAN` and Spark `percentile` map as in sqlglot.
- [#9709](https://github.com/tobymao/sqlglot/issues/9709): `REGEXP_REPLACE` group references are rewritten between `$1` (Hive, Spark, Presto) and `\1` (DuckDB, Postgres, Snowflake, BigQuery) in literal replacements.
- [#9708](https://github.com/tobymao/sqlglot/issues/9708): nested bitwise functions keep their grouping in infix output.

Databricks SQL that sqlglot gets wrong, checked against the Databricks SQL reference (no sqlglot issue filed;
`tests/python/test_roundtrip.py`).
They have no `FIXES` entry, so `tools/differential.py` reports them:

- `quantile_cont` / `quantile_disc` become `PERCENTILE_CONT(q) WITHIN GROUP (ORDER BY x)`, the only form Databricks has.
- `list_zip` becomes `ARRAYS_ZIP`, a `NULL` list read as empty; with `truncate` true it stays as written.
- `prefix`, `suffix` and `strlen` become `STARTSWITH`, `ENDSWITH` and `OCTET_LENGTH`.
- DuckDB `log(x)` is base 10 and becomes `LOG10(x)`; `date_part` weekdays become `(DAYOFWEEK(d) - 1)`, `isodow` `DOW_ISO`.
- Adding an interval uses `+`: `DATEADD` takes a number.
- `DATEDIFF` that counts boundaries (DuckDB `date_diff`, and Snowflake and others alike) truncates its operands first, except for weeks: Databricks counts whole units.
- `arg_max` / `arg_min` keep their count: `max_by(x, y, n)`, Databricks Runtime 18.1 and later.

Found by running both engines (`tests/semantics/ledger.jsonl`, `docs/semantics.md`), Spark 4.3 standing in for
Databricks:

- Spark and Databricks SQL keeps `TIME` (sqlglot writes `TIMESTAMP`; `TIME` is in preview on both) and the
  occurrence of a four argument `instr` (sqlglot writes `LOCATE` and drops it). The Databricks reference documents
  only two arguments: this keeps what was written, and is verified on Spark only.
- DuckDB `dayname` / `monthname` become `DATE_FORMAT(d, 'EEEE')` / `'MMMM'`: Databricks' own give three letters.
- DuckDB `arg_max` / `arg_min` skip a `NULL` value: `MAX_BY(x, CASE WHEN NOT x IS NULL THEN y END)`.
- To DuckDB, the final function of `reduce` / `aggregate` written in Spark or Databricks is applied to the result of `LIST_REDUCE`.
- To DuckDB, Spark's `percentile` becomes `QUANTILE_CONT` (it interpolates); a weight is reported as unsupported.
