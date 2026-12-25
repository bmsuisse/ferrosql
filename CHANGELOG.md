# Changelog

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
