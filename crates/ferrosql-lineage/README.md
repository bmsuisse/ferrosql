# ferrosql-lineage

**Experimental.** Do not drop or rename a column on its word alone: check the SQL.

Interactive table and column lineage explorer for a folder of Databricks SQL files, with an HTTP API, web UI, and MCP server.

```sh
uvx ferrosql@0.4.0 lineage path/to/sql                                   # web app
uvx ferrosql@0.4.0 lineage mcp path/to/sql                               # MCP server, stdio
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

`used_by` (in `trace` and `lineage`) lists where other files read a column outside their output (WHERE, JOIN, GROUP BY, window, unused CTE columns and so on); `used_by_unknown` lists what cannot be determined. It is computed on demand (`src/usage.rs`) and capped at `MAX_USES = 64` (then `truncated` is true). Every column reference of every statement of a file which names the table is either attributed or listed in `used_by_unknown`.

Safety limits (`crates/ferrosql-lineage/src/trace.rs`):
- `MAX_EXPR_BYTES = 512` (UTF-8-safe truncation)
- `MAX_TRACE_DEPTH = 24`
- `MAX_TRACE_STEPS = 128`
- `MAX_INNER_STEPS = 32`
- `MAX_CONSUMERS = 64`
- `MAX_FILE_BYTES = 1 MiB`

Cycle detection is enforced both across tables and within each file's lineage graph; parsing and generation run inside `catch_unwind`.

## API & MCP

- HTTP: `GET /api/trace?table=<id>&column=<name>` returns `{ table, column, steps, consumers, used_by, used_by_unknown, truncated }` (404 if table/column is missing). Like every `/api` route it needs the session token and a local `Host`.
- MCP: tool `trace(table, column)` returns the same JSON payload, bounded by the MCP response size cap.

## Web UI

- Clicking a column in the lineage view fetches `/api/trace` and opens the Trace panel showing upstream steps (`table.column`, `kind`, `expression`, `file`, collapsible in-file steps) and direct consumers.
- Column edges are styled by transformation kind with a hover tooltip showing the expression.
- The **All columns** switch draws column edges between visible tables without changing card dimensions (capped at `300` edges, with a capped indicator shown when exceeded).

## Rebuilding the web bundle

`crates/ferrosql-lineage/src/api.rs` embeds `web/dist/*`. After changing files under `web/src`, rebuild the bundle in `crates/ferrosql-lineage/web` (e.g. `npm run build`).
