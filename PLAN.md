# ferrosql plan

Written by an Opus planning agent on 2026-12-23. Counts come from reading files, not running them.

## Goal and fixed decisions
- All of sqlglot's tests pass. Core is pure Rust; PyO3 bindings ship for Python users.
- Mechanical translation goes to Codex CLI on `gpt-6-luna`, one piece at a time.
- Pin: the sqlglot commit in `upstream.json`; moving it is described in `docs/upstream.md`.

## Current direction: port sqlglot (2026-12-24, replaces everything below where it differs)
Goal: 100% parity with the pinned sqlglot through PyO3, and 100% test coverage.
- Rust first: a Rust program can do everything sqlglot does with the crate alone, no Python. Every feature
  is public Rust API; PyO3 and the Python layer only bind it.
- The name stays `ferrosql` (2026-12-24): no rename of crates, packages or README.
- ferrosql-engine is frozen (2026-12-24): no new fixes; all work goes into the port. It is deleted at stage 3.
- sqlparser (datafusion-sqlparser-rs) stays, behind a cargo feature, as fallback for what the port cannot
  parse yet. Parity always comes from the port's own parser.
- Parity: the Python package is a drop-in for sqlglot. Its whole public API, its own tests unchanged, and
  user subclasses of Dialect, Parser and Generator, which Rust calls back into.
- Coverage: all of sqlglot's tests run, and every ported line is executed by a test (measured with
  `cargo llvm-cov`; not set up yet). Lines sqlglot's tests miss get tests with values from real sqlglot. Translate function by function onto the tree in `ferrosql-core`;
generate tables and flags from the live Python classes. `ferrosql-engine` (from polyglot) stays in use
until the port scores higher, then goes, together with the `sqlparser` fallback.

| Stage | Contents | Done when |
|---|---|---|
| 0 | Dialect design, `SELECT` path, scorer comparing syntax trees | Slice matches trees and SQL; design reviewed |
| 1 | Whole base parser and printer | Generic-dialect cases pass; random inputs match Python |
| 2 | Dialects: postgres, tsql, databricks, duckdb (with their parents), then the rest | Their cases pass |
| 3 | Switch `ferrosql` and the Python package to the port; delete the old engine | Port beats 28,144 and loses nothing that matters |
| 4 | Full PyO3 API: node classes, `.args`, builders, Python subclasses | sqlglot's parser, dialect and expression tests pass |
| 5 | Optimizer, type annotation, schema, lineage, diff, serialization | Their cases pass |
| 6 | Executor and leftovers | Every remaining failure is listed with its reason |

Swarm order (Sonnet agents, one worktree each, merged only after checks):
1. Now: the skeleton (stage 0); and, needing only the tree: Python node classes, expression methods and
   builders, serialization, test and coverage tooling.
2. After the skeleton: 6 or 7 agents on the split it proposes (parser, printer, dialects).
3. After the switch: optimizer, type annotation, lineage, diff, executor.

Rules: never special-case a test; compare with Python on random inputs; scores only go up.
Borrow lookup tables and single rules from polyglot and sql-glot-rust where they behave like sqlglot.
Limit: tests that patch or subclass sqlglot's Python internals may never pass against Rust.

## Recommendations
| Question | Recommendation |
|---|---|
| Base | Write fresh, as a structural port of sqlglot. Do not fork or depend on polyglot. |
| Scoring | Recorded JSON cases gate daily work. The headline number is sqlglot's unmodified suite run through the bindings. |
| AST | Arena of uniform nodes (kind, args, parent, node id), not one struct per SQL construct. |
| Translation | Luna fills function bodies in a generated skeleton. A stronger model owns AST, dispatch, scope, executor, bindings. |
| python2rust | Not the translation engine. Run one spike; borrow its gate ideas. |

## 1. Test inventory (1,812 `test_*` functions)
| Area | Size |
|---|---|
| `validate_identity` | 5,555 call sites |
| `validate_all` | 3,424 call sites, 10,440 pairs (7,924 write, 2,516 read) |
| Identity / pretty fixtures | 980 / 30 |
| Optimizer fixtures | 4,331 pairs in 26 files (includes TPC-H 22, TPC-DS 99) |
| Optimizer / parser / expressions / transpile functions | 194 / 85 / 80 / 44 |
| Executor / lineage / anonymize | 60 / 52 / 31 |
| Schema / diff / tokens / transforms / serde | 17 / 14 / 11 / 8 / 5 |
| JSONPath compliance | 526 |

**"All tests" means:** every test function at the pin passes unmodified through the bindings, except a reviewed list of about 18: mypyc (`test_sqlglotc.py`, 3), Python plugin loading (3), `test_dialect_attribute_access_is_cached`, `test_typing.py`, 5 "compiled cannot be subclassed", 2 Python memory tests, 3 (generated Python, numpy, Python UDFs). Confirm this list in P0.
Reported separately: about 221 doctest prompts; the Fivetran integration suite (empty submodule in the clone).

