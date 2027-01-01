# ferrosql plugin

Static table and column lineage, duplicate SQL detection, validation, optimization, and transpiling for a folder of SQL files.

## Prerequisites

- [uv](https://docs.astral.sh/uv/) (`uvx` runs `ferrosql lineage mcp .`)

The MCP server resolves the active workspace folder from MCP `roots/list` (and refreshes on `notifications/roots/list_changed`), falling back to the process working directory if the client does not advertise `roots`.

## MCP tools

- `tables` — list analyzed tables, layers, column/unresolved counts, errors, and metadata
- `lineage` — upstream and downstream table/column lineage and non-output `used_by` references
- `trace` — step-by-step upstream transformation SQL and clauses for a column
- `impact` — transitive downstream blast radius with static-analysis `coverage`
- `search` — search table ids, column names, and SQL file contents
- `summary` — codebase counts, hubs, parse errors, and static-analysis `coverage`
- `sql` — read the SQL file defining a table (48 KiB pages)
- `duplicates` — find repeated non-trivial CTEs and subqueries across SQL files
- `check` — validate a SQL query against the folder's tables and schemas
- `optimize` — optimize a SQL query using the folder's analyzed schemas
- `reload` — rescan the workspace folder after SQL files change
- `transpile` — transpile SQL between dialects without reading the folder

## Skills

- `optimize-sql` — simplify, rewrite, and optimize SQL queries with schema-aware rewrites and `check`
- `impact-analysis` — safe drops, renames, and refactors with full pagination and blind-spot disclosure
- `sql-audit` — warehouse bottlenecks, duplicate CTEs/subqueries, layer violations, and ROI cleanup audit
- `transpile-sql` — cross-dialect SQL translation, target validation, and engine-semantic checks
- `setup-lineage-meta` — bootstrap `lineage.meta.toml` (`_columns` globs) and sync catalog stats
