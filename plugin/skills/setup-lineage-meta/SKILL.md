---
name: setup-lineage-meta
description: Use when onboarding a SQL repository to ferrosql lineage, resolving false-positive unknown_column diagnostics for framework-injected columns, or syncing warehouse table metadata.
---

# Setup `lineage.meta.toml`

Bootstrap metadata and framework-injected column rules in the scanned SQL root folder.

1. Run `summary()` (paginate `offset=next_offset`) and `check` on noisy queries (or `ferrosql check --names --dialect <dialect> <folder>`) to spot recurring false-positive `unknown_column` diagnostics for runtime-injected columns (e.g., Fabricks SCD2 `__is_current`, `__valid_from`, `__valid_to`, or dbt/audit columns).
2. Create or update `lineage.meta.toml` (or `lineage.meta.json`) in the scanned root:
   - Declare extra columns under `[_columns]` using exact table IDs or case-insensitive globs (`*`, `?`):
     ```toml
     [_columns]
     "transf.scd2_*" = ["__is_current", "__valid_from", "__valid_to"]
     ```
   - Add optional table metadata (including source tables without SQL files) using counts (`K`/`M`/`B`/`G`), bytes (`KB`/`MB`/`GB`/`TB`), durations (`ms`/`s`/`m`/`h`), booleans, or text:
     ```toml
     ["raw.orders"]
     rows = "1.4M"
     size = "210MB"
     owner = "analytics"
     hot = true
     ```
3. Sync catalog statistics without querying table data via the CLI:
   - Databricks: `ferrosql lineage meta <folder> --database databricks --warehouse <WAREHOUSE_ID>` (or `DATABRICKS_WAREHOUSE_ID`).
   - DuckDB: `ferrosql lineage meta <folder> --database path/to/db.duckdb`.
   - This writes `lineage.meta.generated.toml` — never hand-edit it.
   - Precedence (highest wins): `lineage.meta.toml` > `lineage.meta.json` > `lineage.meta.generated.toml` > `-- @key: value` SQL comments.
4. Call `reload()` in MCP, then re-run `check` and `tables` to verify diagnostics clear and `meta` populates.
5. Constraints: files must be regular files (no symlinks) and at most 10 MiB; invalid TOML/JSON logs one stderr error and is ignored.
