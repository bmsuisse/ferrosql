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
