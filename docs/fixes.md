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
- [#9710](https://github.com/tobymao/sqlglot/issues/9710): a join key under `OR` must be equated in every branch, so `eliminate_joins` keeps the `LEFT JOIN` and the executor does not filter on one branch's key.

Open sqlglot pull requests, ported in whole or in part after checking them against engine documentation or DuckDB
(no `FIXES` entry, so `tools/differential.py` reports them):

- [#9600](https://github.com/tobymao/sqlglot/pull/9600), in part: every division of a chain `a / b / c` is translated, not only the last: `NULLIF` for a zero divisor, the cast to a float and integer division.
- [#9595](https://github.com/tobymao/sqlglot/pull/9595), in part: Snowflake's 0-based `ARRAY_POSITION` becomes `NULLIF(ARRAY_POSITION(a, x), 0) - 1` (without `NULLIF` where a missing element already gives `NULL`), in parentheses under an operator; a scale-zero `DECIMAL` index of a known array is cast to `BIGINT`, for Spark and Databricks too. Not ported: `+ 1` towards Snowflake, because a pinned test expects the call unchanged.
- [#9694](https://github.com/tobymao/sqlglot/pull/9694): `DECIMAL '1.23'` gets the precision and scale of its digits, in Presto and Athena as well as Trino. All digits count, as documented; the pull request drops leading zeros.
- [#9540](https://github.com/tobymao/sqlglot/pull/9540), in part: a joined `t MATCH_RECOGNIZE (...)` is parenthesized for Databricks, whose parser here reads it as a match over the whole join. Not ported: qualifying its output columns.
- [#9600](https://github.com/tobymao/sqlglot/pull/9600), in part: PostgreSQL (and Materialize, RisingWave) `SUM` of a `BIGINT` is typed `DECIMAL`, so dividing it is not integer division.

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

- Spark and Databricks SQL keeps the
  occurrence of a four argument `instr` (sqlglot writes `LOCATE` and drops it). The Databricks reference documents
  only two arguments: this keeps what was written, and is verified on Spark only.
- DuckDB `dayname` / `monthname` become `DATE_FORMAT(d, 'EEEE')` / `'MMMM'`: Databricks' own give three letters.
- DuckDB `arg_max` / `arg_min` skip a `NULL` value: `MAX_BY(x, CASE WHEN NOT x IS NULL THEN y END)`.
- Spark SQL keeps `TIME`, which is in preview (Databricks: below).
- To DuckDB, the final function of `reduce` / `aggregate` written in Spark or Databricks is applied to the result of `LIST_REDUCE`.
- To DuckDB, Spark's `percentile` becomes `QUANTILE_CONT` (it interpolates); a weight is reported as unsupported.
- A backslash in a replacement keeps the character after it, and `\\\1` keeps its group (extends #9709).
- Such a `DATEDIFF` unit is written by its full name, so `d`, `days` or `yr` are truncated like `DAY` and `YEAR`.
- DuckDB aggregates: `list` keeps NULLs (`TRANSFORM(COLLECT_LIST(STRUCT(x AS v)), s -> s.v)`; its `ORDER BY` is reported as unsupported), `avg` / `mean` average `x * 1.0D`, `quantile` is `PERCENTILE_DISC`, and `corr` / `regr_slope` are NaN without variance. Left as written and reported as unsupported: `avg` and `epoch` in a statement with `//`, `quantile` over `DISTINCT` or an ordered window, and a rewrite that would evaluate a volatile argument twice. `trunc(x, n)` and `sign` are not rewritten.
- DuckDB lists: `list_concat` reads a NULL list as empty, `list_distinct` drops NULL (`ARRAY_COMPACT`; DuckDB promises no order), a missing `array_position` is NULL and a two argument `generate_series` from a higher number is empty.
- DuckDB scalars: `isnan(NULL)` is NULL, `json_array_length` is 0 and `json_keys` empty for other JSON shapes.
- DuckDB `epoch` is `UNIX_MICROS(..) / 1000000`, `to_timestamp` `TIMESTAMP_SECONDS(CAST(x AS DOUBLE))`, `to_binary` of a number `BIN`; `hash` and `to_binary` of a string literal are unsupported.

Where a sqlglot test pins output that an engine shows to be wrong (`tests/conformance/deviations.json`):

- A typed literal keeps its own type under `::`: `TIMESTAMP '..'::DATE` is a `DATE`, checked against DuckDB.
- Pipe syntax: `LIMIT 2 OFFSET 2 |> LIMIT 4 OFFSET 2` returns nothing (`LIMIT 0 OFFSET 4`), checked against DuckDB.

Input that sqlglot turns into something else without an error (no sqlglot issue filed;
`tests/python/test_silent_changes.py`). No `FIXES` entry either:

- Joins without a condition parse in linear time. In sqlglot each one doubles time and memory. More than about 1000 in a row are a `ParseError`.
- `CREATE SCHEMA` and `DROP SCHEMA` keep all parts of `a.b.c`. sqlglot drops the first.
- Databricks has a `TIME` type: `TIME`, `TIME(0)` to `TIME(6)` and `TIME '..'` stay, also from other dialects. sqlglot writes `TIMESTAMP`.
- `qualify` raises `Ambiguous column` for a column that two sources of a subquery have, checked against DuckDB.
  Not in `ON`, `UNNEST`, `LATERAL` or a nested subquery, which keep sqlglot's binding.
  sqlglot binds it to a column of the same name in an outer query. A projection alias of that name keeps the old result.
- `APPROX_QUANTILES` with more than 100000 buckets is unsupported towards DuckDB: no bucket list is written and the count stays an
  argument (with `DISTINCT`, inside the `CASE` that stands in for a multi-argument `DISTINCT`). sqlglot
  writes every bucket out until memory is gone.
- `NO CYCLE`, `NO MINVALUE` and the like keep their `NO` as the first option of a sequence.
- DuckDB keeps its own `SECURE`, `PARTITIONED BY`, `WITH (..)`, `ON COMMIT` and `WITH [NO] DATA`. From other dialects they are dropped as in sqlglot, except `WITH NO DATA`.
- `PERCENTILE_CONT(a, b) WITHIN GROUP (..)`, which no engine accepts, is written as it came. sqlglot drops `b` for some dialects; ferrosql wrote `WITHIN GROUP` twice for Databricks.

The executor returns other rows than sqlglot's where DuckDB shows its rows to be wrong
(`tests/hardening/test_hardening_engine.py`; recorded outputs in `tests/conformance/deviations.json`):

- `SEMI` and `ANTI` joins keep or drop the left rows (`RIGHT`: the right ones), each at most once.
- A column is not read from the next joined table once aggregation adds its operands, so `GROUP BY t.a` groups by `t.a`.
- `%` takes the sign of the dividend.
- `BY NAME` set operations match columns by name; a column one side lacks is `NULL` (`LEFT`, `INNER` narrow them; `ON (..)` is an error).
- `CONCAT` skips `NULL` in the dialects that do so (DuckDB, PostgreSQL); in Spark and Databricks it stays `NULL`, as `||` does everywhere.
- `DISTINCT` keeps columns of the same name apart, as `t.a, u.a` (not yet aggregates which share an alias).
- `optimize_joins` moves no condition out of a `SEMI` join (nor, as in sqlglot, an `ANTI` join), so it cannot reorder
  the join ahead of a table its condition reads.
- `-NULL` and `~NULL` are `NULL`; `NULLIF` and `IS [NOT] DISTINCT FROM` run.
- A table which `tables` lacks is named (`tests/hardening/test_hardening_product.py`). sqlglot 30.41.0 says
  `projection_reachability requires star-free selections`.

Newer Databricks and DuckDB syntax (`tests/hardening/test_hardening_syntax.py`). No `FIXES` entry:

- A DuckDB `MAP {k: v}` is `MAP(k, v)` for Spark and Databricks. sqlglot writes `MAP STRUCT(..)`, or raises `ValueError` for a key that is not a name.
- Databricks and Spark `UPDATE` and `MERGE` towards DuckDB drop the target table in front of `SET` and insert columns, which DuckDB rejects.
- Databricks `v:a::STRING` is `v ->> '$.a'` in DuckDB: `->` keeps the JSON quotes.
- A cast of `v:a` to `BOOLEAN` is `v ->> '$.a'` too where `v` is certainly a string, a literal or a value of a string
  type: `:` on a string gives a string, so the number `123` is no `BOOLEAN`
  (<https://docs.databricks.com/aws/en/sql/language-manual/functions/try_variant_get>). Any other `v` may be a
  `VARIANT`, whose number is one, so it keeps `->`, as in sqlglot.
- `window` and `session_window` of Spark and Databricks are reported as unsupported elsewhere.
- A lambda written to BigQuery, Fabric, MySQL, Oracle, PostgreSQL, Redshift, SQLite or T-SQL is reported as
  unsupported: these have none ([BigQuery's functions](https://cloud.google.com/bigquery/docs/reference/standard-sql/functions-reference);
  [Snowflake has them](https://docs.snowflake.com/en/sql-reference/functions/transform)). The text is as in sqlglot. `->`
  also reads JSON, so only what is surely a lambda is reported: one with several parameters, one which uses its
  parameter, or what a function such as `TRANSFORM` takes after its collection; none in the SQL of those dialects.
  Where the statement already has a warning, such as `ARRAY_ANY is unsupported`, that one stands alone.
- Spark and Databricks read `TABLE t`, alone, as a set-operation operand, or in parentheses, as a query. sqlglot reads a column `TABLE` with the alias `t`.
- `IDENTIFIER(..)` names a table in DDL. sqlglot drops the argument of `DROP TABLE IDENTIFIER(:t)`.
- A raw string is one more adjacent string literal: `'a' r'b'`.
- DuckDB `PIVOT` / `UNPIVOT` queries accept trailing `ORDER BY`, `LIMIT`, `OFFSET`, and `FETCH` (wrapped in a `Subquery`, including parenthesized `(PIVOT ..)`), checked against DuckDB 2.0.1.
- DuckDB `CREATE MACRO` parameters accept `name := expr` defaults (parsed as `PropertyEQ`), checked against DuckDB 2.0.1.

LATERAL forms, checked against DuckDB and Spark 4.2 (`tests/hardening/test_hardening_lateral.py`):

- `FROM` or `JOIN LATERAL EXPLODE(..)` (also `POSEXPLODE`, `INLINE`) writes one join for DuckDB and Presto. sqlglot
  writes `CROSS JOIN  CROSS JOIN UNNEST`.
- `LATERAL EXPLODE_OUTER` / `POSEXPLODE_OUTER` in a comma, `CROSS` or `ON TRUE` join become `LEFT JOIN .. ON TRUE`
  for DuckDB and Trino, and another `ON` condition of such a join moves to `WHERE`. Where that would change rows
  (`USING`, `SEMI`, a later `RIGHT` or `FULL` join) it is an `UnsupportedError`. Presto has no such join and reports
  the dropped rows as unsupported.
- `LATERAL POSEXPLODE(..)` without column aliases transpiles, as `pos` and `col`. sqlglot raises `IndexError` for
  `AS p` and, without an alias, drops `pos` (still so towards Presto).
- The `POSEXPLODE` subquery keeps its alias when the query reads `alias.column` or when it is joined, and
  `FROM POSEXPLODE(..) AS p` keeps `p` for DuckDB, also next to other tables.
- `range(3) AS t(i)` towards Databricks and Presto stays `AS t(i)`. sqlglot writes `AS _u(t)`, which loses `i`.
  sqlglot's form stays where the statement reads any column named `t`, in any scope (PostgreSQL's whole row is one),
  and towards BigQuery also where `i` already names another source. Spark, Spark 2 and Hive still
  write the alias inside the call, `EXPLODE(.., t(i))`, which no engine accepts (as sqlglot does).
- The optimizer leaves a correlated subquery in a `SELECT` without `FROM`. sqlglot writes `SELECT .. LEFT JOIN ..`.

Found by fuzzing and checked against DuckDB (`tests/hardening/test_hardening_fuzz.py`, long runs: `just fuzz`). No
`FIXES` entry:

- A minus or `~` in front of another keeps them apart: `-~x` and `~~x` are one operator (`~~` is `LIKE`).
- The `AND` or `OR` that `simplify` writes for `BETWEEN` and `DATE_TRUNC` is parenthesized under a comparison:
  `(x IS NULL) = y BETWEEN a AND b` returned other rows.
- `ASOF JOIN .. USING (a, b)` qualifies to `a = a AND b >= b`: the last column is the inequality.
- The executor raises on `QUALIFY` and `TABLESAMPLE` instead of ignoring them, and applies a `HAVING` of a query
  without `GROUP BY` or a projected aggregate (an error if it reads a column outside an aggregate).
- Alias expansion that multiplies the query (`a + a AS b, b + b AS c, ..`) stops with "the tree is too large".

Wrong rows, checked against DuckDB (`tests/hardening/test_hardening_wrong_results.py`). sqlglot shares all of
them unless said otherwise. No `FIXES` entry:

- A constant moves across a comparison only for exact types: `f + 0.2 = 0.3` is not `f = 0.1`. With an integer or
  decimal type any constant moves; with an unknown type only integer constants do (sqlglot's tests pin `x + 1 = 3`),
  so an untyped float column can still be rounded differently. A float never moves, also in `WHERE`
  (`pushdown_predicates` moves nothing: it runs before types are known). A literal with an exponent (`1e-2`) is a
  float there as well. `dc / 3` of a decimal is a `DOUBLE`, so
  no decimal is trusted in a statement that divides.
- Constants of a chain are not regrouped over a float (`d + 0.1 + 0.2`), or over an unknown type when one is not
  an integer. sqlglot types `DOUBLE * DECIMAL` as `DECIMAL`, engines as `DOUBLE`: a decimal in a statement with a
  float counts as one.
- A literal with an exponent is not folded (`1e0 * 2`, `1e0 / 0.5`): sqlglot folds it in decimal arithmetic into the integer `2`, and `2 / 3` is then `0` in PostgreSQL.
- `a * (b * c)` and `a + (b + c)` keep their parentheses where an operand is a float, which rounds by grouping,
  or `c` has a wider type than `a` and `b`, so that `a * b` can overflow. sqlglot drops them for every product and
  every numeric sum. Where no type is known they are dropped as there.
- A folded decimal has no exponent: engines read sqlglot's `1E-7` for `0.000001 * 0.1` as a float.
- `canonicalize` keeps the cast of a number literal: sqlglot types `0.3` as `DOUBLE` and drops
  `CAST(0.3 AS DOUBLE)`, engines read a decimal; `ti + CAST(3 AS INT)` widens a `TINYINT` where `ti + 3` overflows.
- DuckDB reads `~a + b` as `~(a + b)`: the optimizer keeps the parentheses of `(~a) + b`. The parser still reads a
  written `~a + b` as `(~a) + b` and writes it back unchanged.
- A sort key that simplifies to a constant keeps its written form (`ORDER BY 1 + 1` is not the position `2`), and a
  subquery or CTE whose constant column the outer `ORDER BY` reads, also negated (`-s.p`), is not merged.
- DuckDB: `SELECT * FROM range(3)` (and `generate_series`) optimizes, keeping the column name; sqlglot raises
  `OptimizeError`. Any other star that cannot be expanded raises as in sqlglot, also over `range` next to a
  subquery or CTE.
- DuckDB: `1.5 / -0.2` is not folded. `/` of two decimals is a `DOUBLE`, the folded literal a `DECIMAL`, which
  rounds differently.
- [#9712](https://github.com/tobymao/sqlglot/issues/9712): `pushdown_predicates` leaves a predicate where it is if a
  subquery in it would capture a name in the source it moves into.
- [#9006](https://github.com/tobymao/sqlglot/issues/9006): a comma before a `RIGHT` or `FULL` join stays a comma,
  which binds looser than the join, and `merge_subqueries` does not merge one into a query with a further join which is no comma, or merge a filtered source joined by one.
  A `USING` after a comma reads the tables after that comma, sqlglot reads the first one which has the column.
- `optimize_joins` does not move a condition onto a comma join where the tables would then need each other
  (`x, y JOIN w ON y.a = w.a JOIN z ON w.a = z.a AND y.b = z.b`); sqlglot raises `Cycle error`.
- [#8910](https://github.com/tobymao/sqlglot/issues/8910): `optimize` keeps an unused `LEFT JOIN` on unique keys
  whose types the engine casts apart (`'1'` and `'01'` both equal `1`). Without a schema the types are unknown and
  the join goes, as in sqlglot.
- [#9129](https://github.com/tobymao/sqlglot/issues/9129): where `DISTINCT ON` or `QUALIFY` is emulated with a
  subquery, `ORDER BY`, `LIMIT`, `OFFSET` and the `DISTINCT` of a `QUALIFY` query apply outside it, and a
  `DISTINCT ON` key naming an output column or a position reads that column inside the window. A sort key which is
  not an output column (an aggregate, a window) is computed inside as a helper column and sorted by outside, and
  `DISTINCT ON` with `QUALIFY` filters before it picks the first rows. Without a limit the order is only repeated
  outside if every key is an output column, or one is a key of `DISTINCT ON`; sqlglot's tests pin the other
  outputs. Where one key cannot be read outside (a name which may be an alias or a column, a hidden column under
  `*` or `DISTINCT`), `ORDER BY`, `LIMIT` and `OFFSET` all stay inside, as in sqlglot, and a limit or a moved
  `DISTINCT` is reported. A name is an output's if both are quoted alike, or the quoted one is in lower case:
  `"K"` is not `k`.
  Where alias column names move into a query (SQLite), a sort or `DISTINCT ON` key naming an old column follows.
  A window cannot hold another, so where a `DISTINCT ON` or sort key is or names one, a query below computes it
  first. Under `SELECT *` it cannot, which is reported as unsupported.
- [#9605](https://github.com/tobymao/sqlglot/issues/9605): `lineage` follows a column of `UNION BY NAME` by its
  name, and knows the columns only the right operand has, also below other set operations. It still raises, as
  sqlglot's tests pin, where the query asked about has a narrower right operand which lacks a column of the left one.
- [#9717](https://github.com/tobymao/sqlglot/issues/9717): SQLite binds `||` tighter than arithmetic, so its output
  parenthesizes the operands it would take apart.
- SQLite binds `<` and `>` tighter than `=`, `IS`, `IN`, `LIKE`, `GLOB`, `MATCH`, `REGEXP` and `BETWEEN`, which
  group left to right ([lang_expr](https://www.sqlite.org/lang_expr.html)). sqlglot reads the predicates tighter:
  `5 < 3 LIKE 0` became `5 < (3 LIKE 0)`. SQLite text is grouped as SQLite groups it, with parentheses, so other
  dialects and SQLite itself read the same. Comparisons right after `ESCAPE` belong to the escape character.

A literal index between 0-based and 1-based dialects (`x[1]` of DuckDB, Postgres or Presto to Spark or Databricks,
and `x[0]` of Spark or Databricks back), where sqlglot shifts only what it sees to be a list:

- The type decides where it can be seen: through subscripts, casts, subqueries, CTEs, `UNNEST` and `VALUES`. A
  list is shifted, a map or struct is not.
- A column or field path of **unknown type** is read as a list and shifted, with a warning. A map with integer
  keys, a JSON value or a string is read wrongly then: give the schema (`optimize`) so its type is known. A chain
  `x[1][2]` is shifted at every level or at none.
- Left as written, with a warning: the result of a function of unknown type, and a chain with a computed or
  negative index.
- Not guessed: BigQuery and Hive as the target (`col[1]` pinned by sqlglot's tests), Hive as the source, and
  BigQuery as the source (`x[1]` stays `x[1]` in DuckDB and Presto, pinned by `test_duckdb.py::test_array_index`),
  so those do not round-trip.

## T-SQL statements and PostgreSQL continued strings

sqlglot keeps these as `Command` text or rejects them. A consumer looking for `Delete`, `Drop` or `TruncateTable`
must not lose one.

- T-SQL needs no `;`: each statement ends where its grammar ends, and the next starts there
  (<https://learn.microsoft.com/en-us/sql/t-sql/language-elements/transact-sql-syntax-conventions-transact-sql>).
  `parse()` and `statements()` read one token stream this way. A word which starts a statement is no alias, argument
  or name; quoted (`[if]`, `"end"`) it is never a keyword. The words are all of
  <https://learn.microsoft.com/en-us/sql/t-sql/statements/statements>; those which are not reserved (`COPY`, `GET`,
  `MOVE`, `RECEIVE`, `SEND`, `THROW`, ..) start one only before what their statement needs. Where a column or a name
  stands (after a `,`, an operator, `SELECT`, `WHERE`, `BY`, `THEN`, ..) none starts. After a `GO` line any
  statement may follow. One query, or `INSERT` or `UPDATE`, without any such word
  is read as before; two without a `;` are two statements.
- What stays `Command` text (`SET` options, `DECLARE .. CURSOR`, `ALTER PROCEDURE`, `DROP USER`, ..) ends at the
  next statement, so it swallows none. What cannot be read is a `ParseError`, never a guess. At `IGNORE` and `WARN`,
  which do not raise, such a script is one `Command` which keeps its text if it has an `IF`, a `WHILE` or a
  statement which changes or removes; any other is read leniently, as sqlglot reads it.
- `statements()` cuts at a `;` outside any `BEGIN .. END` or `CASE`, so one bad piece hides no later one. A
  procedure, function or trigger stays one piece up to its `GO`.
- T-SQL: `BEGIN .. END` is a `Block`; `BEGIN TRY .. END TRY BEGIN CATCH .. END CATCH` is a `Block` of two
  `Block`s. An empty one holds a `Semicolon`. A missing `END` is an error.
- T-SQL: an `IF` or `WHILE` body is one statement or a `BEGIN .. END` block, is written with `BEGIN` and `END`, and
  follows its condition without a `;`. One `;` may stand before `ELSE`
  (<https://learn.microsoft.com/en-us/sql/t-sql/language-elements/if-else-transact-sql>). sqlglot puts the statements
  which follow into the body.
  An `EXEC` after the condition starts the body (sqlglot reads it as the condition's alias).
- T-SQL: a trigger or an altered module is one `Command` up to its `GO`. With an `IF`, a `WHILE` or a destructive
  statement in it, the `Command` is its head (`CREATE TRIGGER .. AS`) and the body is read as the statements which
  follow, so none is hidden in text. These then look like statements of the batch: the head says whose they are.
- T-SQL: a `DELETE`, `DROP`, `TRUNCATE`, `ALTER TABLE` or `MERGE` keyword which ends up neither in its node nor as
  the start of its own `Command` is a `ParseError`. Dynamic SQL in strings stays a string.
- T-SQL: `label:`, `RETURN`, `BREAK`, `CONTINUE` and each statement which has no grammar here (`THROW`, `CLOSE`,
  `WAITFOR`, `KILL STATS JOB`, `EXECUTE AS`, `SET @x.modify(..)`, `CHECKPOINT`, `REVERT`, ..) are commands, not
  names. So is a statement with a `WITH` option which has no grammar here (`EXEC .. WITH RESULT SETS`,
  `GROUP BY .. WITH (DISTRIBUTED_AGG)`), and a call without `EXEC` at the start of a batch (`sp_who`). `PRINT` takes one expression. `FETCH` belongs to
  a query only after `OFFSET n ROWS`. `CREATE TABLE t (..)` takes a query only after `AS`.
- T-SQL: `SET @a += 1` and the other compound assignments are a `Set`, written `SET @a = @a + 1`
  (<https://learn.microsoft.com/en-us/sql/t-sql/language-elements/compound-operators-transact-sql>). sqlglot reads
  only `*=`, as `SET @a = * = 1`.
- T-SQL: `INSERT INTO t WITH (TABLOCK) ..` is a table hint; sqlglot reads a CTE or fails.
  `CREATE FUNCTION .. WITH RETURNS NULL ON NULL INPUT` keeps its `WITH` and its body.
- A row offset of `DELETE` or `UPDATE` (`LIMIT 1, 2`) has no `TOP`: T-SQL gets the unsupported message and the
  `LIMIT` as written, which it refuses.
- T-SQL: `EXEC ('..')` keeps its string (sqlglot writes `[..]`) and `INSERT INTO t EXEC p` is one statement.
- T-SQL: `DELETE`, `UPDATE` and `INSERT TOP (n) [PERCENT]` keep their `TOP`, which sqlglot writes `DELETE TOP AS _t0(..)`;
  other dialects get `LIMIT`, or the unsupported message, never nothing
  (<https://learn.microsoft.com/en-us/sql/t-sql/queries/top-transact-sql>). `INSERT .. DEFAULT VALUES` keeps its
  `DEFAULT VALUES`, also in T-SQL and with `OUTPUT`.
- T-SQL: `DELETE FROM t OUTPUT .. WHERE ..` is read and written in that order
  (<https://learn.microsoft.com/en-us/sql/t-sql/statements/delete-transact-sql>). sqlglot cannot read the `WHERE`
  there and writes `DELETE OUTPUT .. FROM t`, which SQL Server rejects.
- T-SQL: `IF (1 + 1) - 5 > 0 ..` is one condition: it goes on after its parentheses.
- A script whose parse stops early, as at a stray `ELSE`, is a `ParseError` (sqlglot drops the rest). A BigQuery
  script keeps such an `ELSE` as a `Command`.
- Still as sqlglot: `IF .. END; ELSE` is written with the `;`, and a CTE needs no `;` before its `WITH`, which SQL
  Server asks for.
- T-SQL: `PRIMARY KEY CLUSTERED` and `NONCLUSTERED` need no column list.
- PostgreSQL: `'a'`, a newline and `'b'` are one string `'ab'` (sqlglot writes `CONCAT`), also for `E'..'`.

## Comments and SQL the target rejects (issues #11 to #14)

sqlglot does the same as before these fixes in every case (`tests/hardening/test_hardening_transpile.py`).

- A comment on the `(` of a CTE, `IN`, `EXISTS`, `ARRAY`, `WITH` or set operation query moves to the query's first word
  instead of being lost. Still lost before `VALUES` and a `FROM` first query.
- A second pass writes what the first did (#24): a comment after `(` which opens a set operation belongs to its first
  `SELECT`, one between the last CTE and `SELECT`, `INSERT`,
  `UPDATE`, `DELETE` or `MERGE` to that statement, one before `,` follows the joined table, and those of
  `ARRAY[..]` and `{..}` are kept. `tests/hardening/test_hardening_comments.py` lists what still differs.
- A comment after a word of a set operator (`UNION ALL`, `EXCEPT DISTINCT`, `UNION BY NAME`) stays: after `ALL` or
  `BY NAME` it goes to the following `SELECT`, otherwise before the operator. On one line, the comment of the query
  after a bare or `DISTINCT` operator goes before the operator too, where the next read would put it.
- Other comments right after a keyword can still be lost, as in sqlglot: the second word of most phrases (`IS NOT`,
  `OR REPLACE`, `IF EXISTS`, `WITH ORDINALITY`), `AS`, `ON`, `THEN`, `ORDER BY` and similar words which make no node,
  and many brackets and commas.
- `CROSS JOIN .. ON|USING` is written as `JOIN .. ON|USING`, the same rows everywhere. It stays for MySQL, SQLite, Hive,
  Spark, Databricks, the default dialect and with Snowflake's `DIRECTED`. PostgreSQL 18 and DuckDB 2.0.1 reject it
  (<https://www.postgresql.org/docs/current/sql-select.html>), as does Snowflake
  (<https://docs.snowflake.com/en/sql-reference/constructs/join>); MySQL and Databricks document it
  (<https://dev.mysql.com/doc/refman/8.4/en/join.html>).
- PostgreSQL takes a field or an index only of a name or of parentheses, so `f(a).b` is `(F(a)).b` and an index of a
  call or cast is `(..)[1]` (<https://www.postgresql.org/docs/current/sql-expressions.html#FIELD-SELECTION>). Where
  the index is not known to be of a list, it stays and is unsupported: PostgreSQL would answer `NULL` for `(f(a))[0]`.
  Spark's `SPLIT` by a regular expression is `REGEXP_SPLIT_TO_ARRAY`, with a limit unsupported. Map functions are
  unsupported.
- PostgreSQL functions and procedures: `READS SQL DATA`, `MODIFIES SQL DATA`, `CONTAINS SQL` and `NO SQL` only
  describe the body and are dropped, `SQL SECURITY x` is `SECURITY x`, and Spark's `DETERMINISTIC` of a function which
  reads a table is `STABLE`, not `IMMUTABLE`. `LANGUAGE PYTHON|SCALA|JAVA|R` is unsupported.
  <https://www.postgresql.org/docs/current/sql-createfunction.html>,
  <https://www.postgresql.org/docs/current/xfunc-volatility.html>
- Time travel: Spark's `[FOR] VERSION|TIMESTAMP AS OF`, `FOR SYSTEM_VERSION|SYSTEM_TIME AS OF`, `t@v3` and
  `t@yyyyMMddHHmmssSSS` are DuckDB's `AT (VERSION|TIMESTAMP => ..)`, after the alias, and back
  (<https://docs.databricks.com/aws/en/delta/history>,
  <https://duckdb.org/docs/current/core_extensions/iceberg/iceberg_rest_catalogs#time-travel>). Other clauses, and any
  in PostgreSQL, are unsupported. The numbers of versions belong to the catalog, so a Delta version is not one of
  DuckLake.
- DuckDB: a star of a struct's field after a relation, `s.col.*`, is `UNNEST(s.col)`, unsupported where the name before
  the field is no source of the query (<https://duckdb.org/docs/current/sql/query_syntax/unnest>).
- A function the target cannot write stays a call, after the warning, instead of leaving a gap in the list around it.
  So do `a!b`, and a byte string, written `BYTE_STRING('..')` so that it fails.
- DuckDB: a SQL function parameter default is `:=`, and a `RETURN` query is parenthesized
  (<https://duckdb.org/docs/current/sql/statements/create_macro>).
- DuckDB: `EXPLODE(map) AS (k, v)`, `INLINE`, `INLINE_OUTER`, `EXPLODE_OUTER` of a map and `POSEXPLODE` of a map unnest
  one column each, in the select list, `FROM` and `LATERAL`. `POSEXPLODE_OUTER` in the select list is unsupported.
- PostgreSQL: a bare `GROUP BY ALL` becomes the positions of the columns without an aggregate, unsupported with `*`, a
  window, a subquery or a function that sqlglot does not know. `GROUP BY ALL a`, `ALL ROLLUP (..)`, `ALL CUBE (..)` and
  `ALL GROUPING SETS (..)` stay: they are PostgreSQL's own. A function body is `RETURN x`, without `AS`
  (<https://www.postgresql.org/docs/current/sql-createfunction.html>).
- PostgreSQL: its reserved words are quoted in lower case where they name a column, alias, table or parameter, not where
  they are syntax kept as a name (`GRANT .. TO CURRENT_USER`, `LIMIT ALL`)
  (<https://www.postgresql.org/docs/current/sql-keywords-appendix.html>).
- PostgreSQL: a table named like a value (`FROM current_date`, `FROM user`) is quoted, unless PostgreSQL or Redshift
  wrote it, where it is a call. An unqualified column named like one (`user`, `localtime`, `session_user`, ..) goes by
  what its source reads, and from PostgreSQL and Redshift stays as written:
  - A name to the source, as `localtime` to T-SQL or `session_user` to Snowflake: quoted.
  - A column first and otherwise the value, as `user` to Spark
    (<https://docs.databricks.com/aws/en/sql/language-manual/sql-ref-name-resolution>) and DuckDB: quoted where a
    column can have the name (a table is in scope, outer queries included), else it stays. PostgreSQL rejects the
    quoted form where no column has the name. A function parameter of the name wins in DuckDB, and is quoted, but not
    in Spark, whose `f(user STRING) RETURN user` returns the current user (run on Spark 4.3).
  - Only a value, being reserved: stays. MySQL (<https://dev.mysql.com/doc/refman/8.4/en/keywords.html>), Snowflake
    (<https://docs.snowflake.com/en/sql-reference/reserved-keywords>), T-SQL
    (<https://learn.microsoft.com/en-us/sql/t-sql/language-elements/reserved-keywords-transact-sql>), Trino
    (<https://trino.io/docs/current/language/reserved.html>), Presto
    (<https://prestodb.io/docs/current/language/reserved.html>), BigQuery and SQLite.
  - From any other dialect it stays and is reported as unsupported.
- PostgreSQL: unsupported are temporary functions, functions without `RETURNS` or `RETURN` table functions, `STRUCT` and
  `MAP` types, `LATERAL VIEW`, several aliases for one generator, `INLINE`, `POSEXPLODE` and `EXPLODE_OUTER`, `ORDER BY ALL`,
  `CREATE FUNCTION IF NOT EXISTS` and a parameter default which refers to a column (DuckDB too).
- DuckDB: unsupported are `EXPLODE_OUTER`, `POSEXPLODE_OUTER` and `INLINE_OUTER` outside the rewrites above, and
  `EXPLODE` of a map written out without aliases. A map in a column is not known to be one, and DuckDB rejects its
  `UNNEST`.

## Databricks, Spark, Snowflake and BigQuery statements from the vendor docs

sqlglot drops or changes text in these. Where only Spark is named, it holds for SQL written in Spark or Databricks;
a `PARSE_JSON`, `MAX_BY`, `TO_CHAR` or `COLLATE` of another source is written as sqlglot writes it.

- Snowflake `CREATE OR ALTER` stays; reading it as `OR REPLACE` would recreate the object and lose its data
  (<https://docs.snowflake.com/en/sql-reference/sql/create-or-alter>). A dialect without it (Spark and
  Databricks views included) keeps the text and reports it as unsupported.
- Spark `FROM STREAM t` is a stream, not a table `STREAM` aliased `t`
  (<https://docs.databricks.com/aws/en/sql/language-manual/sql-ref-syntax-qry-select-table-reference>).
- Spark `DESCRIBE FUNCTION` and `DESCRIBE SCHEMA` keep the object kind, without which a table is described
  (<https://spark.apache.org/docs/latest/sql-ref-syntax-aux-describe-function.html>).
- Spark keeps the count of `MAX_BY` and `MIN_BY`, `PARSE_JSON`, the format of `TO_CHAR` and the frequency of
  `PERCENTILE` (<https://docs.databricks.com/aws/en/sql/language-manual/functions/max_by>,
  <https://docs.databricks.com/aws/en/sql/language-manual/functions/parse_json>,
  <https://docs.databricks.com/aws/en/sql/language-manual/functions/to_char>,
  <https://docs.databricks.com/aws/en/sql/language-manual/functions/percentile>). A `TO_JSON` around a kept
  `PARSE_JSON` stays.
- `v:a` becomes `GET_JSON_OBJECT`, which reads a string, so a statement that uses it leaves its `PARSE_JSON` out.
  This works per statement, not per value: a view's `VARIANT` column read with `v:a` in a later statement fails on
  Spark (<https://docs.databricks.com/aws/en/sql/language-manual/functions/colonsign>).
- Spark `DATE_TRUNC(unit, ts)` with a column or parameter as unit keeps it instead of its name
  (<https://docs.databricks.com/aws/en/sql/language-manual/functions/date_trunc>).
- Spark writes a quoted collation as `COLLATE(x, 'name')`; its operator takes only a name
  (<https://docs.databricks.com/aws/en/sql/language-manual/functions/collate>).
- `VALUES 1, 2 AS t(a)` without parentheses: the alias names the table, not the last value
  (<https://spark.apache.org/docs/latest/sql-ref-syntax-qry-select-inline-table.html>).
- CTEs stay in their subqueries when two share a name, since moving them up would rebind the references
  (<https://spark.apache.org/docs/latest/sql-ref-syntax-qry-select-cte.html>).
- Spark `CREATE OR REPLACE TEMP TABLE .. AS` keeps `OR REPLACE` as a temporary view, and a temporary table
  which has a `USING` gets no second one.
- BigQuery: `|> SELECT DISTINCT` keeps `DISTINCT`
  (<https://cloud.google.com/bigquery/docs/reference/standard-sql/pipe-syntax>), `JSON_OBJECT(key, value)` reads
  two columns (<https://cloud.google.com/bigquery/docs/reference/standard-sql/json_functions>).
- Snowflake `ALTER VIEW .. SET SECURE` keeps `SECURE`, and `AS (expr) NOT NULL` is a virtual column which is not
  null, not the negation of `expr IS NULL` (<https://docs.snowflake.com/en/sql-reference/sql/create-table>).

## Statements from the engines' documentation and test suites

Found by running DuckDB's documentation and sqllogictest statements before and after duckdb to duckdb.

DuckDB, which sqlglot changes the result of or writes as SQL that DuckDB rejects:

- `date_trunc(part, ts)` with a column as the part reads the column, also for PostgreSQL (sqlglot writes `'PART'`).
  A bare name of a date part, as `month`, is still the unit. <https://duckdb.org/docs/current/sql/functions/date>
- `x::BIGINT ARRAY` at the end of the text is a list (sqlglot drops `ARRAY`).
  <https://duckdb.org/docs/current/sql/data_types/list>
- `time_bucket(i, t, 'A/B')` keeps the quoted time zone. `decode(blob, 'replace')` keeps its second argument.
  <https://duckdb.org/docs/current/sql/functions/timestamptz>,
  <https://duckdb.org/docs/current/sql/functions/blob>
- `reduce(list, lambda, initial)` keeps the lambda second.
  <https://duckdb.org/docs/current/sql/functions/lambda>

DuckDB statements which sqlglot rejects or cannot write back:

- `UPDATE .. SET a = DEFAULT`; `MERGE .. UPDATE BY NAME|BY POSITION` and `INSERT BY NAME|DEFAULT VALUES`.
  <https://duckdb.org/docs/current/sql/statements/merge_into>
- `ALTER TABLE t RENAME a TO b` without `COLUMN`. <https://duckdb.org/docs/current/sql/statements/alter_table>
- `WITH RECURSIVE t USING KEY (k, max(v))`. <https://duckdb.org/docs/current/sql/query_syntax/with>
- `PIVOT .. USING sum(x) * 100`. <https://duckdb.org/docs/current/sql/statements/pivot>
- `q.array[2]` subscripts the column, not an array constructor.

Other dialects:

- MySQL `VALUES ROW(1, 2), ROW(3, 4)` is two rows of two columns. <https://dev.mysql.com/doc/refman/8.4/en/values.html>
- MySQL `DATE_ADD('2030-12-31 23:59:59', INTERVAL 1 SECOND)` keeps the time of day in DuckDB, and a
  MySQL `%` format in `FROM_UNIXTIME(x, format)` is applied. <https://dev.mysql.com/doc/refman/8.4/en/date-and-time-functions.html>
- PostgreSQL 17 `random(min, max)` keeps both bounds; DuckDB rejects it instead of reading a seed.
  <https://www.postgresql.org/docs/current/functions-math.html>

- A generated pipe CTE skips the `__tmpN` names the statement reads; sqlglot's shadows such a table.

Pipe syntax operators apply in turn, checked against DuckDB with random chains
(`tests/hardening/test_hardening_pipe.py`). sqlglot adds each clause to the same `SELECT` where SQL runs
it at another place, so ferrosql starts a CTE there: after `LIMIT`, after a computed `SELECT`, before an
aggregate of ordered or distinct rows, before `UNPIVOT` of filtered rows. Also kept: `GROUP BY` of a pipe
`SELECT`, `GROUP BY ALL`, the order of `GROUP AND ORDER BY`, and the parentheses of a set operand with its
own `ORDER BY` or `LIMIT`. `PIVOT` and `UNPIVOT` after a `JOIN` take the joined rows; sqlglot pivots the
first table (two deviations). From Databricks and Spark, which still read `t.a` after `t` moved into a
CTE, the CTE's name stands there for the first table, and for a column the CTE lists (`SELECT u.w`); where
the column may not keep its name (a joined table, `t.*` after a join, a `RIGHT` or `FULL JOIN .. USING`)
it is reported as unsupported. A column named like the table wins and stays as written (a struct's field).
A sort without a `LIMIT` is dropped before a `JOIN` or `DISTINCT`, but kept where a `WHERE` before the
`JOIN` reads a column without its table.
A `GROUP BY` ordinal of a pipe `AGGREGATE` counts the input's columns
(<https://spark.apache.org/docs/latest/sql-pipe-syntax.html>), so it is DuckDB's `#1`, reported as unsupported
elsewhere. sqlglot groups by the constant.

Statements which sqlglot changes without a word, kept by ferrosql:

- A statement of the engine without a parser stays a `Command` instead of a column with an alias:
  DuckDB `CHECKPOINT db`, `UPDATE EXTENSIONS`, `EXPORT DATABASE`; PostgreSQL `REPACK`, `CLUSTER`, `CLOSE`; Databricks `APPLY CHANGES`,
  `FSCK`, `REPAIR`, `RESTORE`, `REORG`, `LIST`, `UNDROP`.
- Databricks: `ALTER TABLE .. SET EXTERNAL`, `TABLESAMPLE SYSTEM`, `BEGIN TRANSACTION` (a bare `BEGIN` opens a
  compound statement), `t@v1` and `t@<timestamp>` as `VERSION` / `TIMESTAMP AS OF`, a quoted argument name
  such as `` `databricks.connection` ``.
- DuckDB `COPY .. (ORDER_BY (a DESC))` keeps the direction.
- `postgres, version=19` keeps `LAG` / `LEAD .. IGNORE NULLS OVER`
  (<https://www.postgresql.org/docs/19/functions-window.html>). Without a version it is left out and reported, as
  earlier versions reject it.
- T-SQL `CURRENT_DATE` is `CAST(GETDATE() AS DATE)` where a `date` is certainly accepted: a column of the result,
  a comparison, a cast to text, `DATEADD` / `DATETRUNC` of days or more. There, days added to it or to a
  cast to `DATE` are `DATEADD`, also inside a difference, as a `date` has no `+` / `-`, and a difference of two such dates is `DATEDIFF`
  anywhere. Elsewhere it stays `GETDATE()`, a `datetime`, also where a query groups by it, after `DISTINCT`, and
  from Oracle, whose `CURRENT_DATE` has a time.
- Fabric `CLUSTER BY` of a table stays inside `WITH (..)`.
- Databricks adds no `USING` to a temporary table, which it rejects there. Temporary tables need Databricks Runtime
  18.1 or Databricks SQL, and dedicated clusters have none
  (<https://docs.databricks.com/aws/en/tables/temporary-tables>). So `CREATE TEMPORARY TABLE .. AS` stays a table where
  `databricks, version=18.1` or later is asked for, or no version and it is Databricks SQL, and is a temporary view
  otherwise, as in sqlglot. `ON COMMIT PRESERVE ROWS` is what either does anyway and is left out of a table;
  `IF NOT EXISTS` and `ON COMMIT DELETE ROWS` are reported as unsupported. Spark gets a temporary view as before.
- Databricks `INSERT .. REPLACE ON <condition>` (also `(query) [AS] alias`) and `INSERT WITH SCHEMA EVOLUTION`
  (<https://docs.databricks.com/aws/en/sql/language-manual/sql-ref-syntax-dml-insert-into>). To DuckDB and
  PostgreSQL, `REPLACE ON | USING | WHERE` and `INSERT OVERWRITE` are reported as unsupported.
- Databricks materialized views, streaming tables and tables with `SCHEDULE`, `TRIGGER ON UPDATE`,
  `REFRESH POLICY`, `DEFAULT COLLATION`, `WITH ROW FILTER` or `EXPECT .. ON VIOLATION`, and
  `CREATE FLOW .. AS INSERT INTO`, parse, so their tables are seen; these clauses are kept as their text and are
  reported as unsupported elsewhere. So is `FLOW INSERT BY NAME query`, which is kept as written.
  `REFRESH .. FULL | SYNC | ASYNC` keeps the word. Other flows (`AUTO CDC`, `ONCE`) stay a `Command`
  (<https://docs.databricks.com/aws/en/sql/language-manual/sql-ref-syntax-ddl-create-materialized-view>).
- Databricks column `MASK f [USING COLUMNS (..)]`, view `COPY *` / `NOCOPY *`, `UNSET TAG` and `DESCRIBE FLOW`
  parse (the last two as `Command`). Elsewhere a mask or a row filter is still written, so that the engine
  rejects it rather than showing what it hides, and reported as unsupported.
- Databricks `v:a?::INT`, `GEOMETRY(ANY)` / `GEOGRAPHY(ANY)` and a CTE's `MAX RECURSION LEVEL n` parse. Elsewhere the
  level is dropped with an unsupported warning: exceeding it is an error, not a shorter result.
- The `NEAREST .. BY` join is read for Databricks, and for DuckDB also with `EXACT` and without a count (1 in both).
  Written to Databricks it names `EXACT` or `APPROX`, as Databricks requires.
- Pipe operators which sqlglot rejects: `SET`, `DROP`, `RENAME`, `OFFSET`, `WINDOW`, `WITH`, `MATCH_RECOGNIZE`,
  `CALL`, `VALUES .. |>` and `UNION ALL TABLE u`, and for Databricks `|` in place of `|>` after `FROM t` or
  `TABLE t`. Databricks and Spark assign `SET` one column after the other, BigQuery all
  from the input. `* REPLACE` / `* RENAME` are reported as unsupported where the dialect lacks them.
  <https://docs.databricks.com/aws/en/sql/language-manual/sql-ref-syntax-qry-select-pipeop>
- DuckDB `CREATE TABLE t AS PIVOT ..` and `.. AS UNPIVOT ..` parse (sqlglot keeps them as a `Command`; DuckDB runs
  them). <https://duckdb.org/docs/current/sql/statements/pivot>
- A `PIVOT` whose lists of values make more than 4096 column names is parsed without them, as one with `IN (ANY)`:
  the names are a product of the lists, so 30 short lists took all memory (sqlglot expands them).

## Functions and indexes

Found by running DuckDB and Spark 4.3 (`tests/hardening/test_hardening_functions.py`); sqlglot writes what an engine
reads differently. No `FIXES` entry.

- A date truncated to a day or finer is the date: Spark's `TRUNC(d, 'DAY')` is NULL. `ISOWEEK` is `WEEK`; decades and
  coarser are reported as unsupported. <https://docs.databricks.com/aws/en/sql/language-manual/functions/trunc>
- The other way round, `trunc` and `date_trunc` with a unit Spark does not know (`trunc(d, 'dd')`, `'Q'` for either)
  are `CAST(NULL AS ..)` in DuckDB and PostgreSQL; `MM` and `yy` are spelled out. Plural units (`days`), which Spark
  does not know either, are written in the singular. <https://docs.databricks.com/aws/en/sql/language-manual/functions/date_trunc>
- A DuckDB negative list index counts from the end: `[10, 20][-1]` is `TRY_ELEMENT_AT(ARRAY(10, 20), -1)`
  (`ELEMENT_AT` for Spark 2). Only for a literal index on what is known to be a list, also behind a CTE or
  subquery: `l[-1]` of a column of unknown type stays, and fails in Spark. <https://docs.databricks.com/aws/en/sql/language-manual/functions/try_element_at>
- Fields of a date. Spark and Databricks `date_part('dow', d)` count from 1 on Sunday, and `dow_iso` is `ISODOW`;
  their `weekday(d)` counts from 0 on Monday and is `ISODOW(d) - 1`.
  Their `second` has a fraction, DuckDB's is whole. DuckDB's becomes `CAST(.. AS INT)`, unless an integer cast
  around it truncates anyway. Spark's is read from `microsecond` only where it reaches the result, a comparison
  or an integer cast; under `DIV`, another function, a subquery or a CTE it is DuckDB's
- `EXTRACT(EPOCH FROM x)` and `date_part('epoch', x)`, which Spark lacks, become `UNIX_MICROS(..) / 1000000`
  where `x` is certainly a date or a timestamp (a cast or a literal) and the value is used as it is; a date and a
  timestamp without a time zone are read as `TIMESTAMP_NTZ`, so that the session's zone does not move them.
  Anything else, a column of unknown type too, stays as written and is reported: Spark rejects it.
- A fraction cast to an integer: Spark and Databricks truncate, DuckDB and PostgreSQL round (a DECIMAL half
  away from zero, a DOUBLE half to even). `CAST`, `TRY_CAST`, `INT(x)` and `x::BIGINT` of a visibly fractional
  value become `CAST(TRUNC(x) AS INT)`, and DuckDB's become `ROUND` or `RINT`; what `ROUND`, `FLOOR`, `CEIL`
  or `TRUNC` without digits gives is whole. Spark's `rint` is `ROUND_EVEN(CAST(x AS DOUBLE), 0)`, and its `DIV`
  of fractions `CAST(TRUNC(a // b) AS BIGINT)`.
  Limits: a cast of an untyped fractional column (or function of unknown type) is left as it is, without a
  warning, so DuckDB rounds where Spark truncates. A schema solves it: `qualify` the tree and
  `annotate_types` it with the schema before writing it. So is a string such as `'12.75'`, which Spark rejects
  and DuckDB rounds. Towards Spark a cast of arithmetic with an operand of unknown type (`x * 2.5`) is left too.
  <https://docs.databricks.com/aws/en/sql/language-manual/functions/cast>
  <https://duckdb.org/docs/current/sql/data_types/typecasting>
- The index of a lambda, `(x, i) -> ..` in `filter` and `transform`, starts at 0 in Spark and Databricks and at 1 in
  DuckDB: `i` is read as `(i - 1)` or `(i + 1)`, and a subscript of the result is shifted. Under a subscript which
  is to be shifted this happens only for a list or a map known as such (also behind a CTE or subquery), and a
  direct `list[i]` stays. Of a column of unknown type the subscript stays as written, so a map keyed by the index
  is one off. <https://docs.databricks.com/aws/en/sql/language-manual/functions/transform>
- DuckDB `left(s, -n)` and `right(s, -n)` drop `n` characters (Spark: empty), and `substring(s, 0, n)` takes `n - 1`,
  as position 0 is before the string. Literal arguments only; the operand is written once
  (`REVERSE(SUBSTRING(REVERSE(s), n + 1))`), as these calls nest. <https://duckdb.org/docs/current/sql/functions/text>
- Smaller ones: `WITH ORDINALITY` towards BigQuery is reported (`WITH OFFSET` counts from 0); PostgreSQL `TO_CHAR`
  `Day` and `Dy`, also after `FM`, become `%A` and `%a` towards DuckDB (blank padding and upper case are reported); Databricks
  `last(x, true)` becomes `LAST(x) FILTER(WHERE NOT x IS NULL)`.
- Databricks generators read in `FROM` or `LATERAL` name their columns for DuckDB: `explode(a) AS t` is
  `UNNEST(a) AS t(col)` (a map: `key`, `value`); `explode_outer`, `inline`, and `inline_outer` in `FROM` or `LATERAL`
  are unnested too; `LATERAL VIEW inline_outer(..)` is not. The outer forms name the list twice, and are left
  where it holds a query, as is `last(x, true)`.
  <https://docs.databricks.com/aws/en/sql/language-manual/functions/explode>
- Backslash escapes a `LIKE` pattern by default in Spark, Databricks and PostgreSQL, not in DuckDB: a pattern with a
  literal or raw backslash gets `ESCAPE '\'` towards DuckDB, and DuckDB's own literals which are pattern text (also
  through `||`, `concat`, `CASE` and `coalesce`) have their backslashes doubled. What a column or another function
  gives is not handled. <https://docs.databricks.com/aws/en/sql/language-manual/functions/like>
- Spark and Databricks bind `<<`/`>>` above `&` above `^` above `|`; DuckDB and PostgreSQL read `&`, `|`, `<<` and `>>`
  from left to right. The source's grouping is parenthesized for another dialect; in chains of hundreds of
  operators not all of it, which is reported.
  <https://docs.databricks.com/aws/en/sql/language-manual/sql-ref-functions-builtin#operator-precedence>

sqlglot's tests pin the `TRUNC(x, 'DAY')` and the copied lambda index, so `tests/conformance/deviations.json` lists both.

## 1.0.0: `ARRAY_ANY` and optimizer correctness

- `ARRAY_ANY(arr, x -> pred)` returns `FALSE` for an empty array in DuckDB, Spark, Trino (`ANY_MATCH`) and
  sqlglot's own Python executor; sqlglot's generated `ARRAY_SIZE(arr) = 0 OR ARRAY_SIZE(FILTER(...)) <> 0`
  wrongly returned `TRUE`. Removed the `ARRAY_SIZE(arr) = 0 OR` branch in `arrayany_sql` and recorded the
  11 pinned cases in `tests/conformance/deviations.json`.
- Fixed optimizer bugs across `eliminate_joins`, `merge_subqueries`, `eliminate_subqueries`, `eliminate_ctes`,
  `optimize_joins`, `unnest_subqueries`, and `simplify` (verified against DuckDB in
  `tests/hardening/test_hardening_wrong_results.py` and `tests/hardening/test_hardening_engine.py`):
  - Track `SEMI`/`ANTI` join sources across `Scope::rename_source`, `merge_ctes`, `eliminate_cte`,
    `eliminate_ctes`, and exclude `SEMI`/`ANTI` joins and duplicate aliases from join reordering.
  - Do not eliminate joins on `GROUPING SETS`/`ROLLUP`/`CUBE`/`TOTALS`/`ALL`, `UDTF`/`ExplodingGenerateSeries`,
    `LIMIT 1 PERCENT`/`WITH TIES`, or `ANY`/`ALL` join predicates.
  - Do not hoist correlated derived tables out of their enclosing scope in `eliminate_subqueries`, and propagate
    `recursive` from nested `WITH` clauses.
  - Guard `Sub` equality rewriting for non-exact floating arithmetic and skip `CASE` rewriting for
    nondeterministic or subquery discriminants.
  - Wrap `unnest_subqueries` when unnesting `HAVING` without `GROUP BY`, `QUALIFY`, `Window`, `UDTF`, or
    complex `GROUP BY` clauses; resolve `on_clause` from the subquery `select`.
- Wave 1 comment fixes (verified in `tests/hardening/test_hardening_comments.py`): preserve comments across `.`
  and `::`, avoid duplicating comments in simulated `ORDER BY ... NULLS LAST` `CASE WHEN ... IS NULL`, and
  keep comments stable around `WITH x /* a */ AS`, `MASK`, and T-SQL `SWITCH TO`.

## 1.0.2: Databricks -> DuckDB execution parity (#43–#46)

Verified against `duckdb 2.0.1` (`tests/hardening/test_hardening_databricks_to_duckdb.py`). All fixes below apply
when writing `duckdb` (gated on Databricks/Spark input where DuckDB or Snowflake expects a different contract):

- **Broken SQL (#46)**:
  - `MAP_CONTAINS_KEY(map, key)` emits `ARRAY_CONTAINS(MAP_KEYS(map), key)` instead of swapping its arguments.
  - `UNIX_TIMESTAMP(ts)` on a temporal value emits `EPOCH(ts)` directly instead of wrapping it in `STRPTIME`.
  - 2-arg `REPLACE(str, search)` emits `REPLACE(str, search, '')`.
  - 3-arg `SPLIT(str, regex, limit)`: emits `STR_SPLIT_REGEX(str, regex)` for literal `limit <= 0`, otherwise
    reports unsupported instead of passing an integer limit as DuckDB's regex-options string.
  - `SIZE(map)` emits `CARDINALITY(map)` when the argument is known to be a map.
  - `TRY_ADD`, `TRY_MULTIPLY`, `TRY_SUBTRACT`, and `FROM_JSON` with a Spark DDL schema report unsupported.
- **Silent wrong results (#45)**:
  - `FROM_UTC_TIMESTAMP(ts, tz)` emits `(CAST(ts AS TIMESTAMP) AT TIME ZONE 'UTC') AT TIME ZONE tz` and
    `TO_UTC_TIMESTAMP(ts, tz)` emits `CAST(ts AS TIMESTAMP) AT TIME ZONE tz AT TIME ZONE 'UTC'`, avoiding
    session-timezone shifts on naive timestamps.
  - `DATE_FORMAT(d, 'u')` translates unquoted Java ISO day-of-week `'u'` to `'%u'`.
  - `ARRAY_POSITION(arr, val)` returns `0` when absent and neither argument is `NULL`.
- **Missing translations and warnings (#43, #44)**:
  - Translates `GET` (0-based), `TRY_TO_DATE`, `TRY_TO_TIMESTAMP`, `ARRAY_UNION`, `ARRAYS_OVERLAP`, `ARRAY_REPEAT`,
    `FORALL` (3-valued logic), `ZIP_WITH`, `ISNULL`, `NANVL`, `ZEROIFNULL`, `REGEXP`, `REGEXP_SUBSTR` (2-arg),
    `TIMESTAMP_MILLIS`, `TIMESTAMP_MICROS`, `TIMESTAMP_SECONDS`, `TRY_PARSE_JSON`, `MAP_FILTER`, `TRANSFORM_KEYS`,
    `TRANSFORM_VALUES`, `PMOD`, `POSITIVE`, `NEGATIVE`, `ELT`, `FIELD`, and `SUBSTRING_INDEX`.
  - Emits unsupported warnings for `XXHASH64`, `VARIANT_GET`, `TRY_VARIANT_GET`, `IS_VARIANT_NULL`,
    `SCHEMA_OF_VARIANT`, `VARIANT_EXPLODE`, `VARIANT_EXPLODE_OUTER`, `TO_VARIANT_OBJECT`, `FORMAT_NUMBER`,
    `BROUND`, `STR_TO_MAP`, `MONOTONICALLY_INCREASING_ID`, `TRY_TO_NUMBER`, `SCHEMA_OF_JSON`,
    `TRY_MAKE_TIMESTAMP`, `TRY_MAKE_TIMESTAMP_NTZ`, `TRY_MAKE_TIMESTAMP_LTZ`, `TRY_MAKE_INTERVAL`, and
    `WINDOW_TIME`.
- **Temporal & timezone fixes (#54)**:
  - `TIMESTAMP_SECONDS(x)`, `TIMESTAMP_MILLIS(x)`, and `TIMESTAMP_MICROS(x)` all return `TIMESTAMPTZ`
    (`TO_TIMESTAMP`, `EPOCH_MS(CAST(... AS BIGINT)) AT TIME ZONE 'UTC'`, `MAKE_TIMESTAMP(CAST(... AS BIGINT)) AT TIME ZONE 'UTC'`).
  - `DATE_FROM_UNIX_DATE(n)` emits `CAST('1970-01-01' AS DATE) + CAST(n AS INT)` so DuckDB returns `DATE`.
  - `TO_UNIX_TIMESTAMP` parses default/Java formats like `UNIX_TIMESTAMP`; `DATE_PART`/`DATEPART`/`WEEKDAY` no longer emit spurious Spark time-window warnings and support `YEAROFWEEK` / `QTR`.
  - 7-arg `MAKE_TIMESTAMP(..., tz)` binds arg 7 to `zone`; translates `MAKE_TIMESTAMP_NTZ`, `MAKE_TIMESTAMP_LTZ`,
    `TO_TIMESTAMP_NTZ`, `TO_TIMESTAMP_LTZ`, `MAKE_DT_INTERVAL`, `MAKE_YM_INTERVAL`, `TIME_TRUNC`, `TIMEDIFF`, and
    `CURRENT_TIMEZONE()` (`CURRENT_SETTING('TimeZone')`).
  - 3-arg `DATEDIFF`/`DATE_DIFF` emits whole-unit `DATE_SUB` without truncating timestamps to `DATE`, and strips `SQL_TSI_*` prefixes on `DATEDIFF`/`TIMESTAMPDIFF`/`TIMESTAMPADD`.
  - Normalizes `'Z'`/`'z'` → `'UTC'` and `^(?:UTC)?([+-])` → `GMT$1` in `FROM_UTC_TIMESTAMP`, `TO_UTC_TIMESTAMP`,
    `CONVERT_TIMEZONE`, `MAKE_TIMESTAMP`, and `MAKE_TIMESTAMP_LTZ`; 2-arg `CONVERT_TIMEZONE` casts its timestamp to `TIMESTAMPTZ`.
  - `DAYNAME`/`MONTHNAME` emit 3-letter names (`%a`/`%b`), `UNIX_SECONDS` floors before casting to `BIGINT`,
    `ADD_MONTHS` preserves end-of-month and casts to `DATE`, `TIME_BUCKET` defaults origin to `1970-01-01`,
    invalid literal `NEXT_DAY` weekdays return `CAST(NULL AS DATE)`, and Spark Java format strings unwrap `'...'` literals and map `uuuu`, `u`, `DDD`, `w`, `ww`.

## Issues #60–#62: Spark/Databricks `IDENTIFIER({param})`, `LATERAL VIEW STACK`, and `COUNT_IF`

- **#60**: Spark/Databricks DDL accepts `{name}` parameter placeholders inside `IDENTIFIER({name})` alongside `:name`.
- **#61**: `LATERAL VIEW [OUTER] STACK(n, ...)` transpiles to DuckDB `CROSS JOIN LATERAL (VALUES ...) AS alias(col0, ...)` / `LEFT JOIN LATERAL ... ON TRUE` (padding short trailing rows with `NULL`, defaulting column names to `col0`, `col1`, ...; reporting unsupported for non-constant `n` or empty args).
- **#62**: Spark/Databricks `COUNT_IF(cond)` transpiles to DuckDB `COUNT(*) FILTER(WHERE cond)` (combining any outer `FILTER(WHERE ...)` with `AND`) so all-`NULL` and empty inputs return `0` instead of `NULL`. Snowflake and DuckDB `COUNT_IF` keep their existing output.

## Temporal & semantic parity (`spark2`, `MAKE_INTERVAL`, `MONTHS_BETWEEN`, ANSI `IntervalSpan`)

- `Parser::note_spark` now tags `spark2` alongside `spark` and `databricks` so `spark2 -> duckdb` inherits the same semantic fixes.
- `MAKE_INTERVAL` preserves keyword-argument unit names (`years => 1, days => 2` -> `INTERVAL '1 year 2 day'`), and DuckDB emits `INTERVAL (<expr>) <UNIT>` sums when arguments are non-literal expressions.
- `MONTHS_BETWEEN` honors Spark/Databricks `roundOff` (default `TRUE` rounds to 8 decimals via `ROUND(..., 8)`, `FALSE` keeps full precision, dynamic flag uses `CASE WHEN`).
- ANSI `INTERVAL '...' <UNIT1> TO <UNIT2>` literals (`YEAR TO MONTH`, `DAY TO HOUR`, `DAY TO MINUTE`, `DAY TO SECOND`, `HOUR TO MINUTE`, `HOUR TO SECOND`, `MINUTE TO SECOND`, including signed values and fractional seconds) translate to DuckDB multi-part `INTERVAL` literals (reporting unsupported for non-literal or malformed spans).

