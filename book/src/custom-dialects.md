# Custom dialects

Subclass a dialect and override its `Tokenizer`, `Parser` or `Generator`, as in sqlglot. Pass the class as `read`
or `write`. In Rust there are no subclasses:
implement the `Overrides` trait instead, see [below](#rust).

Two limits: a `Tokenizer` override that would change how SQL is quoted or escaped is not ported
(nor is `JSONPathTokenizer`), and the dialect is not found by its name.
In Python, a custom dialect cannot be cached, and batches with one run serially.

```python
{{#include ../../examples/python/custom_dialect.py}}
```

## Rust

Implement `Overrides` and set it as the dialect's `user`.

```rust
{{#include ../../crates/ferrosql/examples/custom_dialect.rs:main}}
```
