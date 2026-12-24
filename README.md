<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img alt="ferrosql" src="assets/logo.svg" width="420">
  </picture>
</p>

ferrosql is a SQL parser and transpiler in Rust, with Python bindings through PyO3. It ports
[sqlglot](https://github.com/tobymao/sqlglot), pinned at commit `e43ff35`.

> [!WARNING]
> **Early work, not ready for use.** Much of sqlglot is missing, and output can differ from sqlglot.
> Nothing is published to PyPI or crates.io.

## Why

We love [sqlglot](https://github.com/tobymao/sqlglot). We missed a Rust version of it, so we are
building one: we are taking sqlglot over to Rust, function by function. It will be called `sqlox`.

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
| Checks recorded from sqlglot's test suite | 29,181 of 47,817 pass |
| sqlglot's own tests, unchanged, through the Python package | 374 of 1,917 pass |
| Test coverage | being set up, no figure yet |

The second row counts tests the way Python's `unittest` finds them. The runner in this repository counts
`def test_` functions instead, so it prints `374/1812`.

**Works in part:** transpiling and pretty printing SQL strings, tokenizing, and a few helpers such as
`format_time` and `highlight_sql`.

**Missing from Python:** the expression tree (`sqlglot.expressions`), builders, the optimizer, and
custom dialects. `parse_one` returns an object that only prints SQL. Unsupported options raise
`NotImplementedError`.

The SQL engine is currently derived from polyglot-sql, with `sqlparser` as a fallback. A function by
function port of sqlglot is replacing both; see [PLAN.md](PLAN.md).

## Build from source

You need a recent Rust toolchain (tested with 1.100).

```sh
git clone https://github.com/bmsuisse/ferrosql
cd ferrosql
```

### Python (3.10 or later)

```sh
python -m venv .venv
source .venv/bin/activate
pip install ./crates/ferrosql-python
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

```toml
[dependencies]
ferrosql = { git = "https://github.com/bmsuisse/ferrosql" }
```

```rust
use ferrosql::transpile::{TranspileError, transpile};

fn main() -> Result<(), TranspileError> {
    let sql = transpile("SELECT TOP 5 name FROM users", "tsql", "postgres")?;
    assert_eq!(sql, ["SELECT name FROM users LIMIT 5"]);
    Ok(())
}
```

## Reproduce the numbers

Both need a sqlglot checkout at the pinned commit, next to this repository:

```sh
git clone https://github.com/tobymao/sqlglot ../sqlglot
git -C ../sqlglot checkout e43ff35
```

sqlglot's tests against the installed Python package:

```sh
python -I tools/run_sqlglot_tests.py ../sqlglot
```

Recorded checks (the case file is large and not committed, so record it first; tested with
Python 3.13):

```sh
pip install pandas duckdb numpy python-dateutil pytz typing_extensions
mkdir -p target/record
python tools/record/record.py ../sqlglot target/record/cases.jsonl
cp target/record/cases.jsonl conformance/
cargo run --release -p ferrosql-conformance
```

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

No licence has been chosen for ferrosql yet. The notices above cover the third-party code only.
