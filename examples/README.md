# Examples

Each topic exists in Python and Rust. The Rust files live in the crate, so that the published crate
includes them. Run the commands from the repository root; Python needs the built package
(`uv sync`).

| Topic | Python | Rust |
| --- | --- | --- |
| quickstart | [`uv run python examples/python/quickstart.py`](python/quickstart.py) | [`cargo run -p ferrosql --example quickstart`](../crates/ferrosql/examples/quickstart.rs) |
| transpile | [`uv run python examples/python/transpile.py`](python/transpile.py) | [`cargo run -p ferrosql --example transpile`](../crates/ferrosql/examples/transpile.rs) |
| parse_generate | [`uv run python examples/python/parse_generate.py`](python/parse_generate.py) | [`cargo run -p ferrosql --example parse_generate`](../crates/ferrosql/examples/parse_generate.rs) |
| walk_ast | [`uv run python examples/python/walk_ast.py`](python/walk_ast.py) | [`cargo run -p ferrosql --example walk_ast`](../crates/ferrosql/examples/walk_ast.rs) |
| optimize | [`uv run python examples/python/optimize.py`](python/optimize.py) | [`cargo run -p ferrosql --example optimize`](../crates/ferrosql/examples/optimize.rs) |
| column_lineage | [`uv run python examples/python/column_lineage.py`](python/column_lineage.py) | [`cargo run -p ferrosql --example column_lineage`](../crates/ferrosql/examples/column_lineage.rs) |
| custom_dialect | [`uv run python examples/python/custom_dialect.py`](python/custom_dialect.py) | [`cargo run -p ferrosql --example custom_dialect`](../crates/ferrosql/examples/custom_dialect.rs) |
| batch_async_cache | [`uv run python examples/python/batch_async_cache.py`](python/batch_async_cache.py) | [`cargo run -p ferrosql --example batch_async_cache`](../crates/ferrosql/examples/batch_async_cache.rs) |
| differences | [`uv run python examples/python/differences.py`](python/differences.py) | [`cargo run -p ferrosql --example differences`](../crates/ferrosql/examples/differences.rs) |
| redact | [`uv run python examples/python/redact.py`](python/redact.py) | [`cargo run -p ferrosql --example redact`](../crates/ferrosql/examples/redact.rs) |
| format | [`uv run python examples/python/format.py`](python/format.py) | [`cargo run -p ferrosql --example format`](../crates/ferrosql/examples/format.rs) |
| tstring | [`uv run --python 3.14 examples/python/tstring.py`](python/tstring.py) | [`cargo run -p ferrosql --example template`](../crates/ferrosql/examples/template.rs) |

`batch_async_cache` needs the `tokio` feature in your own project; the `cargo run` above has it
already. Rust differs from Python in these places:

- There is no subclassing: a custom dialect implements the `Overrides` trait, and `transpile` takes
  dialect names only, so parse and generate with the `Dialect` itself.
- There is no `import ferrosql` in place of `import sqlglot`: the Rust API is not sqlglot's.

## TypeScript

The package is not on npm yet, so build it first, with [Bun](https://bun.sh) 1.5 and Rust:
`cd crates/ferrosql-node && bun install && bun run build`. Then, from the repository root:

| Topic | TypeScript |
| --- | --- |
| quickstart | [`bun examples/typescript/quickstart.ts`](typescript/quickstart.ts) |
| transpile | [`bun examples/typescript/transpile.ts`](typescript/transpile.ts) |
| walk_ast | [`bun examples/typescript/walk_ast.ts`](typescript/walk_ast.ts) |
| format | [`bun examples/typescript/format.ts`](typescript/format.ts) |
| column_lineage | [`bun examples/typescript/column_lineage.ts`](typescript/column_lineage.ts) |
| facts | [`bun examples/typescript/facts.ts`](typescript/facts.ts) |

The binding has no optimizer, and its syntax tree can be read, not changed.

## C#

The package is not on NuGet yet, so the examples use the project in `dotnet/`. They need Rust and the
.NET 10 SDK. Build the native library first, `cargo build --release -p ferrosql-c`, then run from the
repository root:

| Topic | C# |
| --- | --- |
| quickstart | [`dotnet run examples/csharp/quickstart.cs`](csharp/quickstart.cs) |
| transpile | [`dotnet run examples/csharp/transpile.cs`](csharp/transpile.cs) |
| walk_ast | [`dotnet run examples/csharp/walk_ast.cs`](csharp/walk_ast.cs) |
| format | [`dotnet run examples/csharp/format.cs`](csharp/format.cs) |
| column_lineage | [`dotnet run examples/csharp/column_lineage.cs`](csharp/column_lineage.cs) |
| facts | [`dotnet run examples/csharp/facts.cs`](csharp/facts.cs) |

The package has no optimizer, and its syntax tree can be read, not changed.
