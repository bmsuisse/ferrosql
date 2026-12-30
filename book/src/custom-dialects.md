# Custom dialects

Subclass a dialect and override its `Tokenizer`, `Parser` or `Generator`, as in sqlglot. Pass the class as `read`
or `write`, or its lowercased class name. In Rust there are no subclasses:
implement the `Overrides` trait instead, see [below](#rust).

A `Tokenizer` override that would change how SQL is quoted or escaped is not ported
(nor is `JSONPathTokenizer`).
Class attributes of the dialect work when they are flags, numbers, `NORMALIZATION_STRATEGY`, `NULL_ORDERING` or
`NORMALIZE_FUNCTIONS`; those of its `Generator` when they are flags, strings, `STRUCT_DELIMITER` or `TYPE_MAPPING`,
also set on a built in class or on `self` inside a method or `__init__`. Everything else of sqlglot's `Dialect`, `Parser` and
`Generator` which ferrosql would not see raises `NotImplementedError` as soon as it is set: the parser is Rust and
calls only `FUNCTIONS`, the generator only `TRANSFORMS` and the `<key>_sql` methods. So does `execute` with a dialect
that overrides anything.
In Python, a custom dialect cannot be cached, and batches with one run serially.

```python
{{#include ../../examples/python/custom_dialect.py}}
```

## Rust

Implement `Overrides` and set it as the dialect's `user`.

```rust
{{#include ../../crates/ferrosql/examples/custom_dialect.rs:main}}
```
