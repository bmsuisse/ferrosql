# Agent Handoff

Last updated: **2026-12-29** (follow `AGENTS.md` over everything here).

## Current status

- **Branch / HEAD:** `main` at `13e35a8` (matches `origin/main`, clean working tree before this doc commit).
- **Live published release:** **`v0.5.1`** (`e4b9d8e`) on PyPI, crates.io (all 9 crates), GitHub Releases, and docs (`https://bmsuisse.github.io/ferrosql/`).
- **In-progress release (`v0.6.0`):** run [`52381722709`](https://github.com/bmsuisse/ferrosql/actions/runs/52381722709) (`13e35a8`, includes `release: 0.6.0` `1a7eb4f` and README cleanup `13e35a8`):
  - **Green:** all 10 `test/*` jobs, `test / check`, `plan`, `sdist`, `wheels` (`linux-x86_64`, `linux-aarch64`, `windows-x64`, `macos-x86_64`), and all **5/5** Node `addons` (`linux-x64-gnu`, `linux-arm64-gnu`, `win32-x64-msvc`, `darwin-x64`, `darwin-arm64`).
  - **Pending:** `wheels (macos-arm64, macos-15)` (queued on rerun after transient GitHub `macos-15` runner capacity shortages).
  - **Docs:** run [`52381722833`](https://github.com/bmsuisse/ferrosql/actions/runs/52381722833) succeeded.
- **GitHub issues:** **0 open** (`#1`–`#7` all fixed and closed).

## How to finish publishing `0.6.0`

1. Check run `52381722709` status and pending approvals:
   ```bash
   gh run view 52381722709 --json status,conclusion,jobs \
     --jq '{status, conclusion, pending: [.jobs[] | select(.status != "completed") | {name, status}]}'
   gh api repos/bmsuisse/ferrosql/actions/runs/52381722709/pending_deployments
   ```
2. If `wheels (macos-arm64, macos-15)` timed out acquiring a hosted runner again, rerun only failed jobs:
   ```bash
   gh run rerun 52381722709 --failed
   ```
3. Once `check` passes, approve waiting deployment environments (`pypi`, `crates-io`, `npm` if present):
   ```bash
   ENV_IDS=$(gh api repos/bmsuisse/ferrosql/actions/runs/52381722709/pending_deployments --jq '[.[].environment.id]')
   gh api --method POST repos/bmsuisse/ferrosql/actions/runs/52381722709/pending_deployments \
     --input - <<< "{\"environment_ids\":$ENV_IDS,\"state\":\"approved\",\"comment\":\"Approved 0.6.0 release\"}"
   ```
4. If `publish-crate` fails specifically on `ferrosql-macros`, register its OIDC trusted publisher once in the browser at `https://crates.io/crates/ferrosql-macros/settings` (`bmsuisse` / `ferrosql` / `workflow.yml` / `crates-io`) — crates.io rejects API creation of trusted publishers without a browser session cookie — then rerun failed jobs.
5. Verify `0.6.0` is live:
   - PyPI: `https://pypi.org/pypi/ferrosql/0.6.0/json` (`HTTP 200`)
   - crates.io: `https://crates.io/api/v1/crates/ferrosql/0.6.0` (`HTTP 200`)
   - GitHub Release: `gh release view v0.6.0 --json url,tagName`

## What changed since `0.5.0`

### Released in `v0.5.1`
- **Performance Waves 9–11 (`d92be20`, `c381a78`, `8eb6b2a`):** all 6/6 benchmark categories above **10×** vs compiled `sqlglot[c]` (PGO wheel, TPC-H + TPC-DS geomean): `transpile` **37.3×**, `generate` **18.7×**, `optimize` **13.6×**, `lineage` **11.7×**, `tokenize` **11.0×**, `parse` **10.3×**.
- **Unified benchmark chart (`5f8c367`–`e4b9d8e`):** single 3-bar SVG chart (`assets/speed.svg` / `assets/speed-dark.svg`) baselined to `sqlglot[c] = 1×`.
- **Issues `#1`–`#5` (`03829e5`, `f4e0ee5`, `12c1ef6`):**
  - `#1`: Spark/Databricks schema-less struct shadowing across open inner relations + same-scope known-column fallback.
  - `#2`: Unqualified ambiguous columns with unrelated `NATURAL`/`USING` joins stay incomplete.
  - `#3`: `GROUP BY` alias resolution no longer treats qualified references as bare columns.
  - `#4`: Qualified stars (`a.b.*`, `cat.db.t.*`) match `db`/`catalog` qualifiers.
  - `#5`: Spark/Databricks `TABLE t` as set-operation operand.
  - `12c1ef6`: Fixed single-statement fast path to drain `end_at_newline()` chunks (`PRINT 'a'\nDELETE FROM t`).

### Added in `0.6.0` (on `main`, pending `52381722709` publish)
- **Composable SQL template `Fragment` combinators (`b2e9d77`):**
  - Inspired by `anomalyco/blood` (`pkg/sql`), implemented in `crates/ferrosql-core/src/template.rs` and exposed in Rust (`ferrosql::template` + `ferrosql-macros`), Python 3.14 (`ferrosql`), TypeScript/Node/Bun (`@bmsuisse/ferrosql`), and C/C# (`ferrosql_template_join`, `Bmsuisse.Ferrosql.Sql`).
  - Combinators: `where_all`/`whereAll`/`WhereAll`, `where_any`/`whereAny`/`WhereAny`, `and_all`, `or_all`, `set_all`, `order_by`, `comma_all`, `opt`, `asc`, `desc`, plus `empty`/`is_empty` helpers.
  - Trailing `--` line-comment splice guard inserts `\n` automatically so appended `)` or clauses are not swallowed.
  - `Fragment::is_clause()` also treats top-level comma lists (excluding `SELECT`/`WITH`/`VALUES`) as clause-level so `comma_all` flattens cleanly without parens.
  - `ferrosql-macros` emits `Template::prepare(...)` instead of `Template::new(...)`.
- **Issue `#6` (`b2e9d77`):** `Reader::resolved` in `crates/ferrosql-analysis/src/facts.rs` now returns `Vec<Relation>` including shadowing `by` relations for `Resolution::Shadowed`; `Builder::conditions` in `crates/ferrosql-analysis/src/blocks.rs` filters through the block's `relations` map (removed now-unused `scope` field from `Resolution::Shadowed`).
- **Issue `#7` (`b2e9d77`):** added opt-in `LineageOptions { strict_shadowing: bool }` (default `false`), `partial_lineage_with`, `partial_lineage_of_with`, `query_blocks_with`, and `query_blocks_of_with` in `ferrosql-analysis`. Exposed as `strict_shadowing=True` in Python (`ferrosql-python` + `ferrosql-stubs/__init__.pyi`) and `strictShadowing: true` in Node/TS (`crates/ferrosql-node`) and C ABI (`crates/ferrosql-c`). Kept `relations_at` visibility unchanged (only hides `SEMI`/`ANTI` right sides and post-UDTF relations).
- **Runnable examples & docs (`f8c12b1`, `13e35a8`):**
  - Added `crates/ferrosql/examples/template_clauses.rs` and `examples/python/tstring_clauses.py` included via `{{#include ...}}` from `book/src/templating.md`.
  - Updated `tests/test_examples.py` (`startswith("tstring")` skip on Python < 3.14; checks all `python`/`rust` blocks in `README.md` `## SQL templating`).
  - Added **Composable clauses** examples across all 4 languages in `README.md` and moved the misplaced TypeScript link paragraph back under `## TypeScript`.

## Local environment & CI gotchas

- **Cargo/Rust:** always pass `export PATH="$HOME/.cargo/bin:$PATH"`.
- **Python 3.13:** `target/venv-3.13` has `maturin`, `pytest`, `duckdb`, etc. Build with:
  ```bash
  VIRTUAL_ENV="$PWD/target/venv-3.13" target/venv-3.13/bin/maturin develop --release -m crates/ferrosql-python/Cargo.toml
  ```
- **Python 3.14:** `target/venv-3.14` has no `pip` or `pytest`. Since the wheel is `abi3-py3.10`, test it by copying `target/venv-3.13/lib/python3.13/site-packages/ferrosql` into a temp directory and running:
  ```bash
  PYTHONPATH="$SCRATCH" /home/dominikaiuser/.local/bin/uv run --no-project --python target/venv-3.14/bin/python --with pytest pytest tests/python/test_tstring.py tests/python/test_exports.py
  ```
- **Node/TypeScript:** `crates/ferrosql-node` CI enforces `git diff --exit-code -- native.js native.d.ts` — after changing `crates/ferrosql-node/src/lib.rs` or bumping version, run `cd crates/ferrosql-node && bun run build && bun run typecheck && bun test` and commit the regenerated files.
- **.NET / C:** `/usr/bin/dotnet` has no SDK; use `DOTNET_ROOT="$HOME/.dotnet" "$HOME/.dotnet/dotnet" test dotnet/Bmsuisse.Ferrosql.Tests`.
- **Book & README example gate:** `tests/test_examples.py` fails CI if any ```` ```python ```` or ```` ```rust ```` block in `book/src/*.md` is inline rather than `{{#include ...}}`, or if any line of `README.md`'s `## SQL templating` Python/Rust blocks is missing from the example files.
- **`set_all([])` parity:** `sqlglot`'s parser accepts `UPDATE` without `SET` (`UPDATE users WHERE id = 1`); callers should check `updates.is_empty()` before building an `UPDATE`.
- **Docs workflow on `main`:** pushing docs-only changes after a release commit triggers `workflow.yml` safely (`concurrency: cancel-in-progress: false`), though avoid pushing to `main` while a release run is active if you do not want a duplicate full test matrix queued behind it.

## Next steps / backlog

1. Finish `0.6.0` publish (`52381722709`) and verify PyPI, crates.io, and GitHub Release.
2. Register `ferrosql-macros` OIDC trusted publisher at `https://crates.io/crates/ferrosql-macros/settings` so future releases need zero manual tokens.
3. Optional follow-up: expose `StrictShadowing` on C# `PartialLineageOptions` in `dotnet/Bmsuisse.Ferrosql/Sql.cs` (C ABI already accepts `"strictShadowing": true`).
4. Ongoing parity/coverage/restructure items live in [`docs/TODO.md`](TODO.md).
