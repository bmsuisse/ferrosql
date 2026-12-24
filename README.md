<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img alt="ferrosql" src="assets/logo.svg" width="420">
  </picture>
</p>

ferrosql is a SQL parser and transpiler in Rust, with Python bindings through PyO3. It ports
[sqlglot](https://github.com/tobymao/sqlglot), pinned at commit `e43ff35`.

> [!WARNING]
> **Early work.** The Python package still differs from sqlglot in places, and the Rust facade crate
> is not the port yet. Nothing is published to PyPI or crates.io.

## Why

We love [sqlglot](https://github.com/tobymao/sqlglot). We missed a Rust version of it, so we are
building one: we are taking sqlglot over to Rust, function by function.

All credit goes to the awesome sqlglot package, by Toby Mao and its contributors. The design, the
behaviour and the tests are theirs.

## Goals

These are targets, not a description of today.

- **Built in Rust.** A Rust program can do everything sqlglot does with the crate alone, no Python.
- **100% API parity with sqlglot** from Python, including sqlglot's quirks.
- **100% test coverage**, with sqlglot's own tests as the measure.

## Status (2026-12-24)

| Measure | Result |
|---|---|
| sqlglot's own tests, unchanged, through the Python package | 1,913 of 1,917 pass |
| Checks recorded from sqlglot's test suite, against the Rust port | 48,919 of 48,924 pass |
| Test coverage | not enforced yet, no figure |

The 4 failing tests are accepted: `test_sqlglotc` (3) tests sqlglot's mypyc build, and `test_typing` (1)
reads the sources of `sqlglot.typing`. CI checks both measures on `main` and on pull requests.

**In the Python package:** transpiling, tokenizing, the expression tree (`ferrosql.expressions`),
builders, the optimizer, lineage, diff, schema, the executor and custom dialects. It runs on the port
in `crates/ferrosql-core`.

**Known gaps:** some sqlglot code has no port yet and raises `NotImplementedError`. A custom dialect
has to be passed as a class (`write=My`): its name (`write="my"`) is not found.

The Rust crate `ferrosql` is still the older engine, derived from polyglot-sql with `sqlparser` as a
fallback, and passes far fewer of the recorded checks. Switching it to the port is planned, see
[PLAN.md](PLAN.md).

## Build from source

You need a recent Rust toolchain (tested with 1.100).

```sh
git clone https://github.com/bmsuisse/ferrosql
cd ferrosql
```

### Python (3.10 or later)

```sh
uv venv
source .venv/bin/activate
uv pip install ./crates/ferrosql-python
```

```python
import ferrosql

ferrosql.transpile("SELECT TOP 5 name FROM users", read="tsql", write="postgres")
# ['SELECT name FROM users LIMIT 5']

ferrosql.parse_one("SELECT IFNULL(a, 0) FROM t", read="mysql").sql("postgres")
# 'SELECT COALESCE(a, 0) FROM t'

print(ferrosql.transpile("select a, b from t where a > 1", pretty=True)[0])
# SELECT
#   a,
#   b
# FROM t
# WHERE
#   a > 1
```

### Rust

To use the port, depend on `ferrosql-core`:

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

Its API follows sqlglot's internals and is not stable.

## Reproduce the numbers

Both need Python 3.13 and `git`; recording also needs [uv](https://docs.astral.sh/uv/). sqlglot is
cloned at the commit pinned in [upstream.json](upstream.json).

```sh
# Recorded checks. The case file is large and not committed, so record it first.
python3 tools/upstream.py record
cargo run --release -p ferrosql-conformance --no-default-features

# sqlglot's tests. Builds the package into target/venv-3.13.
pin=$(python3 -c 'import json; print(json.load(open("upstream.json"))["commit"])')
python3 tools/run_sqlglot_tests.py "$(python3 tools/upstream.py checkout "$pin")" --strict
```

One listed check, `test_simplify:d105da43643c`, is only recorded on some machines. Where it is not
recorded the ratchet says so and skips it, and the total is one lower.

## Credits

- [sqlglot](https://github.com/tobymao/sqlglot) by Toby Mao (MIT): the design, behaviour and tests that
  ferrosql ports.
- [polyglot](https://github.com/tobilg/polyglot) by TobiLG (MIT): `crates/ferrosql-engine` is derived
  from `polyglot-sql` 0.14.11.
- [sqlparser](https://github.com/apache/datafusion-sqlparser-rs) (Apache-2.0): the fallback parser.
- [sql-glot-rust](https://github.com/protegrity/sql-glot-rust) (MIT): another Rust take on sqlglot,
  used as a reference for lookup tables and single rules.

See [NOTICE](NOTICE) for the licence texts of included code.

## Licence

ferrosql is MIT licensed, see [LICENSE](LICENSE). The notices above cover the third-party code.
