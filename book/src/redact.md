# Redaction and fingerprints

A ferrosql extra: sqlglot has neither. `redact` writes a query without its values, to log or share it.
`fingerprint` adds a digest, to group queries that differ only in their values.

```python
{{#include ../../examples/python/redact.py}}
```

## What is redacted

- Every literal except `TRUE`, `FALSE` and `NULL` becomes `?`: strings of every kind (hex, bit,
  national, raw, heredoc), numbers with their sign, the value of an interval or a typed date, type
  parameters such as `DECIMAL(10, 2)`, JSON paths, positional parameters and `SET` values.
- An `IN` list of only literals becomes `IN (?)`.
- Comments and optimizer hints are dropped.
- Time units stay (`DATE_TRUNC('MONTH', d)`).

**Names stay**: tables, columns, aliases, fields, named parameters and functions, quoted or not. A
value written as a name is not found, for example a path in ``delta.`/mnt/x` ``, or in DuckDB a
string in double quotes, which is a name there.

## Refuse rather than leak

You get an error, never a partial result, when the SQL does not parse, when a statement is only kept
as raw text (`VACUUM`, `CALL`, `EXPLAIN` and other commands), when the dialect cannot write a part of
it, or when a value could survive in the output. This also refuses some harmless queries, such as a
struct literal whose keys the dialect writes as strings. Errors and logs hold none of the SQL.

A tree does not remember that a name was written as a string (`AS 'x'`). Where you have the SQL,
pass the SQL.

## What a fingerprint means

Equal fingerprints mean equal redacted SQL in the same dialect. This is **not semantic
equivalence**: `a AND b` and `b AND a` differ, so do `t` and `T`, and `DECIMAL(10, 2)` and
`DECIMAL(18, 4)` are the same. The digest starts with its version (`v1:`), which changes when the
canonical form does, for example after an update of the parser or generator. Compare digests of one
version only. It is FNV-1a, not a cryptographic hash.

## Rust

```rust
{{#include ../../crates/ferrosql/examples/redact.rs:main}}
```
