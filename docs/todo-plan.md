# ferrosql implementation plan

_Written by Codex (gpt-6.3-astra) from a read-only review. Its claims have not been checked; see TODO.md._

**Reviewed against `main` at `514193c`, sqlglot `e43ff35`.** Read-only review of the project documentation, implementation, test harnesses, branch differences and worktrees. Nothing was changed, built or tested.

Follow the final roadmap in `PLAN.md`. Each stage has a gate. Stages 3–6 must keep every test from stages 1 and 2 passing.

The product remains **ferrosql**, in both Rust and Python.

**Since then:** 3.1 and 3.4 are done, except the `NotPorted` errors, `unported.rs` and reach guards, which
stay while unported sites remain. 3.2 and 3.3 are open. Text below that names the engine, the prototype
crate or `handoff/` notes describes the reviewed revision.

## 0. Corrections to TODO.md

| TODO item | Finding and disposition |
|---|---|
| 1,898/1,917 upstream tests | Historical measurement. Recount after integrating active work. With four accepted exceptions, the expected target is 1,913/1,917 or better, assuming discovery remains unchanged. |
| 88 recorded failures | Historical measurement. `passing_port.txt` currently contains 48,805 IDs. The ratchet and latest reported score are different things. Reconcile both. |
| 1,152 corpus mismatches | `PLAN.md` reports 1,154, while `handoff/corpus.md` and TODO report 1,152. Regenerate the inventory against one revision. |
| 83 `not_ported` sites | Correct as a textual call-site count after excluding two function definitions from 85 matches. It does not count all missing class overrides. |
| `ParseError.errors` | Partially addressed. `ferrosql-python/src/errors.rs` already attaches error lists. Unmerged commit `f040d67` handles additional construction paths. Integrate and verify before further work. |
| Tokenizer rebuilds tables every call | Stale for the standard dialect path. `dialects/mod.rs:387–404` uses `OnceLock` and `tokenizer_core::cached`. Investigate custom configurations and cache misses during profiling. |
| Python 3.14 import crash | Unverified. The package advertises both 3.14 and 3.15 and uses PyO3 `abi3-py310`. Reproduce on the exact reported interpreter. |
| Coverage only available for the prototype | Stale. `tools/run_sqlglot_tests.py --coverage` already instruments the shipped package through `tools/build.py`. Coverage enforcement is missing. |
| Runner counts `def test_` | Stale. The runner uses unittest discovery and checks module totals against plain discovery. README describes an older implementation. |
| Bring over `port/testing` | Most tooling already exists on main. Compare and selectively integrate the remaining changes. Its workflow alone is insufficient. |
| Only `opt2` and `athena` have changes | Stale. Six worktrees had uncommitted changes during inspection, including `opt`, `parser-tests`, `cases` and `corpus-fix`. |
| Delete sqlparser fallback | Conflicting older PLAN text. Follow the newer fixed decision and TODO. Retain an optional, disabled-by-default fallback outside parity evaluation. |
| Rename crates | Adopt the target internal layout while preserving the public name `ferrosql`. |
| Accepted exceptions | Use the four named tests in TODO. Disregard the older speculative list of approximately 18 exceptions. |

## Execution conventions

Use one worktree per owner, independent build directories and virtual environments. The integrator owns manifests, shared dispatch tables, ratchets, CI and final integration. Serialize merges.

Every port change retains the Python algorithm, `// py:` mapping and corresponding `handoff/<area>.md` entry. Compare against the pinned reference on additional edge cases and seeded random inputs.

The following are **future commands**, run from the repository root. Define these shell functions once per execution environment to make the acceptance checks below reproducible.

```bash
export SQLGLOT_CHECKOUT="$(realpath ../sqlglot)"
export PYTHONHASHSEED=0
export PYTHONDONTWRITEBYTECODE=1
export C="$(realpath -m ../ferrosql-corpora)"

check_pin() {
  test "$(git -C "$SQLGLOT_CHECKOUT" rev-parse HEAD)" = \
    e43ff350b195336b1890ed1785d97d165f8889cd
}
check_rust() {
  cargo fmt --check &&
  cargo clippy --all-targets -- -D warnings &&
  cargo test
}
check_upstream() {
  python3 tools/run_sqlglot_tests.py "$SQLGLOT_CHECKOUT"
}
check_recorded() {
  cargo run -q -p ferrosql-conformance --no-default-features
}
check_random() {
  python3 tools/differential.py "$SQLGLOT_CHECKOUT" --seed 0 --count 20
}
check_corpora() {
  python3 -I tools/corpus_differential.py "$SQLGLOT_CHECKOUT" \
    --cache "$C/other" --out "$C/findings.jsonl" \
    --jsonl "$C"/engines/{clickhouse,postgres,duckdb,spark}.jsonl
}
```

