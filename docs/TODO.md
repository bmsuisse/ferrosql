# TODO

Current sqlglot test and recorded-case scores: README "Status". Corpus rates: `PLAN.md`.
*(unverified)* = taken from older notes.

## In progress
- [ ] External corpora (PLAN.md): no real difference on the four priority targets. With `--targets all` on the
  postgres, spark, sqlfluff and SQLAlchemy inputs: 108 not ported (`show_sql`, Exasol `dayofweek` and others),
  103 starrocks table-level PRIMARY KEY, 44 athena/dune/trino empty `ELSE ;`, 19 mysql `NATURAL FULL JOIN`
  error type, 8 doris `TO_DATE`, then dune `DELETE`, snowflake parentheses, sqlite `JULIANDAY`
- [ ] Full `--targets all` run over the ClickHouse and DuckDB inputs

## P1: parity
- [ ] Remove the `not_ported(..)` sites in `crates/ferrosql-*/src`, and the class overrides `unported.rs` still rejects
- [ ] Decimals beyond 128 bits raise `NotPorted` (`FROM t |> LIMIT 100000000000000000000000000000000000000.5`), so do string pipe limits; integers work
- [ ] Recursion limits are fixed (parse 1000, generate 2000), not Python's
- [ ] sqlglot's own crashes in the corpora (444): copy the behaviour or list each as an exception
- [ ] `ParseError.errors` is `None` where sqlglot gives `[]` *(unverified)*
- [ ] Import segfaults on CPython 3.14.8 (uv build), and 3.14 is advertised in `pyproject.toml` *(unverified)*
- [ ] Overrides in Python subclasses: tokenizer classes have no `KEYWORDS`, generator classes no `TYPE_MAPPING`, a subclass
  with its own `Tokenizer` fails, and most class flags are ignored. Flags are `&'static` in Rust, so this is a redesign
- [ ] Differences found by the coverage work: `where()` on a `Where` without a condition raises; `Table.to_column()` is
  not wired in Python; `SEARCH(a, 'x', foo => 1)` and other undeclared argument names raise; `prune_projections` twice on
  one analysis; `qualify_tables(db="a;b")`
- [ ] `ferrosql.exp` is missing (sqlglot has `sqlglot.exp`); only `ferrosql.expressions` works
- [ ] Python subclass gaps: built-in `FUNCTIONS`/`TRANSFORMS`, data attributes, custom `Schema`, `TypeAnnotator` state *(unverified)*

## P2: CI and coverage
- [ ] Measure coverage in CI: `tools/run_sqlglot_tests.py --coverage` reports it, nothing enforces it
- [ ] Reach 100% coverage (PLAN goal): `tests/python/test_coverage_*.py` compare with sqlglot at run time; 98.9% of the lines
  of core and bindings run (`--coverage --own-tests` plus cargo tests and recorded cases).
  Mostly guards on trees no parser builds, untaken `else` paths and binding macros. Do not rewrite plain branches to hide them
- [ ] `tools/differential_api.py`: CI only checks its optimizer, override, ast, numeric and deep areas for crashes (known differences)

## P3: switch Rust to the port and restructure (PLAN "Target layout", in this order)
- [ ] Merge open port work and remove finished worktrees
- [ ] Make the whole sqlglot feature set public Rust API, usable without Python *(unverified how far)*
- [ ] sqlparser fallback behind a cargo feature of the port (the old facade, `crates/ferrosql/src/transpile` at `0396367`, has the earlier fallback)
- [ ] Rename `ferrosql-core` to `ferrosql`, `ferrosql-conformance` to `ferrosql-parity`, `tests/conformance/` to `tests/parity/`
- [ ] Move `tools/gen_*.py` under `tools/codegen/`; update README credits

## P4: docs and release
- [ ] Decide on `sqlox/docs/logo` (3 banded logo commits and one more, not on main); delete merged and old `sqlox` branches
- [ ] `sqlox/test/corpus` and `test/sqlfluff`: delete if `tools/corpus*.py` replaces them *(unverified)*
- [ ] Publish wheels and crate; static musl image (PLAN P7), which first needs a CLI: there is no binary. Smoke-test wheels on every advertised Python
- [ ] Performance (PLAN): measure a baseline before optimizing; first suspects are generate copying the tree and row clones in the executor *(unverified)*

## Accepted exceptions
- `test_sqlglotc` (3): tests sqlglot's mypyc build. `test_typing` (1): reads `sqlglot.typing` sources.
