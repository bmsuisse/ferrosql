# Custom dialects

Subclass a dialect and override its `Parser` or `Generator`, as in sqlglot. Pass the class as `read`
or `write`. Python only.

Two limits: overriding the `Tokenizer` is not ported, and the dialect is not found by its name.
A custom dialect cannot be cached, and batches with one run serially.

```python
{{#include ../../examples/python/custom_dialect.py}}
```
