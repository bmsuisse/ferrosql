# TODO

Detailed plan: [docs/todo-plan.md](docs/todo-plan.md)

As of 2026-12-24 (main `6db41e5`): sqlglot's tests 1898/1917, recorded cases 48836/48924, corpora 479280/480432.
Items were checked by reading code, nothing was built. *(unverified)* = taken from older notes.

## In progress
- [ ] optimizer, schema and executor tests of sqlglot
- [ ] Athena tokenizer hook and lazy dialect load
- [ ] remaining 88 recorded cases
- [ ] External corpora (PLAN.md): no real difference on the four priority targets. With `--targets all` on the
  postgres, spark, sqlfluff and SQLAlchemy inputs: 108 not ported (`show_sql`, Exasol `dayofweek` and others),
  103 starrocks table-level PRIMARY KEY, 44 athena/dune/trino empty `ELSE ;`, 19 mysql `NATURAL FULL JOIN`
  error type, 8 doris `TO_DATE`, then dune `DELETE`, snowflake parentheses, sqlite `JULIANDAY`
- [ ] Full `--targets all` run over the ClickHouse and DuckDB inputs

## P1: parity
- [ ] List every remaining sqlglot test failure with its reason (PLAN stage 6)
- [ ] Remove the 83 `not_ported(..)` sites in `ferrosql-core/src`, and the class overrides `unported.rs` still rejects
- [ ] Integers, hex literals and decimals beyond 128 bits raise `NotPorted`
- [ ] Recursion limits are fixed (parse 200, generate 2000), not Python's
- [ ] sqlglot's own crashes in the corpora (444): copy the behaviour or list each as an exception
- [ ] `ParseError.errors` is `None` where sqlglot gives `[]` *(unverified)*
- [ ] Parsing rebuilds the tokenizer tables on every call: slow *(unverified)*
- [ ] Import segfaults on CPython 3.14.8 (uv build), and 3.14 is advertised in `pyproject.toml` *(unverified)*
- [ ] Python subclass gaps: built-in `FUNCTIONS`/`TRANSFORMS`, data attributes, custom `Schema`, `TypeAnnotator` state *(unverified)*

## P2: CI and coverage
- [ ] Measure coverage in CI: `tools/run_sqlglot_tests.py --coverage` reports it, nothing enforces it
- [ ] Reach 100% coverage (PLAN goal), with tests for lines sqlglot's tests miss
- [ ] Differential runs against Python for optimizer rules and dialect helpers *(unverified)*

## P2: README
- [ ] Status table is stale (29,181/47,817 and 374/1,917)
- [ ] "Missing from Python" (expressions, builders, optimizer, custom dialects) is stale
- [ ] README still describes `crates/ferrosql-engine` and a facade over it; both are gone
- [ ] Re-check "Reproduce the numbers", including the runner's `def test_` count *(unverified)*

## P3: switch Rust to the port and restructure (PLAN "Target layout", in this order)
- [ ] Merge open port work and remove finished worktrees (`opt2` and `athena` have uncommitted changes)
- [ ] Make the whole sqlglot feature set public Rust API, usable without Python *(unverified how far)*
- [ ] sqlparser fallback behind a cargo feature of the port (the old facade, `crates/ferrosql/src/transpile` at `0396367`, has the earlier fallback)
- [ ] Rename `ferrosql-core` to `ferrosql`, `ferrosql-conformance` to `ferrosql-parity`, `conformance/` to `parity/`
- [ ] Move `PORTING.md` under `docs/`, `tools/gen_*.py` under `tools/codegen/`; update README credits

## P4: docs and release
- [ ] `crates/ferrosql-python/tests/diff_expressions.py` is run by nothing and fails at its first check
- [ ] Decide on `sqlox/docs/logo` (3 banded logo commits and one more, not on main); delete merged and old `sqlox` branches
- [ ] `sqlox/test/corpus` and `test/sqlfluff`: delete if `tools/corpus*.py` replaces them *(unverified)*
- [ ] Publish wheels and crate; static musl image (PLAN P7)

## Accepted exceptions
- `test_sqlglotc` (3): tests sqlglot's mypyc build. `test_typing` (1): reads `sqlglot.typing` sources.
