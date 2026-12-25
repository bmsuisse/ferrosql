# Parse and generate

`parse_one` turns SQL into a tree, and `.sql()` turns a tree into SQL. `parse` returns one tree per
statement. You can also build a tree with `select`, `from_`, `where` and the other builders.

```python
{{#include ../../examples/python/parse_generate.py}}
```
