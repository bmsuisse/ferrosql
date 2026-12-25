# Optimizer and schemas

`optimize` rewrites a query: it qualifies columns, expands `*` and simplifies conditions. The schema
maps each table to its columns and their types. A column it cannot resolve raises `OptimizeError`.

```python
{{#include ../../examples/python/optimize.py}}
```