Commands using new scripts or flags below specify deliverables of the corresponding step. They become executable once that step implements them.

Keep external SQL, raw findings, profiles and benchmark inputs outside the repository. Use only public reference data and synthetic fixtures. Never execute SQL collected from external corpora.

# 1. Parity

### 1.1 Establish the integration baseline

- **Tasks and files** — Inspect every active worktree, coordinate with its owner, inventory uncommitted changes and integrate finished port work one branch at a time. Prioritize `port/corpus-fix`, `port/athena`, `port/opt`, `port/opt2`, `port/parser-tests` and `port/cases`. Record revision, toolchain, Python version, counts and outstanding failures in `handoff/status.md`.
- **Dependencies and parallelism** — First step. Owners can finish independent work concurrently. Integration and ratchet updates are serial.
- **Check** — `git worktree list --porcelain && git branch -vv && check_pin && check_upstream && check_recorded`
- **Risk** — Branch ancestry can suggest work is merged while the worktree still contains unpublished changes. Preserve every dirty worktree.

### 1.2 Make failures measurable and enforceable

- **Tasks and files** — Extend `tools/run_sqlglot_tests.py` to collect test IDs, assertion failures, errors, failing subtests, skips, module import failures and crashes. Add `--json` and `--strict`. Introduce a four-ID exception manifest with reasons. Record every remaining failure and root cause in `handoff/status.md`.
- Extend `crates/ferrosql-conformance/src/{main,lib}.rs` with `--strict` requiring all supported recorded cases to pass. Report unsupported operations separately. Preserve the existing regression check.
- **Dependencies and parallelism** — Start alongside 1.1. One tooling owner. Do not modify upstream tests.
- **Check** — `python3 tools/run_sqlglot_tests.py "$SQLGLOT_CHECKOUT" --json target/upstream.json` and `cargo run -q -p ferrosql-conformance --no-default-features -- --dialect all --failures 100 --blocked 100`
- **Risk** — The current runner prints a score without failing for ordinary test failures. A green process exit alone cannot establish parity.

### 1.3 Close optimizer, schema and executor failures

- **Tasks and files** — Resolve failures in `ferrosql-core/src/optimizer/{schema,scope,resolver,qualify,qualify_columns,annotate_types,simplify,optimizer}.rs`, `planner.rs`, `executor/{mod,context,env,python,table}.rs` and corresponding `ferrosql-python/src/{optimizer,executor}.{rs,py}`.
- Compare scope traversal, qualification, type metadata, schema callbacks, optimizer rule order, null handling, row ordering, exceptions and executor results.
- **Dependencies and parallelism** — After 1.1 failure inventory. Separate optimizer and executor owners. Resolve shared schema and type interfaces first.
- **Check** — `check_upstream && check_recorded` and inspect the optimizer, schema and executor module totals for zero unexpected failures.
- **Risk** — Passing SQL output can conceal differences in AST metadata, mutation, parent links or execution results.

### 1.4 Complete Athena and Python subclass behavior

- **Tasks and files** — Integrate Athena tokenization and lazy loading in `ferrosql-core/src/{athena,tokens,tokenizer_core,overrides}.rs`, `dialects/mod.rs` and `ferrosql-python/src/{dialects.py,modules.rs,tokens.rs,overrides.rs}`.
- Audit inherited `FUNCTIONS`, `TRANSFORMS`, method replacement and removal, data attributes, `super()`, custom `Schema`, `TypeAnnotator` state and exception propagation. Compare live mutations and object identity.
- **Dependencies and parallelism** — Parallel with 1.3 except schema and annotator bindings. Give shared override dispatch to one owner.
- **Check** — `check_upstream && tools/test_core_python.sh "$SQLGLOT_CHECKOUT" && check_random`
- **Risk** — Copying callback arguments into detached arenas can hide parents or lose mutations. Cached dialect configuration can leak subclass state.

### 1.5 Eliminate remaining stubs and recorded failures

