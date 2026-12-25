# Walk and edit the AST

`find` and `find_all` search a tree by node class. `transform` and the builder methods return a copy,
`replace` changes the tree itself.

```python
{{#include ../../examples/python/walk_ast.py}}
```
