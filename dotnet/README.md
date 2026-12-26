# ferrosql for .NET

A SQL parser and transpiler, built in Rust and inspired by [sqlglot](https://github.com/tobymao/sqlglot)
and called over P/Invoke. .NET 8 or later.

Not on NuGet yet. To build it from a clone, with Rust and the .NET 10 SDK (for the tests):

```sh
cargo build --release -p ferrosql-c
dotnet test dotnet/Bmsuisse.Ferrosql.Tests
dotnet pack dotnet/Bmsuisse.Ferrosql
```

A package holds the native library of the machine that packed it, no other platform.

## Use

```csharp
using Bmsuisse.Ferrosql;

Sql.Transpile("SELECT TOP 5 name FROM users", new() { Read = "tsql", Write = "postgres" });
// ["SELECT name FROM users LIMIT 5"]

var schema = new Dictionary<string, string[]?> { ["users"] = ["id", "name"] };
Sql.Check("SELECT nmae FROM users", schema);
// [Diagnostic { Kind = "unknown_column", Start = 7, End = 11, Suggestions = ["name"], ... }]
```

| Method | Gives |
|---|---|
| `Transpile(sql, { Read, Write, Pretty, Identify, Strict })` | one SQL string per statement |
| `Format(sql, { Dialect, Pretty, Identify, Strict })` | the same within one dialect, pretty |
| `Parse(sql, { Dialect })` | each statement's tree as sqlglot's `dump()` |
| `Check(sql, schema, { Dialect, Incomplete })` | problems of a query, with suggestions |
| `PartialLineage(sql, { Dialect, Schema })` | the sources of each output column |
| `QueryFacts(sql, { Dialect, Redact, KnownFunctions })` | tables read and written, filters |

The names are those of the TypeScript binding. `tokenize`, `queryBlocks` and `transpileBatch` are
not offered here. Errors throw `FerrosqlException` with a `Kind`.

## C

The library is usable from any language with a C interface: JSON in, JSON out, see
[`crates/ferrosql-c/include/ferrosql.h`](../crates/ferrosql-c/include/ferrosql.h) and
[`examples/smoke.c`](../crates/ferrosql-c/examples/smoke.c).
