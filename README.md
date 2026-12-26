<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/logo-dark.svg">
    <img alt="ferrosql" src="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/logo.svg" width="420">
  </picture>
</p>

ferrosql is a SQL parser, transpiler and analyzer built in Rust, for Python, TypeScript (Bun and Node),
C# (.NET) and Rust. It reads SQL, checks it, traces where each column comes from and translates it
between databases. It is inspired by [sqlglot](https://github.com/tobymao/sqlglot) and started as a port
of it.

> [!NOTE]
> Early work: the API is not stable.

## ferrosql and sqlglot

ferrosql goes further, above all in what Rust makes possible: speed, real parallelism, streaming large
scripts with bounded memory, and analysis that other programs can embed. We try to stay in parity with
sqlglot: its test suite runs unchanged, and where ferrosql's output deliberately differs, the difference
is [documented](docs/fixes.md).

## Install

Python 3.10 or later:

```sh
pip install ferrosql    # or: uv add ferrosql
```

Rust:

```sh
cargo add ferrosql
```

TypeScript: not on npm yet, so build it from a clone ([see below](#typescript)).

C#: not on NuGet yet, so build it from a clone ([see below](#c)).

There are wheels for Linux (x86_64, aarch64), macOS (arm64, x86_64) and Windows (x64). Elsewhere
pip builds from source, which needs a recent Rust toolchain (tested with 1.100.1).

## Python

```python
import ferrosql
from ferrosql import exp
from ferrosql.optimizer import optimize

print(ferrosql.transpile("SELECT TOP 5 name FROM users", read="tsql", write="postgres"))
# ['SELECT name FROM users LIMIT 5']

print(ferrosql.parse_one("SELECT IFNULL(a, 0) FROM t", read="mysql").sql("postgres"))
# SELECT COALESCE(a, 0) FROM t

print(exp.select("a").from_("t").where("b > 1").sql())
# SELECT a FROM t WHERE b > 1

print(optimize("SELECT a FROM t", schema={"t": {"a": "int"}}).sql())
# SELECT "t"."a" AS "a" FROM "t" AS "t"

# many statements on all cores
print(ferrosql.transpile_many(["SELECT 1", "SELECT 2"], write="duckdb"))
# [['SELECT 1'], ['SELECT 2']]
```

## TypeScript

All the logic is in Rust; the package only converts types. It is not published on npm yet, so build it
from a clone, with [Bun](https://bun.sh) 1.5 and Rust:

```sh
git clone https://github.com/bmsuisse/ferrosql
cd ferrosql/crates/ferrosql-node
bun install
bun run build
```

Saved as a file in `crates/ferrosql-node`, this runs with `bun`:

```ts
import { check, format, partialLineage, transpile } from './index.js'

console.log(transpile('SELECT TOP 5 name FROM users', { read: 'tsql', write: 'postgres' }))
// [ "SELECT name FROM users LIMIT 5" ]

console.log(format('select a from t', { dialect: 'duckdb' })[0])
// SELECT
//   a
// FROM t

console.log(partialLineage('SELECT SUM(total) AS s FROM orders')[0]?.sources)
// [ "orders.total" ]

console.log(check('SELECT nmae FROM users', { users: ['id', 'name'] })[0]?.suggestions)
// [ "name" ]
```

It offers less than the Python package: see the [TypeScript examples](examples/README.md#typescript)
and the [TypeScript page](crates/ferrosql-node/README.md).

## C#

All the logic is in Rust; the package calls it over P/Invoke. It is not published on NuGet yet, so
build it from a clone, with Rust and the .NET 10 SDK (the library itself targets .NET 8 or later):

```sh
git clone https://github.com/bmsuisse/ferrosql
cd ferrosql
cargo build --release -p ferrosql-c
```

Saved as a file in the repository root, this runs with `dotnet run`:

```csharp
#:project dotnet/Bmsuisse.Ferrosql/Bmsuisse.Ferrosql.csproj
#:property PublishAot=false

using Bmsuisse.Ferrosql;

Console.WriteLine(Sql.Transpile("SELECT TOP 5 name FROM users", new() { Read = "tsql", Write = "postgres" })[0]);
// SELECT name FROM users LIMIT 5

Console.WriteLine(Sql.Format("select a from t", new() { Dialect = "duckdb" })[0]);
// SELECT
//   a
// FROM t

Console.WriteLine(string.Join(", ", Sql.PartialLineage("SELECT SUM(total) AS s FROM orders")[0].Sources));
// orders.total

var schema = new Dictionary<string, string[]?> { ["users"] = ["id", "name"] };
Console.WriteLine(string.Join(", ", Sql.Check("SELECT nmae FROM users", schema)[0].Suggestions));
// name
```

It offers less than the Python package: see the [C# examples](examples/README.md#c) and the
[.NET page](dotnet/README.md).

## Rust

```rust
use ferrosql::errors::SqlglotError;
use ferrosql::transpile;

fn main() -> Result<(), SqlglotError> {
    let sql = transpile(
        "SELECT TOP 5 name FROM users",
        "tsql",
        "postgres",
        Default::default(),
        Default::default(),
    )?;
    assert_eq!(sql, ["SELECT name FROM users LIMIT 5"]);
    Ok(())
}
```

The `tokio` feature adds a pool that runs the work on tokio's blocking threads.

## SQL templating

A ferrosql extra: values in a template become escaped literals, never raw SQL, and names need
`:ident`, `:table` or `:column`. See [the guide](book/src/templating.md). t-strings need Python 3.14+:

```python
name = "x' OR '1'='1"
query = ferrosql.sql(
    t"SELECT * FROM {'sales.customers':table} WHERE name = {name} AND id IN {[1, 2, 3]}",
    dialect="databricks",
)
written = query.sql("databricks")
```

In Rust the same rules apply through the `sql!` macro:

```rust
let (mut ast, root) = sql!(
    "duckdb",
    "SELECT * FROM {tbl:table} WHERE name = {name} AND id IN {ids}",
    tbl = "sales.customers",
    name = user_input,
    ids = vec![1, 2, 3],
)?;
```

## Coming from sqlglot

ferrosql ports sqlglot v30.41.0, with the same names: for most code, change `sqlglot` in the imports
to `ferrosql`. The package does not install a module called `sqlglot`.

Known differences:

- **Missing names.** Many names that sqlglot's modules hold for their own use are absent: the
  `build_*` and `*_sql` functions of `dialects.dialect` and `parser`, helpers such as
  `helper.ensure_list` or `helper.first`, constants and type variables.
- `diff` is a callable module, `TokenType` a namespace rather than an enum, and every submodule of
  `sqlglot.expressions` is the one flat `expressions` module. `sqlglot.typing` is not ported.
- **Not ported code** raises `NotImplementedError`, also from overridden dialect methods. So do hex
  and bit literals or data type parameters beyond 128 bits.
- **Custom dialects** work as a class or by name. Settings ferrosql cannot apply raise
  `NotImplementedError` instead of being ignored.
- **A replaced `Tokenizer.tokenize`** is only called for Athena's inner tokenizers.
- sqlglot's crashes are not copied: nesting is limited (parsing 1000 levels, generating 2000) and
  ends in an error, and so does `set`, `append` or `replace` of a node into itself.
- Where sqlglot's result depends on set order or on what was imported before (BigQuery changes a
  shared coercion table), ferrosql gives one fixed result.

The full list is in [docs/PORTING.md](https://github.com/bmsuisse/ferrosql/blob/main/docs/PORTING.md#known-differences-from-sqlglot).

## Beyond sqlglot

Additions that leave the sqlglot-compatible API unchanged. Each has a page in the
[user guide](https://bmsuisse.github.io/ferrosql/).

- **Lineage that does not give up:** every output column gets its sources or the reason why not.
- **Check a query against a schema** before running it: all problems, with positions and suggestions.
- **Query facts:** tables read and written, filters and joins.
- **Redaction and fingerprints:** literals become `?`.
- **A formatter** that keeps comments, names and functions as written, for Python, Rust and the shell.
- **Large scripts** statement by statement, in bounded memory.
- **Output schema** of a query, and lineage joined across statements.
- **Each `SELECT` on its own** (Rust): its source tables, columns, filters and grouping, and the
  SQL rewritten to physical table names.
- **Limits on hostile input:** the analysis functions cap the time and memory one statement takes.

## Performance

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed-dark.svg">
  <img alt="On one core ferrosql is 2 to 10 times faster than sqlglot: optimize 9.7x, DuckDB to Databricks 6.3x, parse 5.4x, Databricks to DuckDB 4.9x, parse and visit every node 2x." src="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed.svg" width="720">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed-batch-dark.svg">
  <img alt="With batches on 24 threads: transpile_many 52 to 65x, optimize_many 48x, parse_many 17x sqlglot on one core." src="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed-batch.svg" width="720">
</picture>

Asking the same question again costs about 0.3 microseconds with a cache, over 1,000 times faster.

<details>
<summary>Times and how they were measured</summary>

One core, nothing cached, typical (median) milliseconds per statement:

| Task | ferrosql | sqlglot (compiled) | sqlglot (pure Python) |
|---|--:|--:|--:|
| Parse | 0.028 | 0.133 | 0.499 |
| Parse, then visit every node | 0.069 | 0.161 | 0.542 |
| DuckDB to Databricks | 0.051 | 0.318 | 0.851 |
| Databricks to DuckDB | 0.048 | 0.219 | 0.683 |
| Optimize | 0.552 | 5.22 | 8.09 |

- The queries are sqlglot's 22 TPC-H queries. The charts compare with the compiled
  `sqlglot[c]` 30.41.0, its fastest build.
- Machine: AMD Ryzen 9 7900X3D (24 threads), Python 3.13.
- The wheels on PyPI are tuned with profile data (PGO). A build from source is slower.
- Batches and caches are extras sqlglot does not have. Their figures are throughput, not the time
  of a single query.
- The awaitables (`atranspile`, ...) keep the event loop free but add about 80 microseconds per
  call. For many small queries use a batch.

```sh
uv run tools/bench.py ../sqlglot --pgo                # one statement at a time
uv run tools/bench.py ../sqlglot --pgo --throughput   # threads, batches, cache
```

</details>

## Status

ferrosql ports sqlglot v30.41.0 (commit `e43ff35`, see [upstream.json](https://github.com/bmsuisse/ferrosql/blob/main/upstream.json)).

| Measure | Passing |
|---|---|
| sqlglot's own tests, unchanged, through the Python package | 1,913 of 1,917 |
| Cases recorded from sqlglot's test suite, against `ferrosql-core` | 48,919 of 48,924 |

The exceptions:

- **4 tests** are about sqlglot's own build and sources: three in `test_sqlglotc` test its mypyc
  build, and one in `test_typing` reads the source files of `sqlglot.typing`.
- **5 cases**: in three lineage cases the graph is the same but its child nodes come in another
  order, which in sqlglot follows Python's set order. The other two set the global
  `sqlglot.pretty = True`, which `ferrosql-core` does not have.

## Crates

| Crate | Contents |
|---|---|
| `ferrosql` | the one to depend on: the public API. The crates below are internal and may change in any release |
| `ferrosql-core` | all of the below, with `transpile`, batches and the tokio pool |
| `ferrosql-base` | errors, helpers, trie, time |
| `ferrosql-tokenizer` | tokenizer |
| `ferrosql-sql` | tree, dialects, parser, generator |
| `ferrosql-optimizer` | the other optimizer rules |
| `ferrosql-executor` | planner and executor |
| `ferrosql-analysis` | lineage, diff, anonymize, serde |

Not published: `ferrosql-python` (the bindings, on PyPI as `ferrosql`) and `ferrosql-conformance`
(the scorer). See [docs/ARCHITECTURE.md](https://github.com/bmsuisse/ferrosql/blob/main/docs/ARCHITECTURE.md).

## Development

From a clone, with `rustfmt` and `clippy` installed:

With [just](https://just.systems/): `just check` (`style` + `test`), or `just unit` for the Rust tests
alone. `unitc` and `testc` use optimised builds, `clean` removes build artifacts. `just` lists them.

The same by hand:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# The Python tests and, once the cases are recorded, the replay. Builds the package into .venv.
uv run pytest

# Recorded cases: record them from sqlglot (not committed), then score.
uv run --no-project --python 3.13 python tools/upstream.py record
cargo run --release -p ferrosql-conformance

# sqlglot's tests against the Python package.
uv run --no-project --python 3.13 python tools/run_sqlglot_tests.py \
  "$(uv run --no-project --python 3.13 python tools/upstream.py checkout e43ff350b195336b1890ed1785d97d165f8889cd)" \
  --strict
```

One case, `test_simplify:d105da43643c`, is only recorded on some machines. Elsewhere it is skipped
and the total is one lower.

Releases: [docs/RELEASING.md](https://github.com/bmsuisse/ferrosql/blob/main/docs/RELEASING.md).

## Credits and licence

ferrosql ports [sqlglot](https://github.com/tobymao/sqlglot) by Toby Mao and its contributors (MIT):
the design, the behaviour and the tests are theirs. Their licence text is in [NOTICE](https://github.com/bmsuisse/ferrosql/blob/main/NOTICE).

ferrosql is [MIT licensed](https://github.com/bmsuisse/ferrosql/blob/main/LICENSE).
