# pyswitch: the `ferrosql` package on `ferrosql-core`

Files: `crates/ferrosql-python/src/{lib,api,errors,builders,anonymize,ported,expressions}.rs`,
`dialects.py`, `expressions.py`, the stand-in `compat/sqlglot/__init__.py`, and
`tools/{run_sqlglot_tests,build}.py` (unittest count, from port/testing).
The package no longer depends on `ferrosql-engine` or `crates/ferrosql`.

Run: `python3 tools/run_sqlglot_tests.py <sqlglot checkout>` (builds into `target/venv-X.Y`).

## Rules (sqlglot file::function)
- `__init__.py::parse_one/transpile`: `read or dialect`; `write or read` when `identity`. Several
  statements of `parse_one` become a `Block`.
- `dialects/dialect.py::Dialect.get_or_raise`: a dialect is a name with settings, or a class or
  instance of `ferrosql.dialects`, which carries that string in `_spec`. Pitfall: `Dialects.X` is a
  `str` enum, so read its value, not `str()` of it.
- `parser.py::_warn_unsupported`, `check_errors`, `generator.py::generate`: the core only records
  (`ferrosql_core::log`); the binding hands the records to `ferrosql.parser.logger` and
  `ferrosql.generator.logger` after the tree is unlocked. Tests patch those attributes.
- `expressions/core.py::maybe_parse`: builders parse strings in the binding and call the core builder
  with nodes. Pitfall: the parse already copied, so most core calls get `copy=false` or the original.
- `query.py::Select.where` and friends: conditions drop `None` and `""`.
- A pyo3 function assigned as a class attribute does not bind `self`: wrap it in a lambda.
- No Python code may run inside `Handle::with` (the arena is locked).

## Open
- Not bound, although the core has it now: `optimizer` (annotate_types, simplify, schema,
  normalize, qualify helpers), `diff`, `serde` (dump, load, pickle), `jsonpath`, `helper` functions.
  This is the largest group of failing tests (optimizer 194, docs 105, executor 60, lineage 52).
- `sqlglot.Parser`, `Generator`, `Tokenizer` subclasses, `Dialect.classes`, class attributes of
  dialects (`DuckDB.Generator`, `TIME_MAPPING`) are missing. A `Dialect` subclass that overrides
  one of them fails when used.
- Builders missing: `func`, `expand`, `replace_tables`, `replace_placeholders`, `table_name`,
  `rename_table`, `rename_column`, `values`, `case`, `insert`, `update`, `delete`, `merge`,
  `to_interval`, `Properties.from_dict`, `ctas`, `hint`, `lock`. The core has most of them.
- `schema=` on `parse` and `transpile`, the `sqlglot.pretty` global.
- `crates/ferrosql-core-python` still exists; `ferrosql-python` covers its API except user
  overrides (`overrides.rs`). Move that and `tests/test_core.py` over, then delete the crate.

## Known differences from sqlglot
- Importing the extension segfaults on CPython 3.14.8 (uv build) on this machine, and works on
  3.15.2. Not investigated, and not compared with the package before the switch.
- `Generator` options are checked when SQL is generated; unknown ones raise `TypeError`.
- A list of `into` classes reports `into_expression` as the core names it.
- Parsing builds the tokenizer tables on every call (`TokenizerCore::_init_core`): slow.