- **Tasks and files** — Inventory calls in `ferrosql-core/src/{parser,generator,parsers,generators,dialects,optimizer,expressions}`, `transforms.rs` and `unported.rs`. Enumerate every unresolved inherited override against generated `dialects/data.rs`.
- Rank by blocked cases. Port base parser and generator methods first, then root dialects and children. Audit zero-hit stubs independently of the scorer. Regenerate tables through `tools/gen_dialects.py` when needed.
- Preserve the missing-override guards until all applicable implementations are proven present. Record newly passing IDs using the integrator-owned ratchet.
- **Dependencies and parallelism** — Parallel dialect families after shared hooks are settled. One owner each for base parser, base generator and generated metadata. Serialize changes to `port.rs`.
- **Check** — `rg -n 'not_ported\(|NotPorted' crates/ferrosql-core/src` followed by `cargo run -q -p ferrosql-conformance --no-default-features -- --strict` and `check_random`.
- **Risk** — Removing a guard can silently dispatch to the wrong ancestor. A zero-failure scorer does not establish that all overrides exist.

### 1.6 Match numeric, recursion and error edge cases

- **Tasks and files** — Audit `tokenizer_core.rs`, `parser/{primary,expr,types,mod}.rs`, `generator/{expr,mod}.rs`, `optimizer/{simplify,canonicalize}.rs`, core `errors.rs` and Python `src/{errors,api,builders,modules}.rs`.
- Implement Python-compatible large integer, hex, bit and decimal behavior without lossy floating-point conversion. Evaluate established arbitrary-precision dependencies only where the algorithm requires them.
- Replace fixed 200/2,000 limits with compatible recursion accounting and stack-safe traversal. Cover nested expressions, deep unions and generation. Verify `ParseError.errors`, ordering, positions and exception classes.
- Recheck remaining `PORTING.md` differences involving warnings, property errors, Unicode digits, required arguments, modifier order and unknown child types.
- **Dependencies and parallelism** — Error handling after `f040d67`. Numeric and recursion work can proceed separately with coordinated parser edits.
- **Check** — `check_upstream && check_recorded && check_random` plus the boundary suite introduced in 2.2.
- **Risk** — Python recursion behavior varies with interpreter and call context. Matching observable errors must never introduce native stack overflow.

### 1.7 Verify supported Python interpreters

- **Tasks and files** — Reproduce the reported crash with isolated imports, repeated initialization, parsing and shutdown. Inspect `ferrosql-python/{Cargo.toml,build.rs,pyproject.toml}`, `src/{lib,modules,expressions}.rs`. Add `tools/check_import.py` for subprocess smoke tests.
- Test supported CPython releases from 3.10 through 3.15, including the reported uv 3.14.8 build. Distinguish interpreter, extension and dependency failures.
- **Dependencies and parallelism** — Independent interpreter environments. Run alongside 1.3–1.6.
- **Check** — `uv run --no-project --python 3.14.8 python tools/check_import.py --repeat 100` and `uv run --no-project --python 3.14.8 python tools/run_sqlglot_tests.py "$SQLGLOT_CHECKOUT" --strict`
- **Risk** — ABI compatibility does not guarantee correct initialization or shutdown. Do not advertise unsupported versions without verification.

### 1.8 Establish CI, coverage reporting and trustworthy documentation

- **Tasks and files** — Compare `sqlox/port/testing` with main in `.github/workflows/port.yml`, `tools/{build,differential,run_sqlglot_tests}.py` and `tests/python/test_differential.py`. Adapt the workflow to the current tools and read the pin from `upstream.json`.
- Add Rust checks, port-only scoring, frozen-engine ratchet, upstream tests, interpreter smoke tests and coverage. Preserve `.github/workflows/upstream.yml`. Add the external jobs in stage 2.
- Correct README status, Python feature descriptions, engine attribution, Rust example, dependency instructions and reproduction commands. Label the existing Rust facade accurately until stage 3.
- **Dependencies and parallelism** — Tooling after 1.2. Documentation can proceed independently. Keep coverage jobs isolated because `cargo llvm-cov clean --workspace` affects shared artifacts.
- **Check** — `git diff HEAD sqlox/port/testing -- tools tests/python .github/workflows` then `SQLGLOT_CHECKOUT="$SQLGLOT_CHECKOUT" python3 tests/python/test_differential.py` and `python3 tools/run_sqlglot_tests.py "$SQLGLOT_CHECKOUT" --coverage`.
- **Risk** — The proposed workflow currently permits differential failures and omits the recorded ratchet. Preserve the frozen engine until deletion.

