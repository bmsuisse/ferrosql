# Differences from sqlglot

ferrosql ports sqlglot v30.41.0 (commit `e43ff35`).

- You import `ferrosql` instead of `sqlglot`, or call [`install_as_sqlglot()`](#ferrosql-as-sqlglot).
- Some sqlglot code is not ported and raises `NotImplementedError`.
- A `Tokenizer` override that would change how SQL is quoted or escaped is not ported.
- In three lineage cases of sqlglot's tests the child nodes come in another order. In sqlglot it
  follows Python's set order.
- `ferrosql-core` has no global `sqlglot.pretty` setting.
- Some of sqlglot's open bugs are [fixed](https://github.com/bmsuisse/ferrosql/blob/main/docs/fixes.md), so their output differs.
- Beyond sqlglot's dialects, ferrosql ships a first-class Apache DataFusion dialect (`datafusion`, released in `1.1.0`), inheriting from PostgreSQL with types, operators, functions, and `STORED AS` DDL verified live against DataFusion `56.0.0` in `semantics/postgres-diff`.
- New: [batches, awaitables and caches](batch.md).

```python
{{#include ../../examples/python/differences.py}}
```

The same limits in Rust:

```rust
{{#include ../../crates/ferrosql/examples/differences.rs:main}}
```

## ferrosql as `sqlglot`

`ferrosql.install_as_sqlglot()` makes `import sqlglot` and `sqlglot.*` give ferrosql's modules, with
`sqlglot.__version__` `30.41.0`. Call it at the start of the program, and of each new interpreter (a spawned worker
too): it raises `ImportError` once sqlglot is imported. Nothing happens without the call.

These test suites were run with that call and nothing else, next to sqlglot 30.41.0 in the same environment
(Python 3.13, no network):

| package | tests | with sqlglot 30.41.0 | with ferrosql |
|---|---|---|---|
| Ibis 12.0.0, DuckDB | backends, duckdb, sql, expr, formats | 3975 passed | 3973 passed |
| dlt 1.34.0 | sqlglot lib, datasets, lineage, queries, SQL jobs, normalize, read interfaces | 1242 passed | 1242 passed |
| databricks-labs-lsql 0.18.0 | `tests/unit` | 450 passed | 450 passed |
| dbt-colibri 0.3.7 | `tests` | 729 passed, 2 failed | 729 passed, the same 2 failed |

Apart from two Ibis tests of its Flink dialect, the same tests fail with both. For `dbt-colibri 0.3.7`
(locked against `sqlglot 30.0.3`), both failures are identical under upstream `sqlglot 30.41.0` and
`ferrosql`: `test_union_all_traces_to_both_branches` (returns `[]` for a `SELECT * ... UNION ALL SELECT *`
CTE fixture) and `test_real_top_clause_still_parses[select top (5) a from t]` (Snowflake `TOP (5)` parses
as a function call with `limit=None`).

The public names each module defines, as far as they are there:

| `sqlglot.` module | names there |
|---|---|
| `expressions`, `planner`, `optimizer.scope`, `optimizer.qualify_columns`, `tokens`, `time`, `trie`, `serde` | all |
| `transforms` | 30 of 31 |
| `errors` | 9 of 11 |
| `diff`, `lineage` | 6 of 7, 3 of 4 |
| `helper` | 21 of 35 |
| `dialects.dialect` | 4 of 110: `Dialect`, `Dialects`, `NormalizationStrategy`, `rename_func` |
| `schema` | 4 of 9 |
| `optimizer.annotate_types`, `optimizer.simplify` | 2 of 4, 4 of 29 |
| `generator`, `jsonpath`, `executor`, `parser` | 1 of 2, 1 of 2, 1 of 4, 1 of 33 |

A missing name raises `AttributeError` or `ImportError`.

What does not work:

- SQLMesh: it replaces methods of the parser and generator, and uses private names.
- A dialect which overrides `Parser` methods or attributes, or `Generator` ones outside of what
  [custom dialects](custom-dialects.md) lists: `NotImplementedError`, as soon as the class is made. Ibis's Flink
  dialect raises it only when used.
- `Parser.FUNCTIONS` and `Generator.TRANSFORMS` of the built in dialects read as empty.
- Modules of sqlglot's internals, such as `sqlglot.generators.duckdb` or `sqlglot.tokenizer_core`, do not exist.
- ferrosql follows sqlglot 30.41.0: a package written for an older sqlglot sees the changes between the two.
- `importlib.metadata.version("sqlglot")` still tells what is installed.

