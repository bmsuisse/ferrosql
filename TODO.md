# TODO

Detailed plan: [docs/todo-plan.md](docs/todo-plan.md)

As of 2026-12-24 (main `6db41e5`): sqlglot's tests 1898/1917, recorded cases 48836/48924, corpora 479280/480432.
Items were checked by reading code, nothing was built. *(unverified)* = taken from older notes.

## In progress
- [ ] optimizer, schema and executor tests of sqlglot
- [ ] Athena tokenizer hook and lazy dialect load
- [ ] remaining 88 recorded cases
- [ ] 1,152 corpus mismatches (`handoff/corpus.md`, written at `70d705f`, so partly stale)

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
- [ ] Add build and test CI: `.github/workflows` only has `upstream.yml`
- [ ] `port/testing` (remote `sqlox`): bring over `port.yml`; compare its `tools/` and test changes with main's
- [ ] Run the sqlglot tests, recorded-case ratchet and corpus tools in that CI
- [ ] Measure coverage of the shipped package: `tools/test_core_python.sh --coverage` only covers `ferrosql-core-python`
- [ ] Reach 100% coverage (PLAN goal), with tests for lines sqlglot's tests miss
- [ ] Differential runs against Python for optimizer rules and dialect helpers *(unverified)*

## P2: README
- [ ] Status table is stale (29,181/47,817 and 374/1,917)
- [ ] "Missing from Python" (expressions, builders, optimizer, custom dialects) is stale
- [ ] "Engine is derived from polyglot-sql, with sqlparser fallback" is false for the Python package
- [ ] Rust example and `git` dependency use the `ferrosql` facade, which is still the old engine
- [ ] Re-check "Reproduce the numbers", including the runner's `def test_` count *(unverified)*

## P3: switch Rust to the port and restructure (PLAN "Target layout", in this order)
- [ ] Merge open port work and remove finished worktrees (`opt2` and `athena` have uncommitted changes)
- [ ] Move `ferrosql-core-python` tests, overrides and coverage script to `ferrosql-python`, then delete the crate
- [ ] Make the whole sqlglot feature set public Rust API, usable without Python *(unverified how far)*
- [ ] sqlparser fallback behind a cargo feature of the port (`ferrosql-core` has no dependencies today)
- [ ] Delete `ferrosql-engine` and the old `ferrosql` facade; scorer drops its default `engine` feature
- [ ] Rename `ferrosql-core` to `ferrosql`, `ferrosql-conformance` to `ferrosql-parity`, `conformance/` to `parity/`
- [ ] Keep one ratchet file (`passing.txt` or `passing_port.txt`)
- [ ] Move `PORTING.md` and `handoff/` under `docs/`, `tools/gen_*.py` under `tools/codegen/`; update `NOTICE`, README credits

## P4: docs and release
- [ ] Rewrite `PORTING.md` "The remaining work", "Known differences" and "Tests and coverage" (stale)
- [ ] Prune closed "Open" notes in `handoff/*.md`
- [ ] Decide on `sqlox/docs/logo` (3 banded logo commits and one more, not on main); delete merged and old `sqlox` branches
- [ ] `sqlox/test/corpus` and `test/sqlfluff`: delete if `tools/corpus*.py` replaces them *(unverified)*
- [ ] Publish wheels and crate; static musl image (PLAN P7)

## Accepted exceptions
- `test_sqlglotc` (3): tests sqlglot's mypyc build. `test_typing` (1): reads `sqlglot.typing` sources.