**Stage 1 gate**

```bash
check_pin && check_rust &&
python3 tools/run_sqlglot_tests.py "$SQLGLOT_CHECKOUT" --strict &&
cargo run -q -p ferrosql-conformance --no-default-features -- --strict &&
cargo run -q -p ferrosql-conformance &&
tools/test_core_python.sh "$SQLGLOT_CHECKOUT"
```

All discovered upstream tests accounted for, only the four named exceptions permitted, every recorded case reconciled, every remaining known difference documented.

# 2. New external tests and differential findings

### 2.1 Reproduce the public corpus inventory

- **Tasks and files** — Audit `tools/{corpus,corpus_differential,differential}.py`, pin source revisions and extraction settings, capture per-source counts and checksums, regenerate `handoff/corpus.md` with aggregate results and root causes.
- Include ClickHouse, DuckDB, PostgreSQL, Spark, SQLFluff and SQLAlchemy. Check AST, normal regeneration, four target dialects and error details. Document extraction omissions and splitter limitations.
- **Dependencies and parallelism** — Stage 1. Acquisition and extraction can run per source with independent output paths.
- **Check** — `mkdir -p "$C" && python3 -I tools/corpus.py "$C/engines" && check_corpora`
- **Risk** — Source drift and changed splitting can create misleading score improvements. Require stable denominators and keep all third-party SQL external.

### 2.2 Add permanent differential and boundary tests

- **Tasks and files** — Extend `tools/differential.py` and `tests/python/test_differential.py`. Add `tools/differential_api.py` and `tests/python/test_boundaries.py`.
- Compare optimizer passes individually and as a pipeline, dialect helpers, schema, subclass overrides, metadata, numeric boundaries, recursion, exceptions and warnings. Include pretty printing, mutation and reproducible shrinking.
- Use synthetic minimal regressions derived independently from the observed behavior. Store seeds and public source identifiers without copying corpus SQL into the repository.
- **Dependencies and parallelism** — Parallel with 2.1. Separate API differential and corpus owners.
- **Check** — `check_random && python3 tools/differential_api.py "$SQLGLOT_CHECKOUT" --seed 0 --count 1000 && SQLGLOT_CHECKOUT="$SQLGLOT_CHECKOUT" python3 tests/python/test_boundaries.py`
- **Risk** — Comparing string output alone misses semantic differences. Use separate reference and package processes to prevent import contamination.

### 2.3 Resolve all external differences

- **Tasks and files** — Assign regenerated findings to the relevant core and binding owners. Recheck the historical groups of 554 unported cases, 444 reference exceptions, 97 error-detail differences, 24 recursion differences and 33 other output differences.
- Match reference exceptions, including accidental Python exceptions, through typed Rust errors and PyO3 mappings. Record every irreducible discrepancy individually with source ID, reason and observed behavior. Native crashes and hangs always fail.
- **Dependencies and parallelism** — After 2.1–2.2. Partition by root cause and source file, avoiding multiple owners for one dialect implementation.
- **Check** — `check_corpora && check_random && python3 tools/differential_api.py "$SQLGLOT_CHECKOUT" --seed 1 --count 1000`
- **Risk** — The 444 reference exceptions are historical observations, not a blanket exemption. Any unresolved exception prevents an unconditional 100% parity claim.

### 2.4 Reach 100% Rust line coverage and enforce all suites

- **Tasks and files** — Extend `tools/{build,run_sqlglot_tests}.py` to run upstream and supplemental Python tests against one instrumented package. Add `tools/check_coverage.py` for machine-readable per-file and total thresholds. Cover both shipped crates.
- Use Python-derived expected values for uncovered branches. Add Rust tests only for Rust-only behavior. Account explicitly for generated code and report any exclusions separately.
- Extend `.github/workflows/port.yml` with deterministic required tests, cached pinned corpus jobs, seeded differential jobs and full coverage enforcement. Run additional seeds on schedule.
- **Dependencies and parallelism** — Coverage collection after functional fixes. Individual coverage gaps can be assigned to disjoint module owners.
- **Check** — `python3 tools/run_sqlglot_tests.py "$SQLGLOT_CHECKOUT" --strict --coverage --coverage-json target/coverage.json && python3 tools/check_coverage.py target/coverage.json --minimum 100`
- **Risk** — Instrumentation can miss subprocesses or unlinked modules. Validate the file inventory and report uncovered line counts without percentage rounding.

