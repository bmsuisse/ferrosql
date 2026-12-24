# Python binding owners

Paths are under `crates/ferrosql-python/`. Edit only your own files. The logic belongs in
`ferrosql-core` (public API with a Rust example first); these files only convert types.

| Owner | Files | sqlglot tests |
|---|---|---|
| A optimizer, schema | `src/optimizer.rs`, `src/optimizer.py` | `test_optimizer`, `test_schema`, `test_typing` |
| B dialect callbacks, subclassing, tokens | `src/overrides.rs`, `src/dialects.py`, `src/tokens.rs` | `dialects/*`, `test_tokens`, `test_generator` |
| C expressions, builders, transforms | `src/expressions.rs`, `src/expressions.py`, `src/expressions_classes.py`, `src/builders.rs`, `src/statements.rs`, `src/transforms.rs`, `src/transforms.py` | `test_expressions`, `test_build`, `test_transforms` |
| D executor, lineage | `src/executor.rs`, `src/executor.py`, `src/lineage.rs`, `src/lineage.py` | `test_executor`, `test_lineage` |
| Lead | `src/lib.rs`, `src/api.rs`, `src/errors.rs`, `src/anonymize.rs`, `src/time.rs`, `src/modules.rs`, `src/modules.py`, `compat/sqlglot/__init__.py`, `Cargo.toml`, `tools/` | everything else: `test_docs`, `test_parser`, `test_transpile`, `test_serde`, `test_diff`, `test_jsonpath`, `test_helper`, ... |

## Shared signatures (ask the lead before changing one)

All `.rs` files of A, B, C and D are child modules of `expressions`, already declared, so they see
its items through `super::`:

- `Node`: the pyclass of every expression.
- `handle(&Bound<Node>) -> PyResult<Handle>`: the node's place in its tree.
- `wrap(py, &Handle) -> PyResult<Bound<Node>>`, `wrap_roots(py, Ast, &[Option<NodeId>])`.
- `input(value, Space, &mut Vec<Handle>)` and `object(py, Output)`: values into and out of a tree.
- `class_of(&Bound<PyType>) -> PyResult<(Kind, Option<&'static Subclass>)>`.
- `crate::api::{resolve, parse_one, generator_options, emit_logs}`, `crate::errors::to_py`.

No Python code may run inside `Handle::with`: convert before and after. A `NodeId` is only valid
inside the `with` call that gave it.

## Adding things

- Rust functions: add them in your own `register(module)`. They appear in `ferrosql.expressions`.
- Python modules: in your own `.py`, `_module("optimizer.qualify", qualify, ...)`. The compat shim
  offers every `ferrosql.<name>` as `sqlglot.<name>`, so it needs no edit. `_parent` is the
  `ferrosql` module; files do not see each other's globals.
- A new exception, a `lib.rs` export or a shim alias that is not a module: ask the lead.

## Build and test

Cargo commands go through the `slot` script of your task file.

- Build and count: `tools/build.py` (maturin, into `target/venv-X.Y`), then
  `python3 tools/run_sqlglot_tests.py SQLGLOT_CHECKOUT`. Takes several minutes; `test_optimizer`
  is most of it in a debug build.
- One module: run `unittest` from that venv with `crates/ferrosql-python/compat` and the checkout
  first on `sys.path`, `PYTHONDONTWRITEBYTECODE=1 PYTHONHASHSEED=0`.
- Do not copy a `cargo build` library by hand and import it: it links libpython and segfaults under
  another Python. The maturin build does not.
- `cargo fmt`, `cargo clippy -p ferrosql-core -p ferrosql-python --all-targets -- -D warnings`.
