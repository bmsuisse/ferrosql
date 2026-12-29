# Installation

## Python

Python 3.10 or later. The wheels need no Rust toolchain.

```sh
uv pip install ferrosql   # or: pip install ferrosql
```

## Rust

```sh
cargo add ferrosql
```

For the async API, add `--features tokio`.

## TypeScript and C#

Both are built from a checkout for now and need a Rust toolchain: see the READMEs of
[the Node and Bun package](https://github.com/bmsuisse/ferrosql/tree/main/crates/ferrosql-node) and
[the .NET package](https://github.com/bmsuisse/ferrosql/tree/main/dotnet).