**Stage 2 gate** — Repeat stage 1, require all stage 2 commands to pass, reconcile every source and dialect denominator, and establish a single required CI suite that survives all subsequent restructuring.

# 3. Remove parity scaffolding and switch the Rust product

Perform this as one coordinated integration series. Preserve all tests, the reference runner, differential tools and one regression ratchet as development infrastructure.

### 3.1 Consolidate the two PyO3 packages

- **Tasks and files** — Move `crates/ferrosql-core-python/tests/test_core.py`, unique overrides and test utilities into `crates/ferrosql-python/`. Adapt `tools/test_core_python.sh` to the shipped package and shared coverage machinery. Remove the prototype crate after proving equivalent coverage.
- **Dependencies and parallelism** — Stage 2. One bindings owner. Freeze competing test-harness changes.
- **Check** — `tools/test_core_python.sh "$SQLGLOT_CHECKOUT" --coverage && check_upstream && check_rust`
- **Risk** — Prototype-only override behavior or test assertions could disappear during migration. Compare test IDs and assertions before removal.

### 3.2 Complete the public Rust API

- **Tasks and files** — Inventory `ferrosql-core/src/lib.rs` and all public modules against the Python surface. Move behavioral logic out of `ferrosql-python/src/*.{rs,py}` into corresponding core modules.
- Cover parsing, building and editing trees, generation, transpilation, optimization, typing, schema, lineage, diff, serialization, execution and custom dialects. Add executable Rust examples under `crates/ferrosql-core/examples/`.
- **Dependencies and parallelism** — Feature owners can work independently after agreeing on common AST and callback interfaces. Integrator owns exports.
- **Check** — `cargo test -p ferrosql-core --all-targets && cargo test -p ferrosql-core --doc && cargo tree -p ferrosql-core --no-default-features`
- **Risk** — Public modules alone do not prove usable APIs. Require representative downstream Rust programs with no Python dependency.

### 3.3 Isolate the optional sqlparser fallback

- **Tasks and files** — Extract only required fallback behavior from the old facade into `ferrosql-core/src/fallback.rs` and its `Cargo.toml`. Gate `sqlparser` behind an explicit `sqlparser-fallback` feature. Preserve normal parsing errors by default.
- **Dependencies and parallelism** — After 3.2, before removing the facade. One manifest owner.
- **Check** — `cargo test -p ferrosql-core --no-default-features && cargo test -p ferrosql-core --features sqlparser-fallback && check_recorded`
- **Risk** — An automatic fallback could conceal parity failures or accept inputs rejected by sqlglot. Keep it absent from the parity scorer and standard bindings.

### 3.4 Delete the legacy engine and obsolete guards

- **Tasks and files** — Remove `ferrosql-engine`, the old `ferrosql` facade, engine-only scorer paths, `engine` feature, obsolete `NotPorted` errors, `unported.rs`, reach guards and temporary port bookkeeping. Update manifests, lockfile and CI.
- Reconcile `passing.txt` against `passing_port.txt` by case ID. Preserve every applicable passing case and retain a single `passing.txt`.
- **Dependencies and parallelism** — After 3.1–3.3. Integrator-only operation.
- **Check** — `cargo run -q -p ferrosql-conformance -- --strict && check_rust && check_upstream`
- **Risk** — Removing scaffolding can accidentally remove real dispatch behavior, tests or legacy-only coverage. Require before-and-after case-ID comparison.

### 3.5 Apply the target layout

- **Tasks and files** — Move `crates/ferrosql-core` to `crates/ferrosql`, `crates/ferrosql-conformance` to `crates/ferrosql-parity`, and `conformance/` to `parity/`. Update imports, Cargo packages, binding dependency aliases, test paths, coverage filters, generators and workflows.
- Move `PORTING.md` to `docs/porting.md`, `handoff/` to `docs/handoff/`, and `tools/gen_*.py` to `tools/codegen/`. Update `AGENTS.md`, `PLAN.md`, README, `NOTICE` and `docs/upstream.md`.
- **Dependencies and parallelism** — After 3.4. Exclusive integration window with no concurrent source edits.
- **Check** — `check_rust && cargo run -q -p ferrosql-parity -- --strict && cargo test -p ferrosql --doc && check_upstream && check_corpora`
- **Risk** — The Rust library and Python extension share the name `ferrosql`. Verify artifact names, dependency aliases and downstream imports in clean environments.

