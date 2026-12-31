# Agent Handoff

Last updated: **2026-12-30** (follow `AGENTS.md` over everything here).

## Current status

- **Prepared (not yet pushed):** `v1.0.0` on branch `jubilant-kiwi`. First stable production release; API instability warnings removed.
- **Previous release:** `v0.8.0` on PyPI, crates.io (all 9 crates), GitHub Releases and docs. What changed: `CHANGELOG.md`.
- **npm** is not published yet (needs one manual `npm login` first).
- **GitHub issues:** `#20` (`style="sqlfmt"`) implemented and verified against `shandy-sqlfmt`.

## How to release

1. Bump the version everywhere, update `CHANGELOG.md`, and run everything in `.github/workflows/port.yml` locally before the push,
   `alloc_snapshot` and `tests/test_examples.py` included: both have stopped a release.
2. Push to `main`. The release workflow tests, builds and then waits for approval of the environments `pypi` and `crates-io`.
3. Install the new version from PyPI and crates.io. PyPI's index lags a few minutes behind its JSON API.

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

### Added in `0.6.0`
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

1. Optional follow-up: expose `StrictShadowing` on C# `PartialLineageOptions` in `dotnet/Bmsuisse.Ferrosql/Sql.cs` (C ABI already accepts `"strictShadowing": true`).
2. Ongoing parity/coverage/restructure items live in [`docs/TODO.md`](TODO.md).
