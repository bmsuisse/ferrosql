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

## Round 2

File owners are now in `handoff/python-owners.md`.

- `Ast`/`Handle`: an override runs Python, so `Node.sql` copies the tree out of its handle first
  when `dialect.user` is set; holding the lock across Python would deadlock.
- `overrides.rs` hands a Python `Generator` the running Rust generator for one call. Example:
  `def select_sql(self, e): return "PICK " + self.expressions(e.expressions)`.
  Pitfall: only `sql`, `func` and `expressions(sqls)` exist on `self`.
- `tokenizer_core::cached(key, config, fun)` keeps the tables of `tokens.py::Tokenizer._init_core`
  per key and thread. Pitfall: the key must name one config.
- The segfault under CPython 3.14.8 came from a hand-copied `cargo build` library, linked to
  libpython 3.15. The maturin package imports on 3.14.8, 3.14.10 and 3.15.2.

### Differences from sqlglot
- A `Dialect` subclass that overrides the tokenizer fails when used.
- `Parser.FUNCTIONS` overrides apply only through a dialect class; changing `FUNCTIONS` or
  `TRANSFORMS` of a built-in class has no effect.
- `expand` calls callable sources before expanding, not lazily.
- Nodes held in `meta` dump as `None`; `Expr.to_s` is not ported.

### Open
`func()`, `optimizer.scope` bindings (scopes hold `NodeId`s, which handle merges invalidate),
`Tokenizer`/`Parser` subclassing beyond `FUNCTIONS`, `qualify`, `optimize`, `lineage`, executor.

## Parser tests round

- `parser.py::Parser._parse` with `schema`: `parser::schema::infer_types` qualifies and annotates a copy and
  carries types back; example `SELECT n FROM t` with `{"t": {"n": "INT"}}`. Pitfall: the SQL stays as written.
- `parser.py::Parser.parse_into`: a recursion error is raised as is, not collected into "Failed to parse into".
- `dialects/dialect.py::_Dialect._try_load`: `Dialect.get("name")` loads the entry point `sqlglot.dialects`.
- `ErrorLevel` is a Python `Enum` built by the binding.
- A user class takes its most specific base (`class Udf(Expression, Func)` is a `Func`).

### Differences from sqlglot
- `Dialect.get_or_raise` still rejects a plugin dialect's name; only `Dialect.get` and `Dialect[...]` load it.
- `Parser(...)` offers `expression` and `errors` only.
- `tests.test_sqlglotc` tests sqlglot's own mypyc `sqlglotc/setup.py`, which the port does not have.
