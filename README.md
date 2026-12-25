<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img alt="ferrosql" src="assets/logo.svg" width="420">
  </picture>
</p>

ferrosql is a SQL parser and transpiler in Rust with Python bindings, ported from
[sqlglot](https://github.com/tobymao/sqlglot).

> [!NOTE]
> Early work: nothing is on PyPI or crates.io yet, and the API is not stable.

## Install

You need [uv](https://docs.astral.sh/uv/), `git` and a recent Rust toolchain (tested with 1.100.1).
Python 3.10 or later.

```sh
uv venv
uv pip install "git+https://github.com/bmsuisse/ferrosql"
```

## Python

```python
import ferrosql

print(ferrosql.transpile("SELECT TOP 5 name FROM users", read="tsql", write="postgres"))
# ['SELECT name FROM users LIMIT 5']

print(ferrosql.parse_one("SELECT IFNULL(a, 0) FROM t", read="mysql").sql("postgres"))
# SELECT COALESCE(a, 0) FROM t
```

Save it as `example.py` and run `uv run --no-project example.py`.

## Rust

```toml
[dependencies]
ferrosql-core = { git = "https://github.com/bmsuisse/ferrosql" }
```

```rust
use ferrosql_core::errors::SqlglotError;
use ferrosql_core::transpile;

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

## Performance

```sh
uv run tools/bench.py ../sqlglot --pgo                # latency per statement
uv run tools/bench.py ../sqlglot --pgo --throughput   # threads, batches, awaitables, cache
```

Method: sqlglot's 22 TPC-H queries, against `sqlglot[c]==30.41.0` (compiled) and pure `sqlglot`, each
in its own process. Percentiles are over 100 calls of each statement, garbage collector on. `--pgo`
builds a profile-guided wheel trained on other SQL (`tools/pgo_train.py`); a plain build is slower.

Measured 2026-12-25 at `fec14ed`, AMD Ryzen 9 7900X3D (24 threads), Python 3.13.17, load 3.5.
One core, nothing cached, median ms per statement:

| Task | ferrosql | sqlglot[c] | pure sqlglot | vs sqlglot[c], per pass |
|---|--:|--:|--:|--:|
| parse (duckdb) | 0.027 | 0.130 | 0.496 | 5.5x |
| parse, then walk every node | 0.068 | 0.157 | 0.538 | 2.0x |
| duckdb to databricks | 0.056 | 0.318 | 0.824 | 5.7x |
| databricks to duckdb | 0.053 | 0.224 | 0.670 | 4.5x |
| optimize (duckdb) | 0.539 | 5.06 | 7.91 | 9.7x |

Multi-core and repeated queries, through APIs sqlglot does not have. These are throughput and
cache-hit figures, not single-query latency; the ratio is against one core of `sqlglot[c]`.

| Case | ferrosql | vs sqlglot[c] | Measured at, load |
|---|--:|--:|---|
| `parse_many`, 24 threads | 246,000 statements/s | 39x | `fec14ed`, 1 |
| `transpile_many`, 24 threads | 156,000 statements/s | 40-55x | `ad52b28`, 7 |
| `optimize_many`, 24 threads | 21,000 statements/s | 120x | `fec14ed`, 1 |
| transpile, cache hit | 0.29 us | about 1,000x | `ad52b28`, 7 |
| optimize, cache hit | 0.30 us | over 10,000x | `ad52b28`, 7 |

The awaitables (`atranspile`, ...) keep the event loop free but cost about 80 us per call, more than
`asyncio.to_thread` (30 us). For many small queries use a batch, or `atranspile_many`.
A cache is fixed to one set of dialects, options and schema, and refuses custom dialects.

## Status

ferrosql ports sqlglot v30.41.0 (commit `e43ff35`, see [upstream.json](upstream.json)).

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

Some sqlglot code is not ported and raises `NotImplementedError`. A custom dialect has to be passed
as a class (`write=My`), its name (`write="my"`) is not found.

## Run the checks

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

## Credits and licence

ferrosql ports [sqlglot](https://github.com/tobymao/sqlglot) by Toby Mao and its contributors (MIT):
the design, the behaviour and the tests are theirs. Their licence text is in [NOTICE](NOTICE).

ferrosql is [MIT licensed](LICENSE).