Redefine the regression command for the remaining stages.

```bash
check_recorded() {
  cargo run -q -p ferrosql-parity -- --strict
}
check_all() {
  check_pin && check_rust && check_recorded &&
  python3 tools/run_sqlglot_tests.py "$SQLGLOT_CHECKOUT" --strict &&
  check_random && check_corpora &&
  python3 tools/differential_api.py "$SQLGLOT_CHECKOUT" --seed 0 --count 1000
}
```

**Stage 3 gate** — `check_all` plus the stage 2 coverage gate. Verify that published artifacts contain only product code and required runtime resources.

# 4. Cleanup

### 4.1 Clean implementation and generated sources

- **Tasks and files** — Audit `crates/ferrosql/src`, `crates/ferrosql-python/src`, `crates/ferrosql-parity/src` and `tools/codegen/`. Remove obsolete migration code, dead branches, duplicated tables and stale comments. Preserve upstream function boundaries, traceability and generated-source ownership.
- **Dependencies and parallelism** — Stage 3. Disjoint module owners. Generator changes precede regeneration.
- **Check** — `check_all && cargo doc --workspace --no-deps` and regenerate tables twice with `PYTHONHASHSEED=0`, requiring identical tracked outputs.
- **Risk** — Apparently redundant branches may reproduce upstream bugs or maintain observable insertion order.

### 4.2 Rewrite documentation and settle branding

- **Tasks and files** — Rewrite `docs/porting.md` remaining work, known differences, tests and coverage. Prune resolved `Open` entries in `docs/handoff/*.md`, preserving rules, examples and pitfalls. Refresh README examples, measured results, release instructions and license attribution.
- Review the four unmerged `sqlox/docs/logo` commits and `docs/pixel-logo`. Retain existing ferrosql branding unless an appropriate mark can be reused without the other wordmark.
- **Dependencies and parallelism** — Documentation and asset review can proceed alongside 4.1.
- **Check** — `git log --oneline HEAD..sqlox/docs/logo && cargo test -p ferrosql --doc && git diff --check` and execute every README reproduction command in a clean checkout.
- **Risk** — Historical measurements and old package names can survive in examples or generated documentation.

### 4.3 Retire completed branches and worktrees

- **Tasks and files** — Compare remaining `sqlox/port/testing`, `sqlox/test/corpus` and `sqlox/test/sqlfluff` changes by content and behavior. The corpus extractor already matches the remote corpus branch. SQLFluff-related tooling still differs.
- Preserve unique tests and fixes. Remove only clean, owner-released worktrees and verified obsolete branches. Handle remote deletions separately with explicit authorization.
- **Dependencies and parallelism** — After integrating all relevant changes. Single repository owner.
- **Check** — `git worktree list --porcelain && git branch -a --no-merged HEAD && git diff HEAD sqlox/test/sqlfluff -- tools/corpus_differential.py tools/differential.py`
- **Risk** — Branch ancestry misses independently incorporated changes. Never force-remove active or dirty worktrees.

**Stage 4 gate** — `check_all`, coverage gate, deterministic regeneration, current documentation and no unresolved ownership conflicts.

# 5. Nanolize

### 5.1 Establish a controlled simplification process

- **Tasks and files** — Pin and review the nanolize workflow before execution. Record initial handwritten line counts, duplicate patterns, public API inventory, Python mapping inventory and coverage. Scope transformations to maintained source.
- Protect generated tables, recorded cases, tests, exception manifests, attribution and reference mappings. Keep the repository and reference data local to the approved workflow.
- **Dependencies and parallelism** — Stage 4. One coordinator establishes scope and comparison criteria.
- **Check** — `git ls-files 'crates/*/src/*.rs' 'crates/*/src/*.py' | xargs wc -l` and `rg -c '// py:' crates/ferrosql/src && check_all`
- **Risk** — Automated rewriting can optimize for fewer lines while degrading traceability, test strength or API compatibility.

### 5.2 Simplify in independently reviewable batches

- **Tasks and files** — Process helpers and utilities first, then parser/generator families, dialects, AST, optimizer, executor, bindings and development tooling. Consolidate data-only repetition, remove unused abstractions and unnecessary allocation or cloning where behavior is proven unchanged.
- Keep upstream function names, module mapping, error types, ordering and all public examples. Review every diff and discard changes without a clear maintenance benefit.
- **Dependencies and parallelism** — After 5.1. Separate batches by file ownership. Serialize shared AST, dispatch and manifest changes.
- **Check** — `git diff --check && check_all` plus the stage 2 coverage command after each integrated batch.
- **Risk** — Large rewrites make regressions difficult to locate. No arbitrary line-reduction target and no changes to tests merely to accommodate simplification.