## 2. Why not polyglot
- Claims 11,333 sqlglot cases at 100%, pinned to v30.27.0.
- Read pairs in dialect tests never run; eight dialect files get no transpilation run; versioned dialects are silently skipped.
- Extraction reads literals only; 109 listed semantic exceptions plus 4 hard-coded T-SQL overrides.
- Optimizer fixtures are not run; no executor found.
- `parser.rs` 73,716 lines, `generator.rs` 48,260; 944-variant enum; no parent pointers; nodes compared by JSON serialisation.
- A fork cannot stay 1:1 with upstream, which both piecewise translation and pin updates need.

**Reconsider if** the P0 harness shows polyglot at 85%+ of optimizer fixtures and 90%+ of recorded transpile cases.
sqlparser-rs was judged from general knowledge only; its code was not read.

## 3. Test harness (first)
- **Recorder** (`tools/record/`, dev-only Python): run sqlglot's suite at the pin with `validate_identity`, `validate_all`, `validate`, `check_file` and public entry points wrapped. One JSON line per check: `{id, test, op, input, read, write, opts, schema, expect}`. Ids from test name plus content hash. Store `repr` trees too, and function-level input/output for leaf modules.
- Every test function yields a case or is listed in `uncaptured.json`.
- **Scorer:** `ferrosql-conformance`, by area, dialect and function.
- **Ratchet:** `conformance/passing.txt`; CI fails if a listed id fails. Removing one needs a written reason.
- **Moving the pin:** re-record, diff cases; functions carry `// py: file::name sha=…` so changed ones become new pieces.

## 4. Architecture
Crates: `ferrosql` (core), `ferrosql-cli`, `ferrosql-conformance`, `ferrosql-py` (maturin), `tools/` (never shipped).

**AST:** `Ast { nodes: Vec<Node> }`; node holds `kind`, `args`, `parent`, `arg_key`, `index`, `comments`, `type`, `meta`. sqlglot has 1,094 expression classes (678 with multiple bases) and the optimizer relies on parent links and node identity. Kinds, arg tables and accessors are generated from sqlglot's live classes. Reproduce its structural hash.

**Dialects:** `DialectSpec` with resolved flags, keyword maps and function-pointer tables; children start from the parent's. Buildable at runtime for Python subclasses. Entries are `Native(fn)` or `Host(callback)`.

**Static build:** musl targets, pure-Rust dependencies, `FROM scratch` image; guard deep recursion (5,000-branch UNION in `test_serde.py`).

**Bindings:** L1 `parse_one`/`transpile`/`.sql`/errors (small); L2 `exp` classes, live `args`/`parent`, builders, scope, schema (large); L3 Python subclasses and lambdas (open-ended). Needs one Python object per node, handles that survive cross-arena moves (prototype before freezing the AST), and a test-only `sqlglot` import shim.

## 5. python2rust
Its code rejects `**kwargs` constructors, class-level dict constants, the dialect metaclass, generators and nested functions. May help with `trie`, `time`, `errors`, `helper`, `tokenizer_core`, `schema`; not much with expressions, parser, generator, dialects, optimizer.
**Spike:** `translate`/`coverage`/`check` on `tokenizer_core.py`, Databricks dialect, `optimizer/simplify.py`. Measure functions that are zero-TODO and compile, not `mechanical_pct`. At 40%+ use it for Luna's first drafts.

## 6. Luna workflow
| Generated by script | Luna | Stronger model |
|---|---|---|
| Node kinds, accessors, keyword/type maps, flags, skeletons | Parser/generator bodies, dialect overrides, transforms, jsonpath, diff, simpler passes | AST, dispatch, scope, qualify, unnest/merge, executor, bindings |

- **Skeleton first:** every function returns `NotPorted("module::name")`; the scorer counts which stub blocks most cases, which sets priority.
- **Pieces:** 150–400 Python lines, one owned Rust file; about 250–300 pieces.
- **Order:** leaves → base parser/generator → root dialects in parallel → child dialects → optimizer (scope, schema, types first).
- **Brief:** Python source, frozen signatures, worked example, idiom table, the one editable file, visible failing cases, check command; stop and report on a wrong signature.
- **Acceptance (integrator):** only owned files changed; build, fmt, clippy pass; no regressions; ~20% held-out cases pass at a similar rate; mutated inputs compared with Python.
- **Isolation:** one git worktree per agent, without scorer, ratchet or case file; shared files are integrator-only; serial merges; start with 4 agents.
- **Reject:** case SQL as string literals, `unwrap`, `panic!`, `unsafe`, `#[ignore]`, new `#[allow]`. Escalate after two failures.

