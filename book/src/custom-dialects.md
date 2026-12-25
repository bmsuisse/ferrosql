# Custom dialects

Subclass a dialect and override its `Tokenizer`, `Parser` or `Generator`, as in sqlglot. Pass the class as `read`
or `write`. Python only.

Two limits: a `Tokenizer` override that would change how SQL is quoted or escaped is not ported
(nor is `JSONPathTokenizer`), and the dialect is not found by its name.
A custom dialect cannot be cached, and batches with one run serially.

```python
{{#include ../../examples/python/custom_dialect.py}}
```
