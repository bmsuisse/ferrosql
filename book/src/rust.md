# Rust usage

`ferrosql` is the crate to depend on. The other `ferrosql-*` crates are internal and may change in
any release. A dialect is looked up by name
with `Dialect::get_or_raise`; `""` is the base dialect. Run an example from a clone with
`cargo run -p ferrosql --example transpile`.

All examples, Python and Rust, are listed in the
[examples index](https://github.com/bmsuisse/ferrosql/blob/main/examples/README.md).

## Quickstart

```rust
{{#include ../../crates/ferrosql/examples/quickstart.rs:main}}
```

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

## Custom dialects and differences

See [Custom dialects](custom-dialects.md) and [Differences from sqlglot](differences.md).

## Optimize

```rust
{{#include ../../crates/ferrosql/examples/optimize.rs:main}}
```

## Column lineage

```rust
{{#include ../../crates/ferrosql/examples/column_lineage.rs:main}}
```

## Batch, cache and async

The awaitables, `ferrosql::tokio`, need the `tokio` feature: `cargo add ferrosql --features tokio`.

```rust
{{#include ../../crates/ferrosql/examples/batch_async_cache.rs:main}}
```