**Stage 5 gate** — Identical parity, API surface, coverage and reference traceability. Record the resulting source-size change.

# 6. Performance and memory

## 6.1 Record the baseline before optimizing

- **Tasks and files** — Add `tools/bench.py`, public synthetic workloads under `benchmarks/`, `crates/ferrosql/examples/bench.rs` and `docs/performance.md`. Use the post-nanolize revision as the optimization baseline. Optionally retain an earlier historical measurement separately.
- Build release-mode Rust and Python artifacts once. Measure native Rust and Python bindings separately, with pinned sqlglot as a reference. Exclude builds, downloads, fixture generation and oracle execution from timed regions.
- Cover cold import, first dialect use, warm tokenization, parse, generate, transpile, repeated generation, optimizer passes, execution, serialization, subclass callbacks and long-lived AST mutation.
- Include small queries, large statements, deep trees, realistic joins, malformed input and reproducible public-corpus samples across the priority dialects.
- **Dependencies and parallelism** — Stage 5. Benchmark development can be divided by workload. Run measurements on an otherwise idle, fixed machine, serially.
- **Risk** — CPU contention, thermal changes, debug builds and Python startup can dominate results.

Proposed exact baseline commands for the new benchmark harness:

```bash
export B="$(realpath -m ../ferrosql-bench)"
mkdir -p "$B"
git rev-parse HEAD > "$B/baseline-revision.txt"
rustc -Vv > "$B/rustc.txt"
python3 -VV > "$B/python.txt"
lscpu > "$B/cpu.txt"
cargo build --locked --release -p ferrosql --example bench
python3 tools/bench.py prepare --checkout "$SQLGLOT_CHECKOUT" --out "$B"
python3 tools/bench.py run --workdir "$B" --label baseline \
  --engines rust,python,sqlglot --warmup 5 --repeat 30 --seed 0
python3 tools/bench.py memory --workdir "$B" --label baseline --repeat 5
```

Record median and p95 latency, throughput, peak RSS, retained memory after repeated operations, allocation count and allocated bytes. Store workload hashes, build flags, versions and raw samples alongside results. Validate result equivalence before accepting timings.

### 6.2 Profile before choosing changes

- **Tasks and files** — Add profile support to `tools/bench.py`. Collect native CPU samples, allocation stacks and process-level memory measurements. Separate Python conversion time from native execution.
- **Dependencies and parallelism** — After 6.1. Analysis can run in parallel. Collect profiles serially.
- **Check** — `python3 tools/bench.py profile --workdir "$B" --label baseline --cpu --allocations`
- **Risk** — Profilers add overhead. Use profiles to attribute cost and uninstrumented runs to measure improvements.

### Likely hot spots to investigate

Paths below are relative to the final `crates/ferrosql/src/` layout unless otherwise indicated. These are hypotheses from code inspection.

| Priority | Files | What to measure and potentially improve |
|---|---|---|
| 1 | `generator/mod.rs`, `ast/core.rs` | Generation copies the root before preprocessing. Measure full-tree copying, temporary nodes and arena growth across repeated `.sql()` calls. Preserve input immutability. |
| 2 | `executor/python.rs`, `executor/context.rs`, `executor/table.rs` | Table clones and `sink.rows.clone()` around the existing lines 231, 418–438 and 647–649. Measure join, grouping and projection memory amplification. |
| 3 | `tokenizer_core.rs`, `tokens.rs`, `trie.rs` | Character buffers, substring creation, Unicode classification, ordered lookups and temporary strings. Measure allocation per token and cache hit rates. |
| 4 | `dialects/mod.rs`, `dialect_tokenizers.rs` | Cold configuration initialization, thread-local reuse and custom configuration handling. Existing caches make unconditional rebuilding an unlikely primary issue. |
| 5 | `ast/{core,handle,walk,builders}.rs` | Node size, argument storage, subtree copies, traversal buffers, cross-arena grafts and retained unreachable nodes. |
| 6 | `parser/{mod,expr,query,primary,functions}.rs` | Lookahead, token-text copies, speculative parsing, backtracking and repeated AST construction. |
| 7 | `generator/{mod,expr,query}.rs`, `generators/` | Intermediate strings, repeated formatting, argument cloning and nested SQL concatenation. |
| 8 | `optimizer/{scope,resolver,qualify_columns,annotate_types,simplify}.rs` | Repeated tree walks, scope reconstruction, structural comparisons and fixed-point iterations. Preserve rule order. |
| 9 | `ferrosql-python/src/{expressions,overrides,builders,api}.rs` | Python object creation, callback conversion, arena copying, reference retention and repeated boundary crossings. |
| 10 | `serde.rs`, `diff.rs`, `lineage.rs` | Temporary representations, structural hashing, repeated comparisons and large intermediate collections. |

