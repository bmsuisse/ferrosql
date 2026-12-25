# Changelog

## 0.2.0

- Arg keys that no expression class declares no longer leak: they are freed with their tree.
- `sql("athena", copy=False)` rewrites the tree for statements that are written as Hive, as sqlglot does.
- A panic inside `redact` can no longer leave warnings quoting the SQL in the thread's log records.

Breaking changes of the Rust API:

- `ast::Args` is `Dict<Cow<'static, str>>` (`ast::Key`), so `Dict::entries` yields `Cow` keys.
- `Node::arg_key` is `Option<Key>`: compare with `node.arg_key.as_deref() == Some("this")`.
- `UnexpectedKeyword::key` is `Key`.
- `ast::ChildCursor` is no longer `Copy`.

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
