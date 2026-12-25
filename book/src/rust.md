# Rust usage

The `ferrosql` crate is `ferrosql-core` under the product's name. A dialect is looked up by name
with `Dialect::get_or_raise`; `""` is the base dialect. Run an example from a clone with
`cargo run -p ferrosql --example transpile`.

## Transpile

```rust
{{#include ../../crates/ferrosql/examples/transpile.rs:main}}
```

## Parse and generate

```rust
{{#include ../../crates/ferrosql/examples/parse_generate.rs:main}}
```

## Walk and edit the AST

```rust
{{#include ../../crates/ferrosql/examples/walk_ast.rs:main}}
```

## Optimize

```rust
{{#include ../../crates/ferrosql/examples/optimize.rs:main}}
```

## Column lineage

```rust
{{#include ../../crates/ferrosql/examples/column_lineage.rs:main}}
```

## Batch, cache and async

```rust
{{#include ../../crates/ferrosql/examples/batch_async_cache.rs:main}}
```