### 6.3 Optimize measured CPU costs

- **Tasks and files** — Tackle the highest attributable CPU cost first. Prefer borrowing, buffer reuse, capacity planning and avoiding repeated equivalent computations. Preserve observable ordering, mutation and Python algorithms.
- **Dependencies and parallelism** — After 6.2. Independent tokenizer, executor and binding experiments can proceed concurrently. Benchmark candidates serially against the same baseline.
- **Check** — `python3 tools/bench.py run --workdir "$B" --label candidate --engines rust,python --warmup 5 --repeat 30 --seed 0 && python3 tools/bench.py compare --workdir "$B" --base baseline --candidate candidate && check_all`
- **Risk** — Corpus-specific optimizations may regress short queries or alter error behavior. Require improvements beyond measured run-to-run noise.

### 6.4 Reduce peak and retained memory

- **Tasks and files** — Prioritize measured arena growth, subtree duplication, executor row storage and Python handle retention. Validate repeated parse/drop cycles, repeated generation on one tree, callbacks, large joins and exception paths.
- **Dependencies and parallelism** — After the allocation profile. Coordinate with CPU work whenever ownership or AST layout changes.
- **Check** — `python3 tools/bench.py memory --workdir "$B" --label candidate --repeat 5 && python3 tools/bench.py compare --workdir "$B" --base baseline --candidate candidate && check_all`
- **Risk** — Reduced allocation can increase retained capacity. Shared storage can violate isolation or parent identity. Track both peak and steady-state RSS.

### 6.5 Establish performance regression protection

- **Tasks and files** — Publish reproducible aggregate results in `docs/performance.md`. Add a dedicated benchmark workflow with a stable runner, representative workload subset and noise-calibrated thresholds. Preserve full measurements outside the repository.
- **Dependencies and parallelism** — After accepted optimizations. Documentation and CI can proceed independently.
- **Check** — `python3 tools/bench.py compare --workdir "$B" --base baseline --candidate candidate --strict && check_all`
- **Risk** — Shared CI hardware produces noisy timings. Enforce performance thresholds only after measuring variance.

# 7. Release gate

This completes the P4 publication TODO after the six roadmap stages.

- **Tasks and files** — Prepare `Cargo.toml`, `crates/ferrosql/Cargo.toml`, `crates/ferrosql-python/{Cargo.toml,pyproject.toml}`, `NOTICE`, README and `.github/workflows/release.yml`. Keep the parity crate unpublished.
- Build and smoke-test wheels across supported Python versions and platforms. Test the packaged Rust crate from an independent consumer.
- Add a minimal Rust CLI for the static image if no executable exists at release time. Add `Dockerfile` using a musl release binary and `FROM scratch`. Verify static linking and actual SQL processing.
- **Dependencies and parallelism** — After all gates. Rust packaging, wheel matrix and musl image can run in parallel. Publish only from the same verified release revision with explicit release authorization.
- **Check** —

```bash
check_all
cargo publish --dry-run -p ferrosql
maturin build --release --locked -m crates/ferrosql-python/Cargo.toml
cargo build --locked --release --target x86_64-unknown-linux-musl -p ferrosql-cli
docker build -t ferrosql:release .
docker run --rm ferrosql:release 'SELECT 1'
```

- **Risk** — Wheel ABI issues, crate packaging omissions, native dependencies and an image without a usable executable. Verify installed artifacts independently of the source checkout.

**Completion criteria:** all named parity gates satisfied, 100% measured Rust line coverage, permanent external regression tests, one pure-Rust product library, thin Python bindings, one development scorer and ratchet, documented remaining differences, reproducible performance improvements and verified release artifacts under the name **ferrosql**.