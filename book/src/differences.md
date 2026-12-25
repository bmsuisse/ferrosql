# Differences from sqlglot

ferrosql ports sqlglot v30.41.0 (commit `e43ff35`).

- You import `ferrosql` instead of `sqlglot`.
- Some sqlglot code is not ported and raises `NotImplementedError`.
- A `Tokenizer` override that would change how SQL is quoted or escaped is not ported.
- A custom dialect has to be passed as a class (`write=My`), its name (`write="my"`) is not found.
- In three lineage cases of sqlglot's tests the child nodes come in another order. In sqlglot it
  follows Python's set order.
- `ferrosql-core` has no global `sqlglot.pretty` setting.
- Some of sqlglot's open bugs are [fixed](https://github.com/bmsuisse/ferrosql/blob/main/docs/fixes.md), so their output differs.
- New: [batches, awaitables and caches](batch.md).

```python
{{#include ../../examples/python/differences.py}}
```

The same limits in Rust:

```rust
{{#include ../../crates/ferrosql/examples/differences.rs:main}}
```
