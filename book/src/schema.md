# Output columns and pipelines

Two ferrosql extras over [column lineage](lineage.md): sqlglot has no counterpart.

## Columns a query returns

`output_schema` gives the names and types of a query's columns from the schema of its tables,
without running it.

```python
{{#include ../../examples/python/output_schema.py}}
```

A type is `None` when it is not known: the schema lacks it, a function is not known, the value is
a plain `NULL`, or the sources of the column are not all known. Types are those of sqlglot's
`annotate_types`, which may differ from the engine's in detail. Where `complete` is false, a `*`
in the list stands for columns whose number and names are not known.

As in [column lineage](lineage.md), the query is taken to run: a name only one source can be seen
to have is that source's.

## Across statements

In Rust, `join_lineage` follows each column a `CREATE TABLE ... AS`, `CREATE VIEW ... AS` or
`INSERT` writes back to the tables no statement writes.

```rust
{{#include ../../crates/ferrosql/examples/output_schema.rs:main}}
```

Check `is_complete` before relying on a column's sources:

- `cyclic`: the column comes, directly or through other tables, from itself. `sources` then has
  the column where the walk closed
- `unresolved`: the gaps of every statement on the way
- a column named `*` holds what could not be placed: `UPDATE`, `MERGE`, a clone, or an `INSERT`
  by position when neither the schema nor a `CREATE ... AS` names the table's columns

Tables are matched by name as written, after the dialect's case rules: `t` and `main.t` are two
tables, and `USE` is not applied. Statement order does not matter. `DELETE`, `COPY` and other
statements are not followed. A struct field read from a written table counts as the whole column.
