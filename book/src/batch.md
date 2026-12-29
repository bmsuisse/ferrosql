# Batch, async and cache

sqlglot has none of these.

- `transpile_many`, `parse_many`, `optimize_many`: many statements on `threads` threads
  (default: one per CPU).
- `atranspile`, `aparse`, `aparse_one`, `aoptimize`, `aexecute` and `a*_many`: awaitables. Cancelling
  one drops a job that has not started; a running job finishes unobserved.
- `Transpiler`, `Optimizer`: settings are fixed when you create them, `cache=N` keeps the last N
  results.

In Rust, the awaitables are the methods of `ferrosql::tokio::Pool`, behind a feature:
`cargo add ferrosql --features tokio`.

```python
{{#include ../../examples/python/batch_async_cache.py}}
```
