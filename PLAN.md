# ferrosql plan

## Goal and fixed decisions
- 100% parity with the pinned sqlglot through PyO3, and 100% test coverage. Core is pure Rust.
- Rust first: a Rust program can do everything sqlglot does with the crate alone, no Python. Every feature
  is public Rust API; PyO3 and the Python layer only bind it.
- Pin: the sqlglot commit in `upstream.json`; moving it is described in `docs/upstream.md`.
- The name stays `ferrosql` (2026-12-24). The `ferrosql` crate re-exports `ferrosql-core`.
- sqlparser (datafusion-sqlparser-rs) may come back behind a cargo feature of the port, off by default, as
  fallback for what the port cannot parse. Parity always comes from the port's own parser. Not done yet.
- Parity: the Python package is a drop-in for sqlglot. Its whole public API, its own tests unchanged, and
  user subclasses of Dialect, Parser and Generator, which Rust calls back into. Exceptions are in `TODO.md`.
- Coverage: all of sqlglot's tests run, and every ported line is executed by a test (`cargo llvm-cov`).
  Lines sqlglot's tests miss get tests with values from real sqlglot.
- Never special-case a test; compare with Python on random inputs; scores only go up.
- The `polyglot-sql` engine and the porting handoff notes are deleted; history has them.

## Target layout

Agreed from two reviews. Restructure in one step, after the open port branches are merged.

```text
crates/ferrosql/           the library, pure Rust, one module per sqlglot file (from ferrosql-core)
crates/ferrosql-python/    PyO3 and the thin Python package (from ferrosql-python)
crates/ferrosql-parity/    scores parity with sqlglot, not published (from ferrosql-conformance)
parity/  tools/ (codegen/ for gen_*.py)  docs/ (porting.md, roadmap.md)  assets/
```

- Do not split the library: parser, generator, dialects, expressions and optimizer depend on each
  other, so separate crates would need traits and wrappers and break the one-file-per-file rule.
- Order:
  1. Merge the open port branches.
  2. Rename `ferrosql-core` to `ferrosql` (replacing the re-export), and `conformance/` to `parity/`.
  3. Move `PORTING.md` under `docs/`; group `tools/gen_*.py` under `tools/codegen/`.

## External corpora (measured 2026-12-24)

Goal: 100% on every source and dialect. Expected output is whatever the pinned Python sqlglot does, errors
included, never the source project's expectation. SQL is data only: nothing runs it, and it never enters
this repository (third-party licences). Open differences: TODO.md.

```sh
C=../sqlox-corpora   # any directory outside every repository; about 350 MB
python3 -I tools/corpus.py $C/engines
python3 -I tools/corpus_differential.py ../sqlglot --cache $C/other --out $C/findings.jsonl \
    --jsonl $C/engines/{clickhouse,postgres,duckdb,spark}.jsonl
python3 tools/differential.py ../sqlglot   # random and mutated SQL, shrinks failures
```

Run from the repository root with cargo on PATH (Python 3.13 used). Each statement is compared on its parse
tree, round trip and transpilation to postgres, tsql, databricks and duckdb; `pretty=True` only in the random run.

| Source | Statements | Identical | Rate |
|---|---|---|---|
| ClickHouse `tests/queries/0_stateless` | 289,235 | 288,985 | 99.91% |
| DuckDB `.test` files | 96,577 | 96,288 | 99.70% |
| PostgreSQL regression and contrib SQL | 52,798 | 52,578 | 99.58% |
| Spark `sql-tests/inputs` | 21,013 | 20,955 | 99.72% |
| SQLFluff dialect fixtures | 18,510 | 18,186 | 98.25% |
| SQLAlchemy `assert_compile` strings | 2,299 | 2,286 | 99.43% |
| **Total** | **480,432** | **479,278** | **99.76%** |
| Random and mutated (seed 0, `--count 20`), comparisons | 7,656 | 7,622 | 99.56% |

| Read dialect (all sources) | Statements | Identical | Rate |
|---|---|---|---|
| clickhouse | 290,400 | 290,115 | 99.90% |
| duckdb | 97,124 | 96,822 | 99.69% |
| postgres | 55,675 | 55,448 | 99.59% |
| spark | 22,016 | 21,949 | 99.70% |
| (base) | 2,944 | 2,925 | 99.35% |
| snowflake | 2,782 | 2,733 | 98.24% |
| tsql | 1,980 | 1,921 | 97.02% |
| oracle | 1,778 | 1,757 | 98.82% |
| mysql | 1,674 | 1,590 | 94.98% |
| databricks | 900 | 893 | 99.22% |
| redshift | 770 | 770 | 100.00% |
| bigquery | 645 | 639 | 99.07% |
| sqlite | 402 | 401 | 99.75% |
| exasol | 370 | 365 | 98.65% |
| trino | 226 | 212 | 93.81% |
| materialize | 179 | 179 | 100.00% |
| hive | 174 | 174 | 100.00% |
| athena | 172 | 171 | 99.42% |
| teradata | 134 | 134 | 100.00% |
| doris | 48 | 45 | 93.75% |
| starrocks | 39 | 35 | 89.74% |

The second batch (measured 2026-12-25; `corpus.py $C/ext --sources sqlparser-rs,...`, `--sources ""` for the
differential) is all Apache-2.0 except sqllogictest (BSD/MIT/CC0/GPL, at the user's choice). Every difference
left is a Python crash in sqlglot, plus `CAST(x AS date())` (another exception class), one MySQL view with a
long `_UTF8MB4` literal (the port accepts it) and one Hive query past Python's recursion limit.

| Source | Statements | Identical | Rate |
|---|---|---|---|
| SQLite sqllogictest (all `select*` and evidence, one generated file per kind) | 321,731 | 321,731 | 100.00% |
| Hive `ql/src/test/queries` | 47,596 | 47,595 | 99.99% |
| TiDB integration tests | 34,169 | 33,892 | 99.19% |
| StarRocks `test/sql` | 29,692 | 29,547 | 99.51% |
| Trino test literals and `.sql` | 24,113 | 24,106 | 99.97% |
| Presto test literals and `.sql` | 22,851 | 22,849 | 99.99% |
| DataFusion `.slt` | 22,389 | 22,386 | 99.99% |
| RisingWave `.slt` | 14,564 | 14,563 | 99.99% |
| datafusion-sqlparser-rs tests | 6,297 | 6,292 | 99.92% |
| **Total** | **523,402** | **522,961** | **99.92%** |

## Packaging plan

- [x] `pyproject.toml` at the repo root (maturin `manifest-path`), uv dependency groups, `uv.lock`.
- [x] Tests of the installed wheel and sdist (`tests/packaging`), run in CI.
- [ ] Mixed layout: `python/ferrosql/` with the extension as the private `ferrosql._native`.
- [ ] Real `.py` files there instead of the ones `modules.rs` embeds and runs.
- [ ] Type stubs and `py.typed`.
- [ ] Group `tools/` (codegen apart from checks).
- [ ] Release wheels per platform, and publishing.

## Roadmap after parity (2026-12-24, in this order)
1. All of sqlglot's tests pass (named exceptions only).
2. Add the new tests (external corpora, differential findings) and pass them.
3. Remove the parity scaffolding, so only the product is left.
4. Clean up the codebase.
5. Run nanolize over the repo.
6. Make it blazing fast: cut run time and memory, measured against a baseline.

Steps 3 to 6 keep every test from steps 1 and 2 passing; the tests are the safety net, not scaffolding.
