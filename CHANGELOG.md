# Changelog

## 1.1.0

- **Apache DataFusion dialect (`#68`):** Added first-class `datafusion` dialect support (inheriting from PostgreSQL with DataFusion 56-verified Arrow-aligned types, `^` bitwise XOR / `POWER`, `STRUCT<...>` / `NAMED_STRUCT`, `MAKE_ARRAY`, `LIST_PREPEND`, `ARRAY_*` / `ARRAY_REMOVE_ALL`, `APPROX_DISTINCT`, `MEDIAN`, `TRY_CAST`, `ARROW_TYPEOF`, `UUID()`, `LIMIT`, `QUALIFY`, `COUNT(*) FILTER (WHERE ...)`, `SELECT * EXCEPT (...)`, `STORED AS` for `CREATE EXTERNAL TABLE`, chrono `strftime` formatting, `TO_TIMESTAMP_{SECONDS,MILLIS,MICROS,NANOS}`, `FROM_UNIXTIME`/`TO_UNIXTIME`, and `DATE_DIFF`/`TS_OR_DS_DIFF` with rounded millisecond/microsecond diffs), Rust tests, typing stubs, and live DataFusion `56.0.0` vs DuckDB differential tests in CI.
- **Performance (`#64`):** Reached **20x+ vs `sqlglot[c]`** across all six operations (Tokenize 20x, Parse 28x, Generate 20x, Transpile 37x, Optimize 20x, Lineage 20x — 33x–144x vs pure-Python `sqlglot` on Apple M2 PGO release builds) via SWAR tokenization, `TokenTable`/flag fast paths, streaming `PushKind` generation, lazy `CompactTree`/schema/scope indexing, bare `DType` caching, expanded PGO training, and dropping the `recursive` crate (down to 4 external dependencies). Refreshed benchmarks in `README.md` and `book/src/performance.md`.
- **Lineage, analysis & MCP (`#58`, `#59`, `#63`, PR `#65`):**
  - Reported ambiguous qualified stars (`Ambiguous` gap with candidate sources preserved) instead of silently picking one side (`#58`).
  - Allowed MCP `optimize` to tolerate unresolved `__*` framework metadata columns on internal SQL-defined tables consistently with `check`, and added 1-indexed `line`/`col` fields to `CheckDiagnostic` (`#59`).
  - Fixed the notebook scanner so SQL column names like `.sql` inside multiline `spark.sql("""...""")` strings no longer trigger false-positive dynamic-SQL gaps (`#63`).
- **Databricks / Spark → DuckDB parity (`#60`, `#61`, `#62`, PR `#65`, PR `#66`):**
  - Parsed Spark SQL `{param}` placeholders inside `IDENTIFIER({param})` in DDL (`#60`).
  - Transpiled `LATERAL VIEW [OUTER] STACK(n, ...)` to DuckDB `CROSS`/`LEFT JOIN LATERAL (VALUES ...)` with `NULL`-padded trailing rows and default `col0..` names (`#61`).
  - Transpiled Spark/Databricks `COUNT_IF(cond)` to DuckDB `COUNT(*) FILTER(WHERE cond)` (merging outer `FILTER` clauses with `AND`) so all-`NULL` and empty inputs return `0` instead of `NULL` (`#62`).
  - Extended Spark semantic tagging (`Parser::note_spark`) to `spark2`, preserved `MAKE_INTERVAL` keyword-argument unit names and DuckDB non-literal `INTERVAL (<expr>) <UNIT>` sums, honored `MONTHS_BETWEEN` `roundOff` (default `TRUE` → `ROUND(..., 8)`, `FALSE` unrounded, dynamic flag via `CASE WHEN`), and added DuckDB translation for all 7 ANSI `INTERVAL '...' <UNIT1> TO <UNIT2>` spans (reducing tracked open Databricks→DuckDB ablation losses from 93 to 91).
- **Quality gates & test suites (`#66`):**
  - Added multi-engine differential execution tests (DuckDB, SQLite, and PostgreSQL 17 CI service job `semantics/postgres-diff`), deterministic metamorphic property tests, nightly fuzz CI (`.github/workflows/fuzz.yml`), and a synthetic multi-file warehouse fixture corpus for `ferrosql-lineage`.

## 1.0.3

- **Coding-agent plugin skills (`#51`, PR `#52`):** Added four focused skills under `plugin/skills/` (`impact-analysis`, `sql-audit`, `transpile-sql`, `setup-lineage-meta`), refined `optimize-sql` with sibling cross-references, updated `plugin/README.md`, `README.md`, and `book/src/lineage-app.md`, and added plugin manifest/skill hardening tests.
- **Lineage & MCP fixes (`#53`, `#55`, `#56`):**
  - Treated external `source` and incomplete schemas as open in MCP `optimize` (`graph.check_schemas()`, empty column list when `!complete`, `validate_qualify_columns = false`, skipping `PushdownProjections` on unqualified/star queries) so valid queries over external tables no longer fail with `Unknown column` or drop columns on `SELECT *` (`#53`).
  - Aligned MCP `check` / HTTP `/api/check` with CLI `ferrosql check --names` to ignore `__*` framework columns by default when no explicit `[_columns]` override is configured in `lineage.meta.*`, and restricted CLI's `__*` suppression to `unknown_column` (`#55`).
  - Prevented unqualified write targets such as `CREATE VIEW tables` from matching qualified/system tables like `information_schema.tables` in `write_gaps`, temp-view shadowing, and system-table cross-mentions (`#56`).
- **Databricks/Spark → DuckDB temporal fixes (`#54`):**
  - Translated `TIMESTAMP_MICROS` and unified `TIMESTAMP_SECONDS`, `TIMESTAMP_MILLIS`, and `TIMESTAMP_MICROS` to return `TIMESTAMPTZ`; fixed `DATE_FROM_UNIX_DATE` to return `DATE`.
  - Fixed `TO_UNIX_TIMESTAMP` default/Java format parsing, removed spurious `"Spark's time windows are not supported"` warnings on `DATE_PART`/`DATEPART`/`WEEKDAY` (adding `YEAROFWEEK` and `QTR`), fixed 7-arg `MAKE_TIMESTAMP(..., tz)`, and added translations for `MAKE_TIMESTAMP_NTZ`, `MAKE_TIMESTAMP_LTZ`, `TO_TIMESTAMP_NTZ`, `TO_TIMESTAMP_LTZ`, `MAKE_DT_INTERVAL`, `MAKE_YM_INTERVAL`, `TIME_TRUNC`, `TIMEDIFF`, and `CURRENT_TIMEZONE()`.
  - Fixed 3-arg `DATEDIFF`/`DATE_DIFF` (whole units, no date truncation in Spark), `SQL_TSI_*` units, timezone offset normalization (`'Z'`, `'+02:00'`, `'UTC+05:30'`), 2-arg `CONVERT_TIMEZONE`, 3-letter `DAYNAME`/`MONTHNAME`, `UNIX_SECONDS` flooring, `ADD_MONTHS` end-of-month preservation and `DATE` return type, `TIME_BUCKET` default `1970-01-01` origin, invalid literal `NEXT_DAY` weekdays, and Java format strings (quoted literals, `uuuu`, `u`, `DDD`, `w`, `ww`).
  - Emitted unsupported warnings for `TRY_MAKE_TIMESTAMP`, `TRY_MAKE_TIMESTAMP_NTZ`, `TRY_MAKE_TIMESTAMP_LTZ`, `TRY_MAKE_INTERVAL`, and `WINDOW_TIME`.

