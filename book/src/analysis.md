# Analyze many queries against one schema

ferrosql extras: sqlglot has no counterpart. `partial_lineage` traces each output column to physical
columns and says why where it cannot, `join_lineage` follows columns through the tables a set of
scripts writes, and `query_blocks` takes a query apart, one block per `SELECT`.

```python
{{#include ../../examples/python/analysis.py}}
```

## Load once

`AnalysisSchema(tables, dialect=None, incomplete=())` takes the tables as [`check`](check.md) does
and parses their names once. It has `check`, `output_schema`, `partial_lineage`, `query_blocks`,
`join_lineage` and `query_facts`, which read queries in its dialect. Build a new one when the tables
change. The functions of the same names load the schema on every call.

## Batches

`check_many`, `output_schema_many`, `partial_lineage_many`, `query_blocks_many` and
`join_lineage_many` use one thread per CPU (`threads=` to change it) without the GIL. Each input gets
its own result; with `return_errors=True` also its own exception. The results are turned into Python
objects one after another, so queries with large results gain less. A custom dialect with Python
overrides runs on one thread.

## Results

The classes are typed in `ferrosql-stubs`. SQL text is only written when `.sql` of a `SqlPart` is read,
with the names as the analysis normalized them. Unlike `query_facts`, it keeps the literals.
The limits on the size and depth of a query are those of the Rust functions.
