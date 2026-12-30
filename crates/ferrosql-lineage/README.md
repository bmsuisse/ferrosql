# ferrosql-lineage

**Scope & Coverage.** Static analysis of the SQL files and notebooks (table level) in the scanned folder only. Check `unresolved`, `used_by_unknown`, `coverage` (on `summary` and `impact`), and other consumers (BI reports, application code, other repositories) before dropping or renaming columns.

Interactive table and column lineage explorer for a folder of SQL files (default dialect: Databricks; configurable with `--dialect`), with an HTTP API, web UI, and MCP server.

```sh
uvx ferrosql lineage path/to/sql                                   # web app
uvx ferrosql lineage path/to/sql --dialect duckdb                  # custom dialect
uvx ferrosql lineage mcp path/to/sql                               # MCP server, stdio
cargo run --release -p ferrosql-lineage -- examples/lineage/jaffle_shop  # from a checkout
```

Use, agent plugins, table metadata and limits:
[the guide](https://github.com/bmsuisse/ferrosql/blob/main/book/src/lineage-app.md). Below are
details for working on the crate.

## Column transformation tracking

`ferrosql_lineage::trace` computes column-level transformation traces lazily per requested `(table, column)` using `ferrosql::partial_lineage::partial_lineage_of`, so the initial folder scan does not do extra work or retain ASTs.

Each step reports:
- `expression`: SQL expression building the column (or `UNION` / `UNION ALL` for set operations, `*` for star pass-throughs, empty for source columns or unresolved errors).
- `kind`: one of `source` (a column of a table no file writes), `copy`, `rename`, `calculation`, `aggregation`, or `unresolved` (strongest kind wins across in-file CTE/subquery steps; window functions are classified as `calculation`, not `aggregation`; anything unknown or incomplete is `unresolved`).
- `inner_steps`: intermediate steps inside the file (through CTEs, subqueries, and set-operation branches).
- `sources`: upstream `(table, column)` references.
- `unresolved`: reasons when lineage is incomplete or a file failed to analyze.
- `file`: relative SQL file path (omitted for external source tables).
- `clauses`: the JOIN, WHERE, GROUP BY, HAVING and QUALIFY which apply; `branches`: each operand of a set operation with its source tables and clauses; `counts_rows_of`: what a `COUNT(*)` counts.

`used_by` (in `trace` and `lineage`) lists where other files read a column outside their output (WHERE, JOIN, GROUP BY, window, unused CTE columns and so on); `used_by_unknown` lists what cannot be determined. It is computed on demand (`src/usage.rs`) and capped at `MAX_USES = 64` in `trace` and `lineage` (then `truncated` is true); `impact` pages through all of it. Every column reference of every statement of a file which names the table is either attributed or listed in `used_by_unknown`.

Safety limits (`crates/ferrosql-lineage/src/trace.rs`):
- `MAX_EXPR_BYTES = 512` (UTF-8-safe truncation)
- `MAX_TRACE_DEPTH = 24`
- `MAX_TRACE_STEPS = 128`
- `MAX_INNER_STEPS = 32`
- `MAX_CONSUMERS = 64`
- `MAX_FILE_BYTES = 1 MiB`

Cycle detection is enforced both across tables and within each file's lineage graph; parsing and generation run inside `catch_unwind`.

## API & MCP

- HTTP:
  - `GET /api/health` returns `{ status, version, files, tables, columns, unresolved, errors }`.
  - `GET /api/summary` returns codebase counts, every table with errors, `ambiguous_names` (if any) and machine-readable `coverage` (`parse_errors`, `write_gaps`, `hook_files`, `ambiguous_names`, `complete`).
  - `GET /api/impact?table=<id>[&column=<name>][&depth=<1..32>][&offset=N][&limit=<1..500>]` returns transitive downstream impact, `total_tables`, `total_columns`, `total_used_by`, `total_used_by_unknown`, `next_offset` (absent when nothing is left) and `coverage` (`complete` is true only when `parse_errors == 0 && write_gaps == 0 && hook_files == 0 && ambiguous_names == 0` and the queried item has no `unresolved` or `used_by_unknown` entries).
  - `GET /api/search?q=<text>[&offset=N][&limit=<1..100>]` returns matching tables, columns and SQL lines, `total_tables`, `total_columns`, `total_sql` and `next_offset`.
  - `GET /api/trace?table=<id>&column=<name>` returns `{ table, column, steps, consumers, used_by, used_by_unknown, truncated }` (404 if table/column is missing).
  - `POST /api/reload` rescans the folder using the configured dialect (returns `409 Conflict` if a reload is already in progress).
  - Like every `/api` route, these require the session token and a local `Host`. Request bodies are capped at 256 KiB of SQL (+ 16 KiB JSON framing); `/api/sql` rejects files larger than 1 MiB with `413 Payload Too Large`.
- MCP: `tables`, `search`, `duplicates`, `summary`, `impact`, `lineage` and `sql` answer `next_offset` while entries are left; pass it as `offset`.
- MCP: tools `summary` and `impact` include the same `coverage` metadata; `trace(table, column)` returns the same JSON payload, bounded by the MCP response size cap. Passing `--dialect <name>` sets the default dialect for analysis, `check`, `optimize`, `transpile`, and `duplicates`.

## Web UI

- Clicking a column in the lineage view fetches `/api/trace` and opens the Trace panel showing upstream steps (`table.column`, `kind`, `expression`, `file`, collapsible in-file steps) and direct consumers.
- Column edges are styled by transformation kind with a hover tooltip showing the expression.
- The **All columns** switch draws column edges between visible tables without changing card dimensions (capped at `300` edges, with a capped indicator shown when exceeded).

## Rebuilding the web bundle

`crates/ferrosql-lineage/src/api.rs` embeds `web/dist/*`. After changing files under `web/src`, rebuild the bundle in `crates/ferrosql-lineage/web` (e.g. `npm run build`).