## 1.0.2

Bugfix release resolving issues `#38`–`#41` and `#43`–`#48` (also supersedes `1.0.1`, whose `macos-arm64` wheel runner was cancelled by GitHub):

- **Formatter (`#38`):** Preserved leading indentation on `-- fmt: off` / `-- fmt: on` directive lines in both `default` and `sqlfmt` styles, including script-level directives.
- **Lineage MCP schema & `SELECT *` (`#39`, `#41`):**
  - Preserved 1-part, 2-part, 3-part, and dotted URI table schemas together via a quote- and URI-aware `split_table_id` helper and `LineageSchemaHost`.
  - Skipped star-free-only `PushdownProjections` in MCP `optimize` when unexpanded `SELECT *` remains over external/incomplete schemas.
- **CLI ergonomics (`#40`):** Added `-V` / `--version` to `ferrosql` and stdin (`-`) support to `ferrosql check` (including `--names --schema`, UTF-8 checks, and 10 MiB cap).
- **sqlglot drop-in compatibility (`#47`, `#48`):**
  - Accepted case-insensitive string values for `error_level` and `unsupported_level` alongside `ErrorLevel` enum members (and widened type stubs).
  - Ported `Generator.EXPRESSIONS_WITHOUT_NESTED_CTES` for custom dialects so subclasses such as `CustomDialect(Databricks)` hoist nested CTEs out of `UNION` / `INSERT`.
- **Databricks → DuckDB transpilation (`#43`–`#46`):**
  - Fixed `MAP_CONTAINS_KEY` swapped args, `UNIX_TIMESTAMP` on temporal values, 2-arg `REPLACE`, 3-arg `SPLIT` with `limit <= 0` (and unsupported warning otherwise), `SIZE(map)` via `CARDINALITY`, and unsupported warnings for `TRY_ADD`/`TRY_MULTIPLY`/`TRY_SUBTRACT` and Spark DDL `FROM_JSON` (`#46`).
  - Fixed session-TZ shifts in `FROM_UTC_TIMESTAMP` / `TO_UTC_TIMESTAMP`, Java ISO day-of-week `'u'` in `DATE_FORMAT`, and `ARRAY_POSITION` returning `0` instead of `NULL` when absent (`#45`).
  - Translated `GET`, `TRY_TO_DATE`, `TRY_TO_TIMESTAMP`, `ARRAY_UNION`, `ARRAYS_OVERLAP`, `ARRAY_REPEAT`, `FORALL`, `ZIP_WITH`, `ISNULL`, `NANVL`, `ZEROIFNULL`, `REGEXP`, `REGEXP_SUBSTR` (2-arg), `TIMESTAMP_MILLIS`, `TIMESTAMP_SECONDS`, `TRY_PARSE_JSON`, `MAP_FILTER`, `TRANSFORM_KEYS`, `TRANSFORM_VALUES`, `PMOD`, `POSITIVE`, `NEGATIVE`, `ELT`, `FIELD`, and `SUBSTRING_INDEX`, and emitted unsupported warnings for Databricks-only functions without DuckDB equivalents (`#43`, `#44`).

## 1.0.1

Bugfix release for `ferrosql-lineage` MCP and coding-agent plugin bundles:

- **MCP workspace root resolution (`#27`):**
  - Made `[folder]` optional in `ferrosql lineage mcp [folder] [--dialect NAME]`.
  - When `[folder]` is omitted or `.`, the server completes the MCP `initialize` handshake first (deferring the initial folder scan until `notifications/initialized` or the first folder-backed tool call), resolves the workspace folder from MCP `roots/list` (handling `file://`, `localhost`, percent-encoding, and Windows drive URIs with a 5-second timeout), refreshes on `notifications/roots/list_changed`, and falls back to `cwd` when the client does not advertise `capabilities.roots`.
  - Kept `transpile` independent of the folder scan.
- **MCP `reload` tool (`#30`):**
  - Added a `reload` MCP tool matching `POST /api/reload` that rescans the workspace folder (re-resolving `roots/list` in auto mode), refreshes lineage, schema, optimizer, and duplicate caches atomically, returns `{ folder, dialect, files, tables, columns, unresolved, errors, seconds }`, and rejects concurrent reloads cleanly.
- **Unpinned plugin `uvx` invocations (`#28`):**
  - Removed hardcoded `ferrosql@<version>` pins from `plugin/mcp_config.json`, `.claude-plugin/plugin.json`, `.codex-plugin/mcp.json`, and `README.md` so plugin installs from `main` always resolve against published PyPI releases.
  - Updated `tests/test_release_files.py` and `docs/RELEASING.md` to enforce unpinned `uvx` invocations and manifest version parity.
- **Antigravity plugin bundle (`#29`):**
  - Moved the Antigravity plugin manifest and MCP config into `plugin/` (`plugin/plugin.json`, `plugin/mcp_config.json`, `plugin/README.md`) with a square icon at `plugin/assets/logo.svg`, and removed root `plugin.json` and `mcp_config.json` so `agy plugin validate --strict plugin` passes with 0 errors and 0 warnings.
  - Updated Antigravity install instructions in `README.md` and `book/src/lineage-app.md`, and updated `plugin/skills/optimize-sql/SKILL.md` to mention `reload`.
- **Clean JSON error strings (`#31`):**
  - Stripped ANSI escape sequences (CSI, OSC, 2-byte escapes) from error strings returned in lineage tables, `summary.error_tables`, `check`, `optimize`, `transpile`, usage analysis, and notebook scan gaps.
- **`used_by_unknown` ordering (`#32`):**
  - Placed table/column-specific unknowns (failed direct readers, unlinked callers, hooks naming the table, and notebooks reading the table) strictly before repo-wide `error_tables` and `notebook_gaps` so the 64-entry `lineage` cap no longer buries table-specific unknowns.
- **Scoped UDF tainting (`#33`):**
  - Added `udf_taint` analysis so calling a table-reading SQL UDF in one projection taints only that output column (and its downstream consumers) instead of every pass-through column in the file; calls inside `WHERE`/`JOIN`/`GROUP BY`/`HAVING`/`QUALIFY`/`WINDOW`/`ORDER BY`/`LIMIT`/`LATERAL` still taint the whole query.
- **Framework-injected metadata columns (`#34`):**
  - Added `[_columns]` support in `lineage.meta.toml` and `lineage.meta.json` (with case-insensitive `*`/`?` glob patterns such as `"transf.scd2_*" = ["__is_current", "__valid_from"]`) so `check` and column lineage recognize framework-added metadata columns without false-positive `unknown_column` errors.
- **`duplicates` truncation flag and empty `.sql` files (`#35`):**
  - Added `sql_truncated` boolean to MCP `duplicates` groups when SQL is truncated at 2,048 bytes.
  - Skipped empty and comment-only `.sql` files so they no longer count as `parse_errors` or set `coverage.complete = false`.
- **`summary` gap lists (`#36`):**
  - Exposed paginated `write_gaps` and `hook_files` lists on `summary` alongside `error_tables`, `ambiguous_names`, and `notebook_gaps`.