### Pilot findings (trie, time)
- Run 1 at default reasoning effort wrote nothing and exited 0. Set `model_reasoning_effort="high"`, `approval_policy="never"`, close stdin, set `sandbox_workspace_write.exclude_slash_tmp=true`.
- Run 2 passed its own tests but differed from Python (format_time: 352/20,000 random inputs; subsecond_precision: 7/11 edge cases; trie not generic). **Differential testing against Python is required for every piece.**

### Style and cleanup tools
- [Beautiful Rust](https://www.beautifulrust.dev/) (MIT): `rust-port` and `rust-best-practices` rules are condensed into `AGENTS.md`. Add its clippy lints at P1. Its "port behaviour, not structure" rule is overridden: structure stays 1:1 with sqlglot.
- [nanolize](https://github.com/NVlabs/nanolize) (Apache-2.0): its `nano-coding` rules are in `AGENTS.md`. The `nanolize` whole-repo rewrite waits until the full suite passes (after P7), since compacting earlier breaks the 1:1 mapping.

## 7. Milestones
| Phase | Exit criterion | Parallel? |
|---|---|---|
| P0 Harness | All test functions captured or listed; polyglot and python2rust scored | little |
| P1 Foundation | `test_tokens` passes; skeleton compiles; handle prototype works | no |
| P2 Base SQL | identity 980/980, pretty 30/30, 95% of `test_transpile`; L1 bindings | yes |
| P3 Dialects | 90% then 99% of recorded dialect cases | yes, widest |
| P4 Optimizer | 95% of 4,331 fixtures, each pass 90%+ | partly |
| P5 Analysis | JSONPath 526; 95% of lineage, diff, serde, schema, anonymize | yes |
| P6 Executor | Executable TPC queries match recorded rows | little |
| P7 Full suite | All non-excluded tests pass unmodified; wheels and image | partly |

**Effort and risk:** about 95k Python lines. No calendar estimate until cost per accepted piece is measured. Comments, pretty-printing and dialect edge cases are the slow tail. Biggest risk: Python-visible node identity over an arena. Upstream releases about weekly; move the pin monthly. Exact parity includes sqlglot's bugs; put fixes behind a flag. sqlglot is MIT: ship its notice.

## 8. First tasks
1. Commit baseline; add MIT licence and sqlglot notice.
2. Recorder and `uncaptured.json`; freeze pin and exclusions.
3. Scorer and ratchet; Python sqlglot scores 100%, empty ferrosql 0%.
4. Score polyglot; run python2rust spike.
5. Close the pilot; record cost per piece.
6. Prototype arena plus PyO3 handles.
7. Generate node kinds, dialect data, skeleton.
8. Hand-port `SELECT`, `CREATE`, one dialect override as examples; start four Luna agents.

## Not verified
No sqlglot tests, polyglot build or python2rust translation were run. Polyglot's fixtures are not in its clone. DuckDB/pandas/numpy wheels for Python 3.15 unchecked. Luna's cost is unmeasured.

## Target layout

Agreed from two reviews. Restructure in one step, after the open port branches are merged.

```text
crates/ferrosql/           the library, pure Rust, one module per sqlglot file (from ferrosql-core)
crates/ferrosql-python/    PyO3 and the thin Python package (from ferrosql-python)
crates/ferrosql-parity/    scores parity with sqlglot, not published (from ferrosql-conformance)
parity/  tools/ (codegen/ for gen_*.py)  docs/ (porting.md, roadmap.md, handoff/)  assets/
```

- Do not split the library: parser, generator, dialects, expressions and optimizer depend on each
  other, so separate crates would need traits and wrappers and break the one-file-per-file rule.
- Order:
  1. Merge the open port branches.
  2. Move `ferrosql-core-python/tests/test_core.py` and its coverage script to the real package, then
     delete `ferrosql-core-python`.
  3. Rename `ferrosql-core` to `ferrosql` once the old facade is gone, and `conformance/` to `parity/`.
  4. Move `PORTING.md` and `handoff/` under `docs/`; group `tools/gen_*.py` under `tools/codegen/`.
  5. At parity, delete `ferrosql-engine`, the `ferrosql` facade and the sqlparser fallback, and keep
     one ratchet file.

## External corpora (measured 2026-12-24)

Goal: 100% on every source and dialect. Expected output is whatever the pinned Python sqlglot does, errors
included, never the source project's expectation. SQL is data only: nothing runs it, and it never enters
this repository (third-party licences). Mismatches by root cause: `handoff/corpus.md`.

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

## Roadmap after parity (2026-12-24, in this order)
1. All of sqlglot's tests pass (named exceptions only).
2. Add the new tests (external corpora, differential findings) and pass them.
3. Remove the parity scaffolding, so only the product is left.
4. Clean up the codebase.
5. Run nanolize over the repo.
6. Make it blazing fast: cut run time and memory, measured against a baseline.

Steps 3 to 6 keep every test from steps 1 and 2 passing; the tests are the safety net, not scaffolding.
