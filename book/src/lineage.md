# Column lineage

`lineage(column, sql, schema=...)` returns the node of an output column. `walk()` goes down to the
source columns.

```python
{{#include ../../examples/python/column_lineage.py}}
```