- **Notebook scanner fixes (`#37`):**
  - Parsed static SQL literals passed to PySpark 3.4+ parameterized `spark.sql("...", **kwargs)`, emitting a gap only when a table name itself contains a dynamic placeholder.
  - Ignored `DeltaTable.isDeltaTable(spark, ...)` existence checks and deduplicated unresolved notebook gaps to one entry per source line.

## 1.0.0

First stable production release: API stability declared (`Development Status :: 5 - Production/Stable`).

- **Formatter (`#20`):**
  - Added `style="sqlfmt"` (`Options::sqlfmt()`, CLI `--style sqlfmt`) matching `shandy-sqlfmt` defaults
    (`indent=4`, `width=88`, `keyword_case="lower"`): lowercases function names and type names while
    preserving identifier case, formats `CASE` inline when short and broken when long, breaks set ops and
    queries after CTEs, wraps `IN (...)` and `OVER (...)`, puts two spaces before trailing line comments,
    and supports `-- fmt: off` / `-- fmt: on` between and within statements (skipping string literals and
    block comments when scanning for `-- fmt: on`).
  - Fixed a double-newline instability bug on `-- fmt: off` in `format/directives.rs`.
  - Unblocked formatter round-trip xfails (`test_comment_before_a_qualified_star`,
    `test_format_commented_join_condition`).
