# Transpile between dialects

`transpile` returns one string per statement. Databricks and DuckDB first:

```python
{{#include ../../examples/python/transpile.py}}
```

Built-in dialects include `databricks`, `duckdb`, `postgres`, `datafusion`, `snowflake`, `bigquery`, and `tsql`.
