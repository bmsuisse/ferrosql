---
name: transpile-sql
description: Use when translating SQL queries between dialects, migrating warehouse SQL, or running dialect SQL locally against another engine such as DuckDB.
---

# Transpile SQL

Translate explicitly, validate syntax in the target dialect, and verify engine semantics before trusting results.

1. Call `transpile(sql, write=<target>, read=<source>, pretty=true)` with **both** `read` and `write` set explicitly; do not rely on the server's default dialect.
2. Surface unsupported constructs:
   - MCP `transpile` returns `{ read, write, statements, truncated }` without inline warnings. Inspect the output for source-dialect functions emitted verbatim or suspicious rewrites.
   - For strict unsupported-feature checks, run `ferrosql.transpile(sql, read=..., write=..., unsupported_level="raise")` (or `"warn"` to inspect warnings).
3. Validate generated syntax in the target dialect with `check(sql, read=<target>)` or `ferrosql check --dialect <target> -`.
4. Audit cross-engine semantic differences where valid syntax still changes rows:
   - **Indexing**: 0- vs 1-based (`GET`/`ELEMENT_AT`), `ARRAY_POSITION` returning `0` vs `NULL` when absent.
   - **Timestamps & timezones**: naive `TIMESTAMP` vs `TIMESTAMPTZ`, `FROM_UTC_TIMESTAMP`/`TO_UTC_TIMESTAMP`, session timezone defaults.
   - **3-valued `NULL` logic**: `NULL` vs `0`/`FALSE` (`ARRAYS_OVERLAP`, `ARRAY_UNION` element ordering and `NULL` deduplication, `CONCAT`, `NOT IN`).
   - **Numeric casts & division**: truncation vs rounding, integer vs float division, overflow handling.
5. Never claim row-level equivalence from syntax alone. Recommend (or run) row-level parity checks in the target engine (e.g., DuckDB) covering `NULL`s, empty arrays, and boundary dates/timezones.