- **Optimizer and executor correctness:**
  - `ARRAY_ANY(arr, x -> pred)` returns `FALSE` on an empty array instead of `TRUE` (matching DuckDB,
    Spark, Trino `ANY_MATCH`, and sqlglot's Python executor). Recorded the 11 pinned cases in
    `tests/conformance/deviations.json` and documented details in `docs/fixes.md`.
  - Tracked `SEMI`/`ANTI` join sources across `Scope::rename_source`, `merge_ctes`, `eliminate_cte`,
    and `eliminate_ctes`, and excluded `SEMI`/`ANTI` joins and duplicate aliases from join reordering.
  - Guarded `eliminate_joins` against `GROUPING SETS`/`ROLLUP`/`CUBE`/`TOTALS`/`ALL`,
    `UDTF`/`ExplodingGenerateSeries`, `LIMIT 1 PERCENT`/`WITH TIES`, and `ANY`/`ALL` join conditions.
  - Prevented hoisting correlated derived tables in `eliminate_subqueries`, propagated `recursive` from
    nested `WITH` clauses, guarded `Sub` equality rewriting for non-exact floating arithmetic, skipped
    `CASE` rewriting for nondeterministic or subquery discriminants, and fixed `unnest_subqueries`
    wrapping for `HAVING`, `QUALIFY`, `Window`, `UDTF`, and complex `GROUP BY`.
  - Enabled all optimizer tests in `tests/hardening/test_hardening_engine.py` (`NO_OPTIMIZE = []`).
- **Comments:**
  - Fixed remaining comment stability bugs for `MASK` clauses, T-SQL `ORDER BY ... NULLS LAST`, T-SQL
    CTE `AS`, `ALTER ... SWITCH TO` commands, dot comments, and column op comments; removed the 4
    resolved entries from `tests/hardening/test_hardening_comments.py`.
- **Concurrency and production safety:**
  - Replaced single-wave barrier `WorkPool` with a concurrent MPMC queue (`MAX_THREADS = 64`) with
    post-fork recovery and sharded `Cache<V>` (16 shards, soft key-byte cap, `try_get_existing`).
  - Added `ferrosql::batch::parallel_arc` and `ferrosql::log::quietly` re-exports; avoided holding
    `POOL` permits across Python batch spawns; released `PySchema` mutex before Python object
    construction and guarded `calls_back` for custom dialects; registered CPython GC traversal on
    `TokenList`; added RAII drop guards for `PENDING` and `RAISED` thread-local exceptions; shrank
    oversized tokenizer scratch buffers; removed panics/busy-loops from `tokio::Pool`; wrapped sync
    Node-API and C FFI entrypoints in `log::quietly`; moved `duplicates` in `ferrosql-lineage` MCP to
    `spawn_blocking` and capped PTY sessions and dialect optimizer caches.
  - Split `crates/ferrosql-node/src/template.rs` out of `lib.rs` to keep files under 1,000 lines.
- **Docs and benchmarks:**
  - Removed the early-work API instability warning from `README.md` and `book/src/index.md`.
  - Refreshed benchmark tables in `README.md` and `book/src/performance.md` on Apple Silicon (M2).
  - Updated `plugin.json` from `0.4.0` to `1.0.0` and added it to `docs/RELEASING.md`.

## 0.8.0

- **As a drop-in for sqlglot:**
  - Tuples, subclasses of `list`, `str` and `int`, `str` enums, sets and `dict.values()` given to a node or `set`
    were dropped or refused. They are now taken as sqlglot takes them. An iterator, such as a generator, raises
    `TypeError`: pass `list(..)` of it.
  - A custom `Generator`'s flags, strings, `STRUCT_DELIMITER` and `TYPE_MAPPING` are applied, in its body, from a
    mixin or in `__init__`; so are `<key>_sql` methods and `Tokenizer` tables of a mixin. Any other override of a
    `Parser` or `Generator` which was silently ignored now raises `NotImplementedError`, a `Parser.__init__` too.
  - Builders take sqlglot's parameter names: `limit(expression=1)`, `from_(expression=..)`, `offset`,
    `returning` and `Properties.from_dict(properties_dict=..)`.
  - Added public names of sqlglot: `optimizer.qualify_columns.Resolver`, `dialects.dialect.rename_func`,
    `transforms.preprocess`, `MySQL.Generator.UNSIGNED_TYPE_MAPPING`, the step classes of `planner` with their fields, `helper.first`, `ensure_list`,
    `ensure_collection`, `subclasses` and `AutoName`, the type aliases of `expressions` and what
    `lineage` re-exports.
  - A string as an operand (`EQ(this=a, expression="b")`, `AND`, `UNION`, `LIMIT` and the like) was left out of
    the SQL. It is now written, and a number there raises `ValueError`, as with sqlglot.
  - A unit given as text (`DateAdd(unit="month")`, `DateDiff`, `TimestampTrunc` and the like) was ignored and
    `DAY` written, or nothing. It is now written, as is the part of `Extract(this="month")`.
  - A custom dialect no longer slows the built in ones (`parse`, `.sql()` and `transpile` were 1.2 to 1.5 times
    slower once one was defined).
  - A cycle through a tuple now raises `RecursionError` instead of exhausting the memory.
  - Builders keep the node passed to them, as sqlglot does: `from_`, `select`, `join`, `order_by`, `limit`,
    `returning` and the like copy only the query they are called on. A later change of the argument shows. An
    argument which is in a tree already is still copied.
  - `ferrosql.install_as_sqlglot()` makes `import sqlglot` give ferrosql, for packages which import it themselves.
  - Assigning into `selects` of a `UNION`, `INTERSECT`, `EXCEPT`, subquery or `CREATE .. AS` changes the tree.
- **Lineage:**
  - Columns are followed through `PIVOT` and `UNPIVOT`, DuckDB's statement forms included (#21). A very large product of
    pivot values is not expanded.
  - The lineage app and its MCP server read notebooks (`.ipynb`) as consumers of tables (#22). What is built at runtime
    or can't be read is listed as a gap, and `coverage` counts both.
  - DuckDB `CREATE TABLE t AS PIVOT ..` and `.. AS UNPIVOT ..` parse.
- **Function translations between Databricks, Spark, DuckDB and PostgreSQL** (checked by running DuckDB and Spark; limits in
  `docs/fixes.md`):
  - List indexes and the index of a lambda, which count from 0 in one engine and from 1 in the other; negative indexes.
  - Weekdays, `date_trunc` and `trunc` with every unit, fractions of seconds, and `EPOCH`.
  - Casting a fraction to an integer: Spark truncates, DuckDB and PostgreSQL round.
  - `LIKE` with a backslash, `left` and `right` with a negative length, `last(x, true)`, and the grouping of `&`, `|`, `^`,
    `<<` and `>>`.
  - `explode`, `inline` and their outer forms name their columns.
- **T-SQL scripts** (checked with Microsoft's own parser, ScriptDom):
  - `IF`, `WHILE`, `TRY` and procedure bodies hold the statements they hold in SQL Server. `IF @x = 1 RETURN; UPDATE ..`
    put the `UPDATE` into the `IF`; many scripts were cut inside a statement, or refused.
  - Words which are not reserved stay names. Reserved words as a name without quotes, incomplete blocks and syntax of
    other dialects are errors, as in SQL Server.
  - Compound assignments (`SET @a += 1`) and table hints of `INSERT` are parsed. `WITH` options, procedure calls at the start
    of a batch and `WAITFOR (RECEIVE ..)` are kept as they are written.
- **Comments and warnings:**
  - Writing, parsing and writing again gives the same text in more cases, and comments in `ARRAY[..]`, `{..}`, comma joins
    and between the CTEs and the query are kept (#24). `tests/hardening/test_hardening_comments.py` lists what still differs.
  - A lambda written to a dialect without lambdas, such as PostgreSQL or T-SQL, is reported as unsupported (#23).

## 0.7.0

- **New:**
  - `ferrosql check` checks files and folders, also as a pre-commit hook, and `ferrosql format` reads stdin. `check`
    reports only what is certain; `--names` adds unknown tables and columns.
  - Type stubs for the public Python API.
  - Databricks: `INSERT .. REPLACE ON`, `WITH SCHEMA EVOLUTION`, materialized views, streaming tables and flows, column
    masks, `NEAREST BY` joins, `CALL` pipes, `?::` after a JSON path, `DESCRIBE FLOW`, and the pipe operators sqlglot
    lacks.
- **Wrong results fixed** (sqlglot shares most of them; details in `docs/fixes.md`):
  - Pipe operators apply in the order they are written.
  - `QUALIFY` and `DISTINCT ON`, where the target lacks them: `ORDER BY` and `LIMIT` apply after the filter, and what
    cannot be moved is reported.
  - `optimize()`: names captured by a subquery, comma joins next to `RIGHT` or `FULL` joins, `USING` after a comma or a
    `SEMI` join, and float arithmetic, which is no longer regrouped or folded to another type.
  - T-SQL: `CURRENT_DATE` is a date, and adding days to it is `DATEADD`.
  - SQLite: operands which it binds differently get parentheses.
  - `lineage` follows `UNION BY NAME` by name.
  - Databricks to DuckDB: casting `:` on a known string to `BOOLEAN` no longer turns numbers into true.
- **Changed output:**
  - Databricks keeps `CREATE TEMPORARY TABLE .. AS` where the input is Databricks SQL or `databricks, version=18.1` is
    asked for. Otherwise it is a temporary view, as before.
  - Spark's `window(..)` and `session_window(..)` are reported as unsupported elsewhere.
  - `postgres, version=19` keeps `LAG` and `LEAD .. IGNORE NULLS`.
- **Faster:** `optimize()` with hundreds of joins or thousands of `AND` conditions.

## 0.6.2

- **Faster**, measured against 0.6.1: a script of the TPC queries from DuckDB to Databricks takes 65 % less time,
  `import ferrosql` 43 %, lineage from Python 19 %, and `generate` 14 %.
  A long script with a syntax error near its end can take up to twice as long to fail.
- **Fixed:**
  - A comment next to `UNION`, `EXCEPT` or `INTERSECT` is kept (#16).
  - Databricks to PostgreSQL: parentheses around a field or an index of a call, routine clauses such as
    `READS SQL DATA` are mapped or dropped, `SPLIT` is `REGEXP_SPLIT_TO_ARRAY`, map functions warn, and
    `MAP_FROM_ENTRIES` leaves no gap in the `SELECT` list (#17).
  - An index of `COLLECT_LIST` or `ARRAY_AGG` is shifted for DuckDB and PostgreSQL. To PostgreSQL, an index which may
    be off by one (`COALESCE(xs, ys)[0]`) is reported as unsupported.
  - Databricks to DuckDB: time travel is `AT (VERSION => 3)`, and `s.col.*` over a struct is `UNNEST(s.col)` (#18).
  - Databricks to DuckDB: `ROUND(x, 2, 'HALF_TO_EVEN')` is `ROUND_EVEN(x, 2)` in short queries too.
  - Lineage MCP server: `tables`, `search`, `duplicates`, `summary`, `impact`, `lineage` and `sql` answer `next_offset`
    while there is more, and take it as `offset` (#19).
- **Rust API:** `compact::transpile` returns one string per statement (`Option<Vec<String>>`), and
  `LineageGraph::search` takes an `offset`.

## 0.6.1

- **Wrong results fixed** (sqlglot shares most of them; details in `docs/fixes.md`):
  - `optimize()`: `d + 0.2 = 0.3` over a float column no longer becomes `d = 0.1`, decimal division and casts of
    number literals keep their type, and `ORDER BY 1 + 1` does not turn into the position `2`.
  - A literal list index is shifted between 0-based and 1-based dialects (`x[1]` in DuckDB, `x[0]` in Databricks),
    by the type where it is visible. A column of unknown type is read as a list, with a warning; give a schema if
    it is a map with integer keys, JSON or a string.
  - `SELECT * FROM range(3)` optimizes in DuckDB, and 500 `JOIN .. USING` take about a second instead of minutes.
- **33 fixes for statements from the vendors' documentation** which lost text, changed meaning or failed:
  - Snowflake: `CREATE OR ALTER` stays (as `OR REPLACE` it would drop the data), `SET SECURE`, `AS (expr) NOT NULL`.
  - Databricks and Spark: `FROM STREAM t`, `PARSE_JSON`, `MAX_BY`/`MIN_BY` with a count, `TO_CHAR` formats,
    `DESCRIBE FUNCTION`, `COLLATE`, CTEs of the same name in different subqueries.
  - BigQuery and MySQL: `|> SELECT DISTINCT`, `JSON_OBJECT(key, value)`, `VALUES ROW(1, 2), ROW(3, 4)`.
  - DuckDB: `date_trunc` with a column as the part, `MERGE .. UPDATE BY NAME`, `USING KEY`, `SET a = DEFAULT`,
    `PIVOT .. USING sum(x) * 100`, `RENAME a TO b`.
- **Databricks to DuckDB and PostgreSQL:**
  - `#11`: comments after the opening parenthesis of a CTE or `IN` subquery are kept.
  - `#12`: `CROSS JOIN .. ON` becomes an inner join.
  - `#13`: parameter defaults and generators with several aliases are valid DuckDB.
  - `#14`: `GROUP BY ALL`, function bodies and reserved words are valid PostgreSQL, a column named `user` or
    `localtime` does not turn into the login name or the time, and what cannot be translated is reported.
- **Lineage app and MCP:**
  - `#9`: `a/b/name.sql` is linked to references to `a.b_name` where nothing else can be meant.
  - `#10`: a file which only creates functions is no error; what its bodies read is followed through the calls.
  - `#15`: names keep their spelling; `impact` returns totals and takes `offset` and `limit`.
  - An answer is `complete` only if no file can hide a consumer. String and procedural function bodies, and calls
    such as `identifier('..')`, are listed in `used_by_unknown` with the reason.
- **Docs:** install from PyPI and crates.io, and no old version numbers in the lineage pages.
- **Performance:** tokenize, parse and transpile take 2 to 3 % less time than in 0.6.0.

## 0.6.0

- **Composable SQL template clauses** across Rust, Python 3.14+, TypeScript/Node/Bun, and C/C#:
  - Added empty-eliding `Fragment` clause combinators (`where_all`/`whereAll`/`WhereAll`,
    `where_any`/`whereAny`/`WhereAny`, `and_all`/`andAll`/`AndAll`, `or_all`/`orAll`/`OrAll`,
    `set_all`/`setAll`/`SetAll`, `order_by`/`orderBy`/`OrderBy`,
    `comma_all`/`commaAll`/`CommaAll`, `opt`/`Opt`, `asc`/`Asc`, `desc`/`Desc`) and
    `is_empty` / `isEmpty()` / `IsEmpty` helpers.
  - Added automatic trailing `--` line-comment splice guards so appended clauses or closing `)`
    are never swallowed by a fragment ending in a line comment.
  - Added runnable Rust (`template_clauses.rs`) and Python 3.14 (`tstring_clauses.py`) examples
    included directly from `book/src/templating.md`.
- **Analysis fixes & strict shadowing mode:**
  - `#6`: `query_blocks` `Condition.relations` now includes shadowing relations (`by`) alongside
    the shadowed relation for `Resolution::Shadowed` across `WHERE`, `ON`, `HAVING`, `QUALIFY`,
    and correlated subqueries.
  - `#7`: Added opt-in `LineageOptions { strict_shadowing }` (`strict_shadowing=True` in Python,
    `strictShadowing: true` in TypeScript/Node and C ABI) for `partial_lineage` and `query_blocks`
    to report schema-less same-scope Spark/Databricks struct shadowing conservatively.

## 0.5.1

- **Performance (Waves 9–11) — all 6/6 operations above 10× vs `sqlglot[c]`** (TPC-H + TPC-DS
  geomean, DuckDB and Databricks, PGO wheel):
  - `tokenize` **11.0× / 65.7×** (`tokenize_once`, zero-copy plain scanner with 16B+ bitmask,
    comment-free fast path, lazy `TokenList`).
  - `parse` **10.3× / 37.0×** (cached parser cursor, direct non-indirect expression precedence
    chain, zero-clone `NUMBER`/`STRING` atoms, inlined nesting guard, cached `Node.__new__`,
    lock-free `KIND_CLASSES` after registry freeze).
  - `generate` **18.7× / 38.9×** (undo-log `Generator`).
  - `transpile` **37.3× / 110.1×** (TPC-H `duckdb → databricks` **93.3× / 246.0×**).
  - `optimize` **13.6× / 22.6×**, `lineage` **11.7× / 22.1×**.
  - Updated `README.md` and performance guide with light/dark SVG benchmark charts.
- **Bug fixes:**
  - `#1`: Spark/Databricks schema-less struct column shadowing across open inner relations (and
    same-scope known-column struct fallback) is reported as ambiguous instead of silently binding
    to an outer relation.
  - `#2`: Unqualified ambiguous columns are no longer marked complete when an unrelated `NATURAL`
    or `USING` join is present in scope.
  - `#3`: `GROUP BY` alias resolution no longer treats qualified references (`a.k.x AS x`,
    `a.x AS x`) as the bare column `x`.
  - `#4`: Qualified stars (`a.b.*`, `cat.db.t.*`, `struct(a.b.*)`) now match `db` and `catalog`
    qualifiers across `partial_lineage`, `query_facts`, and `check`.
  - `#5`: Spark/Databricks `TABLE t` now parses as an operand of `UNION` / `INTERSECT` / `EXCEPT`
    set operations (including `ALL`, `DISTINCT`, and `BY NAME`), without affecting `SELECT ALL` /
    `SELECT DISTINCT table t` aliases.

## 0.5.0

- **SQL templating & safe parameter binding** across all four languages:
  - **Rust** (`ferrosql::template` + new zero-dep `ferrosql-macros` proc-macro crate, enabled by default via
    feature `macros`): Psycopg-style `:i`/`:ident`, `:l`/`:literal`, `:q`, `:table`, `:column` placeholders,
    composable `Fragment`, `render()` / `bind()` (`$1`, `?`, `@p1`, `:1`, `%s`), plus inline variable capture,
    shorthand, and explicit `k = v` in `sql!`, `render!`, `bind!`, and `fragment!`.
  - **Python 3.14+**: native t-string (`t"..."`) templating with nested fragments and `ferrosql.bind(...)`.
  - **TypeScript / Node / Bun**: tagged `sql`, `bind`, and `fragment` templates with `ident`/`i`, `table`,
    `column`, and `literal`/`l` helpers.
  - **C ABI & C#**: `ferrosql_template_render` / `ferrosql_template_bind` and `[InterpolatedStringHandler]`
    `SqlTemplate` with `Sql.Render`, `Sql.Bind`, and `Sql.Fragment`.
- **Lineage app & MCP server production hardening** (`ferrosql-lineage`):
  - Removed the experimental label and documented **Scope & Coverage**.
  - Added `--dialect <name>` flag, `GET /api/health`, Axum `DefaultBodyLimit`, security headers (`nosniff`,
    `DENY`, `no-referrer`, CSP), `/api/sql` 1 MiB limit (`413`), serialized `POST /api/reload` (`409` on overlap),
    clamped `neighborhood`/`impact` depths, graceful `SIGINT`/`SIGTERM` shutdown, machine-readable `coverage`
    signals (`parse_errors`, `write_gaps`, `hook_files`, `complete`), and integration hardening tests.
- **Performance (Waves 5–8):**
  - Generator, optimizer, lineage, and parser allocation cuts (`generate_base` `130 -> 62`, `generate_spark`
    `199 -> 108`, `optimize_base` `2,448 -> 1,746`, `optimize_postgres` `2,228 -> 1,606`, `lineage_duckdb`
    `807 -> 602`, `lineage_spark` `461 -> 348`, `transpile_tsql_to_bq` `442 -> 261`).
  - Zero-clone O(N) `MappingSchema` normalization with in-place ASCII identifier folding and direct `PyDict`
    conversion (`ensure_schema` 2.89× faster on a 432-column schema).
  - Lazy PyO3 `LineageNode` (`expression`, `source`, `payload`), Rust-side `walk()` and `to_html()`, single-slot
    MRU `FAST_TOKENIZER` with flat `TokenType` cache and direct `PyList` construction, `Handle::try_with_small`
    avoiding GIL bounce on small `Node.sql()`, single dialect resolve in `transpile()`, and unlocked stock-dialect
    fast path (fixed `_install_alias_flags` tripping `_mark_custom_dialect` at import time).
  - Verified Wave 8 PGO geomean speedups vs `sqlglot[c]` (compiled) / pure `sqlglot`:
    `tokenize` **4.1× / 21.1×** (`identity-tokenize` `5.54 -> 0.99 µs`),
    `parse` **8.6× / 29.3×**, `generate` **8.8× / 18.6×**,
    `transpile` **26.5× / 75.0×** (`tpch-transpile-duckdb` **92.9× / 242.3×**),
    `optimize` **13.2× / 21.9×**, `lineage` **11.7× / 22.1×**.
- **Fixed:** restored `Kind::Select` and `Kind::TableAlias` AST arg insertion order to match `sqlglot`.

## 0.4.0

The lineage app and its MCP server are experimental: do not drop or rename a column on their word
alone, check the SQL.

- New: the lineage app (`ferrosql lineage <folder>`) and read-only MCP server (`ferrosql lineage mcp <folder>`),
  with plugin manifests for Claude Code, Codex and Antigravity. Terminal stays off unless `--terminal` is passed;
  every `/api` route requires the session token in the printed URL.
- Lineage app upgraded with TanStack Query, TanStack Table and TanStack Virtual: cached navigation with hover
  prefetching, a **Catalog** data grid view, `Cmd/Ctrl+K` command palette backed by `/api/search` with jump-to-line
  SQL hits, virtualized table list and SQL viewer with **Find**, **Format**, **Optimize** (`/api/optimize`), and
  clickable **Check** diagnostics, a dedicated **Impact** inspector tab, **Copy Mermaid** graph export, `←`/`→`
  navigation history, live **Rescan** (`/api/reload`), and a `?` keyboard shortcuts dialog.
- MCP server adds `summary`, `impact`, `search` and `optimize` tools, plus optional `read` dialect on `check`
  and `transpile` (and `pretty` on `transpile`).
- Table metadata from `-- @key: value` SQL comments, `lineage.meta.toml` or `lineage.meta.json`, a **Size by**
  switch, `lineage meta <folder> --database <databricks | path.duckdb>`, column trace (`trace`), `used_by`, and
  **All columns** edge mode.
- Breaking, Rust: `ast::Value::Str` holds a `Text`, which keeps short strings in place, instead of a `String`.
- Faster: reusable worker pool for batch calls (`transpile_many`, `parse_many`, `optimize_many`), O(1) LRU cache with
  GIL-free warm hits on `Transpiler`/`Optimizer`, fast path for stock built-in dialect resolution (invalidated on any
  mutation), lock-free `Optimizer` batch schema, `compact` double-literal (`1.0D`, `1D`, `1.0d`) support, and faster
  Python AST wrapping and `walk()`.
- Faster: `Arc`-shared dialect tokenizer tables across threads, byte-level `_scan_plain` handling of `--` comments,
  two-character operators, and trailing EOF whitespace without `Vec<char>` widening, O(1) per-class `ParserTables` and
  pre-resolved `Generator` dispatch tables, single-FFI Rust `optimize()` fast path, `FastMap`/`FastSet` across
  `partial_lineage` and optimizer passes, and cached parallel `ferrosql-lineage` scanning, impact, trace, search, and
  SQL checking.
- Faster: `transpile` between and within DuckDB and Databricks has a short way for plain queries, with the same output.
  Set `FERROSQL_COMPACT=0` before the first call to turn it off; later changes have no effect.
- Fixed (`docs/fixes.md`): T-SQL `BEGIN .. END` and `BEGIN TRY .. BEGIN CATCH` are `Block` nodes, `GO` batches are split,
  a destructive statement is parsed or a `ParseError`, inline `PRIMARY KEY [NON]CLUSTERED`, `DENY`;
  PostgreSQL strings continued across a newline.
- TypeScript binding for Bun and Node, `@bmsuisse/ferrosql`.
- Rust: new `blocks::QueryBlocks::sql_writer`.
- New, not published yet: a C interface (`crates/ferrosql-c`) and a .NET package over it, `Bmsuisse.Ferrosql`
  (`dotnet/`).
- Fixed (`docs/fixes.md`): DuckDB `MAP {..}`, `UPDATE`/`MERGE` qualified columns and `v:a::STRING` to other dialects;
  Spark and Databricks `TABLE t`; `IDENTIFIER(..)` in DDL; adjacent raw strings.
- Fixed (`docs/fixes.md`): `LATERAL` `EXPLODE`/`POSEXPLODE`/`INLINE` and `range`/`generate_series` aliases to DuckDB,
  Trino and Databricks; outer explode keeps its empty rows; `optimize` of a correlated `EXISTS` without `FROM`.
- Fixed: `a*` functions no longer hang in a forked process or when an `a*` job calls another; `parse_many(into=)` and
  `optimize_many` of expressions work; a panic leaves no log records behind; Rust: dropping `Pool::run` also drops a
  queued job.
- Fixed, found by fuzzing and DuckDB comparison (`docs/fixes.md`): wrong rows from `optimize` (`BETWEEN` and
  `DATE_TRUNC` under a comparison, float casts, `ASOF .. USING`) and the executor (`QUALIFY`, sampling, `HAVING`),
  `-~x` / `~~x` in generated SQL, alias expansion without bound, and cubic `optimize` over many CTEs or named windows.

## 0.3.3
Fixed in `query_blocks` and `partial_lineage`, where names meet others of the same name:
- the alias of a `PIVOT` or `UNPIVOT`, `t PIVOT (..) x`, is now the name of the relation: `x.p` was taken for a field of
  a column `x` beside it. A block lists the relation by that alias, no longer by that of the table;
- a relation such as `LATERAL VIEW explode(split(pay, ',')) t AS pay` listed no tables, as if it read its own column;
- `t.pay` in a subquery, where the inner `t` has no known schema and an outer relation is called `t` too, was complete
  with the inner table: Spark takes the outer one if the inner has no such column. It is now incomplete with both;
- two relations of one alias left a block without relations;
- in Spark and Databricks, a column of a subquery called like an outer relation comes first, and `t.id` of a key which a
  join hides is incomplete beside a column `t`;
- the second of two columns of one name behind a `*` was taken for the first if they are the same in the first query of a
  `UNION`. They now have to be in every query of it, and the column is incomplete otherwise;
- `r.id`, where a join hides the first `id` of `r` and `r` has another one, was complete with the first;
- `r.*` over a `NATURAL` join whose key both sides have, or may have, twice has the key twice in Spark, not once. It is
  now incomplete;
- the key of a `USING` join in brackets was complete without the table which a join around them merges it with, if that
  join finds the key twice on one side;
- a column which a `PIVOT` or `UNPIVOT` uses up was still a column of the relation, and those it adds were missing:
  `SELECT * FROM b PIVOT (min(txt) FOR id IN ('A' AS t_a))` now has the names Spark gives it. Their sources are
  incomplete, as before. If a name is not sure, as that of an aggregate without an alias, there is a `*` too;
- the column list of a query in brackets before a `PIVOT` was not used: `((SELECT ..) a(x, y)) PIVOT (..)`;
- a `*` over a subquery whose own `*` has columns in an unknown order had lost their names;
- `r.*` over a `NATURAL JOIN` with several shared columns is complete again when the left side's column order is known.

Still open: without schemas `SELECT t.k FROM hr.t, s.c` is complete with `hr.t.k`. If `hr.t` has no column `k` and `s.c`
has a struct column `t`, Spark reads the field `k` of that. In a subquery over `s.c`, such a `t` even comes before an
outer relation `t` which has the column.

Deeply nested brackets with `SEMI` joins are faster than in 0.3.0.

## 0.3.2
Fixed in `query_blocks` and `partial_lineage`, for Spark and Databricks:
- `r.*` over a `USING` or `NATURAL` join has the keys first, so a column list or `UNION` after it named the wrong column, also with a known schema;
- `y.id`, where a join hides the first `id` of `y` and a `*` in `y` may bring another, was complete with the first;
- the key of a `USING` or `NATURAL` join behind a `*`, which one side has twice, was complete with one table only;
- many nested `USING` joins with a `SEMI` or `ANTI` join were slow (400 took half a minute).

Some answers are now incomplete where 0.3.1 had them right, such as `r.*` over a `NATURAL JOIN` on several shared
columns.

## 0.3.1
Fixed in `query_blocks` and `partial_lineage`, which could leave out a table and still call the answer complete:
- joins in named or pivoted parentheses, `((a JOIN h ON ..) c) b`, listed only the first table (since 0.3.0);
- the key of a `USING` or `NATURAL` join in parentheses, behind a `*` or beside a third table named one side only;
- a `LATERAL` which reads the one before it, and other relations which read each other;
- a block with two `PIVOT`s in parentheses listed no relations;
- a `PIVOT` or `UNPIVOT` took its columns from a relation beside it, and one behind a join, `a JOIN b ON .. PIVOT (..)`
  or in Spark and Databricks `a, b PIVOT (..)`, was not taken to be of the whole join;
- `OVER w` did not read the columns of `WINDOW w AS (..)`, nor of the window which that one names;
- an alias used again inside the parentheses of a relation made its block list no relations;
- the inner column list of `((SELECT ..) i(a, b)) o` was not read;
- two relations of one name, `s1.x` and `s2.x` or a CTE `x`, were taken for the first;
- a `USING` or `NATURAL` key which one side has twice, or may have in a table without a schema: Spark merges the first
  and keeps the other. Such a key, and the order of a `*` over it, is now incomplete.

`USING` joins in parentheses list their keys. A block says so when joins inside a relation are not listed. The keys of a
`SELECT *` over `USING` or `NATURAL` come first in Spark, Databricks and Postgres, as these put them. Such an answer may
now be incomplete where it was complete by chance.

Known limits, also in 0.3.0:
- without a schema, `partial_lineage` can name one side only of a `USING` key that a joined subquery has twice
  (`SELECT b.id, x.* ..`), and call it complete;
- the column order of a qualified star (`r.*`) over `USING` or `NATURAL` can differ from Spark's, which shifts a column
  list over it.

Known: `query_blocks` on hundreds of nested joins that include a `SEMI` join is slow.

## 0.3.0
Known limit: `optimize` on aliases that reference each other (`a0 + a0 AS a1, ..`) grows exponentially, as in sqlglot; limit
such input before optimizing untrusted SQL.

Fixed (also in earlier releases): a type name before `(` or `[`, nested as in `ARRAY[ARRAY[..` or `STRUCT(STRUCT(..`,
doubled the parser's time and memory with every level, until the process aborted. A parse that still backtracks
exponentially now ends in a `ParseError`.

Fixed (also in earlier releases): thousands of nested `IN (`, `{`, `DESCRIBE`, `SET`, `WHILE`, `? :` or `[x for x in`
overflowed the stack, and generating some long chains (`a div a div ..`) ran out of memory. Both are errors now.
Materialize no longer parses the arguments of nested calls twice per level.

Parser memory still grows with the input (over 2 GB for some hostile inputs of a few hundred KB): cap the
size of untrusted SQL.

Known: translating deeply nested calls to another dialect can grow exponentially.

Fixed in the executor, unlike sqlglot (`docs/fixes.md`): `SEMI` and `ANTI` joins, grouping and aggregating over
joins, set operations over the same table, `DISTINCT` over equal names, the sign of `%`, `UNION BY NAME`, `CONCAT` with `NULL`, `-NULL`, `NULLIF` and `IS [NOT] DISTINCT FROM`.
`optimize_joins` no longer moves a `SEMI` join ahead of a table its condition reads.
Fixed, unlike sqlglot (#9710): `eliminate_joins`, and so `optimize`, no longer drops a `LEFT JOIN` when only some
`OR` branches of its condition equate the unique keys.
Fixed in `partial_lineage`, `join_lineage` and `query_blocks`: columns behind `STREAM` and parentheses
keep their sources, `struct(*)`, `hash(*)` and generators take what subqueries in a `LATERAL [VIEW]` or
`VALUES` read, and `UNION [ALL] BY NAME` matches its columns by name. Joins in parentheses are listed
in their block, `* EXCEPT (..)` in a call excludes what it names, `* EXCEPT (a.x)` no longer drops the `x`
of other tables, and a star in a condition, as `hash(*)`, is a column of it. Joins or a `PIVOT`
around parentheses inside others, and `* EXCEPT` of one side of a `USING` or `NATURAL` join which cannot
be told, are unresolved. `* EXCEPT` in a call takes repeated names by position.

Fixed, unlike sqlglot: `::` after a typed literal casts the typed value, so `TIMESTAMP '..'::DATE` is a `DATE`.

Output that differs from sqlglot, where an engine run showed sqlglot's to be wrong (`docs/fixes.md`): `instr`
occurrence and `TIME` in Spark and Databricks SQL; DuckDB `dayname`, `monthname`, `arg_max` and `arg_min` to
Databricks; `reduce` with a final function and `percentile` to DuckDB.

Fixed: in a `REGEXP_REPLACE` replacement from DuckDB, Postgres or the like, translated to Spark or Databricks, the
character after a literal backslash was lost, and so was a group reference after `\\`.

Fixed: DuckDB `arg_max(a OR b, k)` to Databricks, and `reduce` with a final function to DuckDB, tested
`IS NULL` against the last operand of the value only.

Fixed: DuckDB `date_diff` with a short or plural unit (`d`, `days`, `yr`, `mons`, ...) to Databricks counted
whole units instead of boundaries.

Fixed, DuckDB aggregates to Databricks that gave other results: `array_agg` / `list` dropped NULLs; `avg` /
`mean` of a `DECIMAL` was rounded; `quantile` interpolated; `corr` and `regr_slope` without variance gave NULL.

Fixed, DuckDB list functions to Databricks: `list_concat` of a NULL list was NULL, `list_distinct` kept NULL,
`array_position` gave 0 for a missing element and a descending `generate_series` counted down.

Fixed, DuckDB scalar functions to Databricks: `isnan(NULL)` was false and `json_array_length` / `json_keys` gave NULL for
other JSON shapes.

Fixed, DuckDB to Databricks: `epoch` and `to_timestamp` dropped the fraction of a second and `to_binary` of a number
parsed it as hex. `hash`, and `to_binary` of a string literal, are reported as unsupported. `avg` and `epoch` in a
statement with `//` are left as they were, and reported.

- New in Python, typed: `partial_lineage`, `join_lineage`, `query_blocks` (with `render_physical`) and
  `AnalysisSchema`, which loads the tables once and has parallel `*_many` batches.
- New: a formatter that keeps comments, names and functions as written, and leaves a statement it
  cannot format safely as it was: `format::format_sql` in Rust, `ferrosql.format_sql` and
  `python -m ferrosql format [--check]` in Python.
- Type stubs, in `ferrosql-stubs`, for every submodule, so that type checkers resolve them.
- New in Rust: `partial_lineage::NamedTables`, the tables of `check_tables` loaded once.
- Faster: generating long `AND` / `OR` chains takes linear time.
- Faster: moving many nested `WITH`s to the top level (towards T-SQL) takes one pass.
- Faster: rewriting a `QUALIFY` with many window predicates.
- Faster: simplifying long `||` chains.
- Python: `Tokenizer.tokenize` and `anonymize` release the GIL while they work.
- Fixed, unlike sqlglot: `qualify` raises `Ambiguous column` where it bound a column, ambiguous in a subquery,
  to the outer query.
- Fixed: the executor raises `ExecuteError`, not `ValueError`, for `LIMIT -1` or `LIMIT NULL`.
- Fixed, unlike sqlglot: `APPROX_QUANTILES` with more than 100000 buckets is unsupported in DuckDB output, where
  it took all memory.

## 0.2.1

- Fixed (also in 0.1.x and 0.2.0): about 20 joins without `ON` took gigabytes of memory and ended
  the process. Parsing them now takes linear time; more than about 1000 in a row are a `ParseError`.
- Fixed: `CREATE SCHEMA` and `DROP SCHEMA` with a three-part name lost a part.
- Fixed: Databricks and Spark `TIME` became `TIMESTAMP`.
- Fixed: `NO CYCLE`, `NO MINVALUE` and `NO MAXVALUE` in sequence options lost their `NO`.
- Fixed: DuckDB output dropped `SECURE`, `PARTITIONED BY`, `WITH (..)`, `ON COMMIT` and
  `WITH NO DATA`.
- Fixed: Trino, Presto and Athena `DECIMAL '1.2345'` lost its digits in other dialects.
- Fixed: in `a / b / c` every division is translated, not only the last, and a Postgres
  `SUM(BIGINT)` divides with a fraction.
- Fixed: Snowflake `ARRAY_POSITION` was off by one in Databricks, Trino and Postgres.
- Fixed: a joined `MATCH_RECOGNIZE` is put in parentheses for Databricks.

## 0.2.0

Lineage

- Fixed (also in 0.1.x): a column read through a lateral alias could be reported with a certain
  source although the alias itself was unresolved. It is now reported as unresolved.
- A name that can only be a column is no longer reported as "alias or column".
- New in Rust: `query_blocks`, `query_blocks_of` and `render_physical` describe each `SELECT` of a
  query on its own and rewrite it to physical table names, under the same limits as the other
  analysis functions.
- A column list on a CTE and `USING` behind `SELECT *` are followed.

Translation and Python

- DuckDB to Databricks: `log`, `percentile_cont` and `percentile_disc`, `list_zip`, the `dow` and
  `isodow` date parts, `date_diff`, `date_add` with an interval, `prefix`, `suffix`, `strlen` and
  `arg_max` with `n` keep their meaning.
- A user's or a plugin's dialect class is found by its name wherever a dialect string is accepted.
- A dialect class's flags, numbers, `NORMALIZATION_STRATEGY`, `NULL_ORDERING` and
  `NORMALIZE_FUNCTIONS` take effect. Attributes that cannot, and `execute` with a dialect's own
  overrides, raise `NotImplementedError` instead of being ignored.
- `find`, `find_all`, `find_ancestor` and `find_all_in_scope` make Python objects only for the
  matches.

Other fixes

- Arg keys that no expression class declares no longer leak: they are freed with their tree.
- `sql("athena", copy=False)` rewrites the tree for statements that are written as Hive, as sqlglot does.
- A panic inside `redact` can no longer leave warnings quoting the SQL in the thread's log records.

Breaking changes of the Rust API:

- `ast::Args` is `Dict<Cow<'static, str>>` (`ast::Key`), so `Dict::entries` yields `Cow` keys.
- `Node::arg_key` is `Option<Key>`: compare with `node.arg_key.as_deref() == Some("this")`.
- `UnexpectedKeyword::key` is `Key`.
- `ast::ChildCursor` is no longer `Copy`.

### Breaking changes (Rust only; the Python package is unchanged)

The `ferrosql` crate no longer re-exports all of `ferrosql-core`. It exports a chosen list, and the
`ferrosql-*` crates below it are internal: they may change in any release. Gone from `ferrosql`:

- Modules `helper`, `trie`, `time`, `athena`, `parsers`, `generators` and `dialect_tokenizers`.
- `tokenizer_core`: everything but `TokenizerCore`.
- `ast`: `Handle`, `Session`, `GROUPED`, `GROUP_SYNTAX`, `GroupSyntax`.
- `batch`: `parallel`.
- `dialects`: everything but `Dialect`, `DIALECTS`, `Identify`, `NormalizationStrategy` and
  `Setting` (so the `helpers` module, the class and flag tables, `Attribute`, `class_attribute`,
  `split_spec`, `single_statement`, ...).
- `parser`: everything but `Parser`, `ParserOptions` and `Res` (so the submodules, `ParserHooks`,
  `into_error`, `class_repr`).
- `generator`: everything but `Generator`, `GeneratorOptions`, `Expressions` and `Sql` (so the
  submodules, `GeneratorHooks`, `SqlFn`).
- `optimizer`: the `helpers`, `py_values`, `typing` and `journal` modules.
- `executor`: the `env`, `python` and `table` modules (their types are in `executor`) and
  `python_code`.
- `log`: `log`.
- `serde`: `DATA_TYPE`, `class_name`, `class_kind`, `dtype_value`.

These option structs are now `#[non_exhaustive]`: `ParserOptions`, `GeneratorOptions`,
`optimizer::Options`, `lineage::Options`, `DiffOptions` and `ExecuteOptions`. A struct literal,
with or without `..Default::default()`, no longer compiles. Start from the default and set fields:

```rust
let mut options = GeneratorOptions::default();
options.pretty = true;
```

## 0.1.1

- Fixed: a few KB of SQL could make `partial_lineage`, `query_facts`, `check`, `output_schema` and
  `join_lineage` take gigabytes of memory, which could end the process, or minutes. Such a query is
  now an error, or marked as incomplete or unchecked. Wide select lists, chained lateral aliases and
  wide CTEs are no longer quadratic.
- Lower limits for these functions: SQL of more than 500,000 tokens is refused. Memory counts
  towards the limit on work, so an ambiguous column over very many joins reaches it earlier.
  `output_schema` leaves the types out for a query of about 25,000 columns or more.
- Fixed: the column list of a CTE reference, `FROM c AS r(b, a)`, was ignored, which gave wrong
  sources or an unknown column. `lineage` still ignores it, as sqlglot does.

## 0.1.0

First release: a port of sqlglot v30.41.0 to Rust.

- Python package `ferrosql` (3.10 or later), with wheels for Linux x86_64 and aarch64, macOS arm64
  and x86_64, and Windows x64.
- Rust crate `ferrosql`, and the `ferrosql-*` crates it is made of.
- Parse, build and edit trees, transpile, optimize, lineage, diff, serialize, execute, custom dialects.
- Batches over many threads, awaitables and a result cache, which sqlglot does not have.
- Beyond sqlglot: partial lineage, checking a query against a schema, query facts, redaction and
  fingerprints, statement-by-statement reading of large scripts, output schema, t-string templating.
- Fixes for ten sqlglot issues that are open upstream, listed in `docs/fixes.md`.
- Known differences from sqlglot are listed in the README.
