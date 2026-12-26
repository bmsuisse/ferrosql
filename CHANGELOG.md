# Changelog

## Unreleased

- `find`, `find_all`, `find_ancestor` and `find_all_in_scope` make Python objects only for the matches.
- A user's or a plugin's dialect class is found by its name wherever a dialect string is accepted, as in sqlglot.
- A dialect class's flags, numbers, `NORMALIZATION_STRATEGY`, `NULL_ORDERING` and
  `NORMALIZE_FUNCTIONS` take effect. Attributes that cannot, and `execute` with a dialect's own
  overrides, raise `NotImplementedError` instead of being ignored.

## 0.2.0

- Arg keys that no expression class declares no longer leak: they are freed with their tree.
- `sql("athena", copy=False)` rewrites the tree for statements that are written as Hive, as sqlglot does.
- A panic inside `redact` can no longer leave warnings quoting the SQL in the thread's log records.

Breaking changes of the Rust API:

- `ast::Args` is `Dict<Cow<'static, str>>` (`ast::Key`), so `Dict::entries` yields `Cow` keys.
- `Node::arg_key` is `Option<Key>`: compare with `node.arg_key.as_deref() == Some("this")`.
- `UnexpectedKeyword::key` is `Key`.
- `ast::ChildCursor` is no longer `Copy`.

### Breaking changes (Rust only; the Python package is unchanged)

The `ferrosql` crate no longer re-exports all of `ferrosql-core`. It exports a chosen list, and the
`ferrosql-*` crates below it are internal: they may change in any release. Gone from `ferrosql`:

- Modules `helper`, `trie`, `time`, `athena`, `parsers`, `generators` and `dialect_tokenizers`.
- `tokenizer_core`: everything but `TokenizerCore`.
- `ast`: `Handle`, `Session`, `GROUPED`, `GROUP_SYNTAX`, `GroupSyntax`.
- `batch`: `parallel`.
- `dialects`: everything but `Dialect`, `DIALECTS`, `Identify`, `NormalizationStrategy` and
  `Setting` (so the `helpers` module, the class and flag tables, `Attribute`, `class_attribute`,
  `split_spec`, `single_statement`, ...).
- `parser`: everything but `Parser`, `ParserOptions` and `Res` (so the submodules, `ParserHooks`,
  `into_error`, `class_repr`).
- `generator`: everything but `Generator`, `GeneratorOptions`, `Expressions` and `Sql` (so the
  submodules, `GeneratorHooks`, `SqlFn`).
- `optimizer`: the `helpers`, `py_values`, `typing` and `journal` modules.
- `executor`: the `env`, `python` and `table` modules (their types are in `executor`) and
  `python_code`.
- `log`: `log`.
- `serde`: `DATA_TYPE`, `class_name`, `class_kind`, `dtype_value`.

These option structs are now `#[non_exhaustive]`: `ParserOptions`, `GeneratorOptions`,
`optimizer::Options`, `lineage::Options`, `DiffOptions` and `ExecuteOptions`. A struct literal,
with or without `..Default::default()`, no longer compiles. Start from the default and set fields:

```rust
let mut options = GeneratorOptions::default();
options.pretty = true;
```

## 0.1.0

First release: a port of sqlglot v30.41.0 to Rust.

- Python package `ferrosql` (3.10 or later), with wheels for Linux x86_64 and aarch64, macOS arm64
  and x86_64, and Windows x64.
- Rust crate `ferrosql`, and the `ferrosql-*` crates it is made of.
- Parse, build and edit trees, transpile, optimize, lineage, diff, serialize, execute, custom dialects.
- Batches over many threads, awaitables and a result cache, which sqlglot does not have.
- Beyond sqlglot: partial lineage, checking a query against a schema, query facts, redaction and
  fingerprints, statement-by-statement reading of large scripts, output schema, t-string templating.
- Fixes for ten sqlglot issues that are open upstream, listed in `docs/fixes.md`.
- Known differences from sqlglot are listed in the README.
