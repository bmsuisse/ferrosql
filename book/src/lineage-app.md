# Lineage app

## Scope & Coverage

Static analysis of the SQL files and [notebooks](#notebooks) in the scanned folder only. Always
inspect `unresolved`, `used_by_unknown`, `coverage` (on `summary` and `impact`), and any other
consumers (BI reports, application code, other repositories) before dropping or renaming columns.

A local web app and MCP server for a folder of SQL files (default dialect: Databricks; configurable
with `--dialect`): table and column lineage, read from the files alone.

![column lineage of one column](https://raw.githubusercontent.com/bmsuisse/ferrosql/main/docs/lineage.png)

## Starting it

With [uv](https://docs.astral.sh/uv/), nothing to install first:

```sh
uvx ferrosql lineage path/to/sql
```

From a checkout of the repository (needs Rust), on an included example:

```sh
cargo run --release -p ferrosql-lineage -- examples/lineage/jaffle_shop
```

It prints `dialect=... files=... tables=... columns=... unresolved=... errors=... seconds=...` and
`listening on http://127.0.0.1:<port>/?token=...`. Open that URL. The token in it is new on every
start and every `/api` route wants it. The page takes it out of the address bar and keeps it for the
tab, so reload works. Call `POST /api/reload` or restart after you change files. Stop with Ctrl-C
or `SIGTERM`.

```text
ferrosql lineage <folder> [--port N] [--dialect NAME] [--web DIR] [--terminal] [--agent PROGRAM]
ferrosql lineage mcp [folder] [--dialect NAME]
ferrosql lineage meta <folder> --database <databricks | path.duckdb> [--warehouse ID]
```

From a checkout, `ferrosql lineage` is `cargo run --release -p ferrosql-lineage --`.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--port N` | `7878` | Port on `127.0.0.1` |
| `--dialect NAME` | `databricks` | SQL dialect used to analyze the folder and as the default for `check`, `optimize`, `transpile`, and `duplicates` |
| `--web DIR` | built in | Serve the frontend from `DIR` |
| `--terminal` | off | Add a **Terminal** button: an agent in the scanned folder, connected to the MCP server |
| `--agent PROGRAM` | `claude` | Program started in the terminal |

The terminal runs with your own permissions. With `--terminal`, treat the printed URL like a
password.

![sky view](https://raw.githubusercontent.com/bmsuisse/ferrosql/main/docs/lineage-sky.png)

The start page, **Sky**, draws every table as a point and every dependency as a line, sources on the
left. Search highlights tables; clicking one opens its column lineage.

## Coding agents (MCP)

`lineage mcp [folder]` is a read-only Model Context Protocol server over stdio. The repository also
ships a plugin which registers it, with five skills (`optimize-sql`, `impact-analysis`, `sql-audit`,
`transpile-sql`, `setup-lineage-meta`). The plugin runs
`uvx ferrosql lineage mcp .`, so it needs `uv`. When `[folder]` is omitted or `.`, the server
resolves the workspace folder from MCP `roots/list` (and refreshes on
`notifications/roots/list_changed`), falling back to the process working directory if the client does
not advertise `roots`. The folder scan is deferred until after the MCP `initialize` handshake.

### Claude Code

```sh
claude plugin marketplace add https://github.com/bmsuisse/ferrosql.git
claude plugin install ferrosql@ferrosql
cd path/to/sql && claude
```

Claude Code starts the server only in a folder you have trusted. `/mcp` shows whether it is
connected.

### Codex

```sh
codex plugin marketplace add https://github.com/bmsuisse/ferrosql.git
codex plugin add ferrosql@ferrosql
cd path/to/sql && codex
```

### Antigravity (agy)

```sh
git clone --depth 1 https://github.com/bmsuisse/ferrosql.git
agy plugin install ./ferrosql/plugin
cd path/to/sql && agy
```

### Without the plugin

To name the folder yourself, register only the server:

```sh
claude mcp add ferrosql -- uvx ferrosql lineage mcp /path/to/sql
codex mcp add ferrosql -- uvx ferrosql lineage mcp /path/to/sql
```

Any other MCP client: run `uvx ferrosql lineage mcp /path/to/sql` as a stdio server.

### Tools

| Tool | Purpose |
| --- | --- |
| `tables(filter, offset, limit)` | Tables with layer, column counts, unresolved counts, metadata and errors |
| `lineage(table, column?, offset?)` | Upstream and downstream, and `used_by`: where other files read a column in filters, joins and the like. Without `column`, what may read any column (`used_by_unknown`, such as a file which failed) is listed once for the table |
| `trace(table, column)` | Each step back to the sources, with its expression and clauses |
| `sql(table, offset?)` | The SQL file of a table, 48 KiB per call |
| `duplicates(offset?, limit?, occurrence_offset?)` | CTEs and subqueries repeated across files, 20 occurrences of each per call (`sql_truncated` flags cut SQL) |
| `check(sql, read?)` | Check SQL against the folder's tables and columns (defaults to the configured `--dialect`) |
| `optimize(sql, dialect?, pretty?)` | Optimize a SQL query using the folder's analyzed table schemas |
| `reload()` | Rescan the workspace folder and refresh all lineage, schema, and duplicate caches |
| `transpile(sql, write, read?)` | Translate SQL to another dialect (defaults to the configured `--dialect`) |
| `search(query, offset?, limit?)` | Matching tables, column names and SQL lines |
| `summary(offset?)` | Codebase counts, hubs, parse errors, `write_gaps`, `hook_files`, `ambiguous_names`, `notebook_gaps`, and static-analysis `coverage` |
| `impact(table, column?, max_depth?, offset?, limit?)` | Transitive downstream impact, `used_by` / `used_by_unknown`, and `coverage`. At most 500 entries of each list per call |

While an answer of `tables`, `search`, `duplicates`, `summary`, `impact`, `sql` or `lineage`
(without `column`) has `next_offset`, call again with it as `offset`; `total` or `total_...` fields
count all entries (`errors` and `coverage.ambiguous_names` in `summary`). A group of `duplicates`
which has `next_occurrence_offset` is read on with `limit` 1 and `occurrence_offset`. `impact` stops
at `max_depth` hops (default 16, max 32): `truncated` without `next_offset` on a first page means
that more may lie beyond. What `trace` and `lineage` cut of a column's consumers and `used_by` lists,
`impact` of the column pages through. There is no next page for the `steps` of `trace` (trace a
column further upstream) or for long answers of `check`, `optimize` and `transpile`.

Questions to try on `examples/lineage/jaffle_shop`:

- Where does `marts.customers.customer_lifetime_value` come from?
- What reads `staging.stg_orders.customer_id`, and what would break if I renamed it?
- Which tables are built from `raw.payments`?
- Is `SELECT custmer_id FROM marts.orders` valid?

## What it shows

- **Tables pane:** searchable list filtered by table name or layer, with column counts, `!N`
  unresolved counts, and `err` badges for files that failed to parse or analyze.
- **Graph pane:** neighborhood around the selected table with `Up` / `Down` depth controls (0–8,
  default 2 up / 1 down), `Center selected`, `Fit traced path`, zoom controls, minimap, and a
  legend. Clicking a column traces it across the visible graph and opens the **Trace** panel: each
  step with its expression and clauses. **All columns** draws every column edge.
- **SQL pane:** toggleable syntax-highlighted view of the selected table's SQL file with wrap and
  copy buttons.

Selection state is stored in the URL (`table`, `column`, `colTable`, `sizeBy`). Theme defaults to
`prefers-color-scheme` or `localStorage.getItem("lineage-ui-theme")`.

## Table metadata

Optional. It sizes and highlights the tables in the app and is listed by the `tables` tool. In a SQL
file:

```sql
-- @rows: 1.4M
-- @owner: analytics
-- @hot
CREATE OR REPLACE VIEW marts.orders AS ...
```

Or in `lineage.meta.toml` in the scanned folder, which also reaches source tables without a file:

```toml
["raw.orders"]
rows = "1.4M"
size = "210MB"
hot = true
```

The rules:

- **SQL comments:** `-- @key: value` or a bare flag `-- @hot` on its own comment line. Keys match
  `[a-z][a-z0-9_]*`. Numbers may carry units `K`, `M`, `B`, `G` (counts), `KB`, `MB`, `GB`, `TB`
  (bytes), or `ms`, `s`, `m`, `h` (durations), normalised to one base unit per kind (`m` is minutes,
  `M` is millions). Anything else is kept as text.
- **`lineage.meta.toml` / `lineage.meta.json`:** optional table metadata files in the scanned root
  mapping table -> key -> value, using the same unit syntax (booleans become flags). Both flat
  quoted keys (`["raw.orders"]`) and nested dotted tables (`[raw.orders]`) are supported. Files
  override SQL comments and `lineage.meta.generated.toml` (`lineage.meta.toml` overrides
  `lineage.meta.json`) and also apply to source tables with no SQL file. A bad file logs one error
  to stderr and is ignored. Files over 10 MiB, symlinks and non-regular files are ignored.

- **`_columns` (framework-injected columns):** in `lineage.meta.toml` or `lineage.meta.json`,
  declare extra columns added at runtime (for example SCD2 metadata columns) keyed by table ID or
  glob pattern (`*` and `?`, case-insensitive) so `check` and column lineage accept them without
  false-positive `unknown_column` errors:

  ```toml
  [_columns]
  "transf.scd2_*" = ["__is_current", "__valid_from", "__valid_to"]
  ```

`ferrosql-lineage meta <folder> --database <databricks | path.duckdb> [--warehouse ID]` writes
`<folder>/lineage.meta.generated.toml` for tables found in the scanned SQL only, using the installed CLI
(`duckdb` or `databricks`, no client libraries). It reads catalog metadata only and never runs user
queries or `COUNT`; views get `view = true` and nothing else.

- **DuckDB:** one read-only query over `duckdb_tables()` and `duckdb_views()` for `estimated_size`
  as `rows`.
- **Databricks:** uses `--warehouse` or `DATABRICKS_WAREHOUSE_ID` via
  `databricks api post /api/2.0/sql/statements` (and `get` for polling). Queries
  `information_schema.tables` once per catalog for `table_name`, `table_type`, and `last_altered`,
  then runs `DESCRIBE DETAIL` in parallel only for new or changed non-view tables to collect `size`
  and `files`. Failing catalogs and tables are logged and keep their old entry; the rest is written
  and the command exits with an error.

Identifiers are validated (rejecting backticks and control characters) and quoted with backticks.
Your `lineage.meta.toml` and `lineage.meta.json` are never written; their keys override the
generated ones. The generated file belongs to the command, so do not edit it. The command refuses
to run if it is a symlink.

Metadata is exposed as `meta` on table summaries, `/api/graph`, `/api/neighborhood`, and the MCP
`tables` tool. In the Sky view the **Size by** switch scales star radius on a log scale (leaving
tables without the metric small and dim), flags highlight stars in warm amber, and the hover card
lists metadata with units. In the Lineage view cards show compact badges and the same **Size by**
choice scales the card's top accent bar without changing card dimensions.

## HTTP API highlights

Every `/api` route requires a local `Host` header and the session token (via `x-ferrosql-token`
header or `?token=` query param). All responses carry security headers (`X-Content-Type-Options:
nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, and a compatible
`Content-Security-Policy`).

- `GET /api/health` returns `{ status, version, files, tables, columns, unresolved, errors }`.
- `GET /api/summary` and `GET /api/impact` include `coverage`: `{ parse_errors, write_gaps,
  hook_files, ambiguous_names, notebook_gaps, notebooks_not_read, notebooks_unresolved, complete }`, where `complete` is `true` only when `parse_errors == 0`,
  `write_gaps == 0`, `hook_files == 0`, `ambiguous_names == 0`, `notebook_gaps == 0`, and (on `impact`) the queried item
  has no `unresolved` or `used_by_unknown` entries.
- Query bounds: `/api/neighborhood` clamps `up` and `down` to `0..=16`; `/api/impact` clamps `depth`
  to `1..=32`. `/api/impact` also takes `offset` and `limit` (default and max 500) and answers
  `total_tables`, `total_columns`, `total_used_by`, `total_used_by_unknown` and `next_offset`.
  `/api/search` takes `offset` and `limit` (max 100) the same way.
- Size limits: POST JSON bodies are limited to 256 KiB of SQL (+ 16 KiB framing) and `/api/sql`
  rejects files over 1 MiB with `413 Payload Too Large`.
- `POST /api/reload` rescans the folder with the configured dialect and returns `409 Conflict` if a
  reload is already in progress.

## File discovery and table names

The scanner walks `<folder>` recursively for `.sql` files (case-insensitive), skipping symlinks,
hidden directories (`.` prefix), `node_modules`, `target`, empty/comment-only `.sql` files, and
files ending in `.pre_run.sql` or `.post_run.sql`. Each file is parsed with the configured dialect (`databricks` by default; override
with `--dialect`). The columns come from the
statement which defines the table: its `CREATE ... AS`, for a `CREATE` without a query the last
`INSERT` into it, and in a file without `CREATE` the last query. They are marked unresolved, and so
is everything read from them, if other statements of the file also write to the table, if it reads a
table the same file creates, if another file writes to the table, or if a file without `CREATE` holds several queries.

- **Table ID:** if the file's last `CREATE TABLE` or `CREATE VIEW` statement names a target table,
  that name (including any `catalog` and `db` qualifiers, lowercased) is used. Otherwise it falls
  back to the lowercased file stem without `.sql` — or `b.c_name` when the file is nested exactly
  three directories deep (`a/b/c/name.sql`). Colliding base names are disambiguated as
  `<base> (<rel_path without .sql>)` (with `#2`, `#3`, ... if still needed).
- **Two directories deep:** `a/b/name.sql` without a `CREATE` is the table `a.b_name` if another
  file reads or writes that name and nothing else can be meant. What a file reads itself does not
  count. Nothing is linked if any statement of any file creates the name (temporary or not), if two
  files give it, if a deeper path has it, or if the file reads it or is also read as `name`:
  `summary` then lists it under `ambiguous_names` and `coverage.complete` is `false`. Metadata keyed
  by the old stem (`[name]`) follows the file if no other table is called `name`; else a warning says
  that it does not apply.
- **Function files:** a file which only creates functions is no table. The tables their bodies read
  are its upstream. A file which calls such a function, directly or through other functions, is its
  consumer, also if the function is in a file with a query: the caller's columns are `unresolved`,
  and it is in `used_by_unknown` of the tables the function reads. Calls match by the last part of the
  name, so `` `project.dataset.f` `` is `f`. A name no file of the folder defines (a built-in, an
  external UDF) reads nothing one can know of, as in any query. A body counts as read only if it is
  SQL the parser reads. A string body of any kind (Python, JavaScript, SQL in quotes, `E'..'` or
  `$$`) or a procedural body may read anything, and so may any file which calls `identifier()`,
  `table_changes()`, DuckDB's `query()` or `query_table()`, or Postgres' `query_to_xml()`,
  `query_to_xmlschema()`, `query_to_xml_and_xmlschema()` or `cursor_to_xml()`. The file is then in
  `used_by_unknown` of every table, with the reason, and `coverage.complete` is `false`. So is a
  function which calls one.
- **Other statements:** a table named by a statement other than the one which defines the file's
  table (a temporary view, say) has the file in its `used_by_unknown`.
- **Layer:** the first subdirectory name relative to `<folder>`, or `root` for top-level files.
- **References and sources:** table references in queries are lowercased and matched against file
  IDs by full qualified name (`catalog.db.table`, `catalog.table`, `db.table`, or `table`), falling
  back to `db.table` when a `db` is present. Referenced tables with no matching SQL file appear as
  `source` nodes with the columns read from them.

## Notebooks

`.ipynb` files are read as consumers of tables, not as tables of their own, and not for columns or for
what they write. Read are SQL cells (a cell which starts with `%sql` or `%%sql` as a whole, or one
whose language is SQL), `spark.sql(..)` with a string literal (including PySpark 3.4+ parameterized
`spark.sql("...", **kwargs)`) or a variable which is assigned one string literal and nothing else,
`spark.table(..)`, `spark.read.table(..)` and `DeltaTable.forName(spark, ..)` with a literal, in the
SQL dialect of the scan. `DeltaTable.isDeltaTable(spark, ..)` existence checks are ignored. Outputs
are not read and nothing is run. A file may be up to 50 MiB, its code up to 1 MiB.

`impact` of a table lists them in `used_by` (`clause` is `notebook`, with `file` and `cell`), also
those which read a table downstream of it. For a column they are in `used_by_unknown`, as which
columns they read is not followed.

A notebook counts as read completely only if every `spark`, `sql(`, `.table(`, `DeltaTable`,
`dlt.read`, `saveAsTable`, `exec(` and the like in its Python code is one of the reads above, a
comment, a plain string or an import. Everything else is a gap: it is in `used_by_unknown` of every
table with `file`, `cell` and reason, listed in `notebook_gaps` of `summary`, and
`coverage.complete` is `false`. So are SQL which does not parse, and a `%scala`, `%r`, `%sh` or other
cell which mentions `spark`, `sql` or `select`. `coverage.notebooks_unresolved` counts the notebooks
with such a place, `coverage.notebooks_not_read` those which could not be read (not JSON, too
large).

## What `unresolved` means

Files are analyzed in dependency order (cycles are broken by picking nodes with the fewest
remaining dependencies) using [`partial_lineage`](lineage.md#partial-lineage). Each analyzed table
contributes its output columns as a schema for downstream queries (`complete: false` if any output
column is `*` or ends with `.*`).

A column that a later query reads from a `SELECT *` over a table with no known columns is followed
through the `*` to that table. Where the `*` covers several such tables, all are listed and the column
stays `unresolved`.

When `partial_lineage` cannot prove a column's sources are complete, it records one or more
reasons in `unresolved`:

- `Ambiguous`: several sources could own the column
- `LateralAlias`: the name matches both an earlier projection alias and a source column
- `UnknownColumn`: no source has the column
- `AllColumns`: `*` over a table without a complete column list
- `Unsupported`: a construct `partial_lineage` does not follow

Unresolved columns are marked with `!` in the graph and table list; selecting one displays a
banner with its exact reasons. Tables whose files fail to parse or analyze show an `err` badge and
the error message instead of columns.

## What it does not see

`unresolved` means unknown, not absent, and some things are not even marked:

- statements the parser keeps as raw text (what they read is not seen),
- files which cannot be read or parsed (they show `err`),
- `.pre_run.sql` and `.post_run.sql` files, skipped folders and symlinks,
- anything else which is not SQL in this folder: application code, BI reports, grants, other
  repositories, and what [notebooks](#notebooks) write or read in ways they are not read for.

So before you rename or drop a column or table, search the source for it. An empty `used_by` or
downstream list is not proof that nobody reads it.
