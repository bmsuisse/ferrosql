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
cargo test -p ferrosql-core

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
