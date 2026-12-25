# Changelog

## 0.1.1

- Fixed: a few KB of SQL could make `partial_lineage`, `query_facts`, `check`, `output_schema` and
  `join_lineage` take gigabytes of memory, which could end the process, or minutes. Such a query is
  now an error, or marked as incomplete or unchecked. Wide select lists, chained lateral aliases and
  wide CTEs are no longer quadratic.
- Lower limits for these functions: SQL of more than 500,000 tokens is refused. Memory counts
  towards the limit on work, so an ambiguous column over very many joins reaches it earlier.
  `output_schema` leaves the types out for a query of about 25,000 columns or more.
- Fixed: the column list of a CTE reference, `FROM c AS r(b, a)`, was ignored, which gave wrong
  sources or an unknown column. `lineage` still ignores it, as sqlglot does.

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
