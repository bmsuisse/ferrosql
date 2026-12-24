# planner and executor

| Python | Rust (`crates/ferrosql-core/src`) |
|---|---|
| `planner.py` | `planner.rs` |
| `executor/__init__.py` | `executor/mod.rs` |
| `executor/{context,env,table,python}.py` | `executor/{context,env,table,python}.rs` |
| `generators/python.py` | the `Code` compiler in `executor/python.rs` |

Example: `cargo run -p ferrosql-core --example execute`.

## Scoring
`tools/gen_executor_cases.py SQLGLOT_CHECKOUT conformance` records real `execute` calls: the tests,
edge cases and random queries into `executor.jsonl`, TPC-H and TPC-DS into `executor_tpc.jsonl` and
two table files (not committed, run the script to get them). The scorer runs them as op `execute`;
`FERROSQL_TPC=1` adds the TPC ones, which need a release build. All 1164 passed when this was written.

## Rules and pitfalls
- python.py::PythonExecutor.generate: Python evals generated code, so the meaning is Python's:
  `x IS y` is identity, `CASE x WHEN` is a `SyntaxError`, unknown functions fail only when reached.
- generators/python.py: `ALL_FUNCTIONS` leaves out `Anonymous`, which keeps its own name.
- generators/python.py Cast: `exp.DType.VARCHAR(3)` calls the enum member, a `TypeError`.
- generator.py::bracket_sql: the source dialect's array base is applied again (`source_offset`).
- context.py: one row reader per `Table` object; names bound to the same table move together.
- table.py::RangeReader: a generator, so a missing column over no rows is no error.
- env.py: `list(set(..))` order is CPython's (`[40, 10]`), so `py_set` copies `setobject.c`.
- env.py: `sum` is Neumaier compensated, `AVG` is `math.fsum / n`, `round` is half to even.

## Python bindings (crates/ferrosql-python)
`src/{executor,lineage}.{rs,py}`. Rules and pitfalls:
- `executor/__init__.py::execute`: `env.ENV` is a dict of replacement functions only; the core has
  the built in ones. `mock.patch.dict(env.ENV, ...)` works.
- A pickled `Table` needs `ferrosql.executor.table.Table`; `exp.Table` is the expression class, so
  the pyclass is added to `ferrosql.expressions` as `Table_`.
- A custom function's exception is kept in a thread local and becomes `ExecuteError.__cause__`.
- `lineage.py::lineage`: `copy=False` runs `lineage_in` inside the query's own tree. `on_node` is
  called after the graph is built, in `Graph::finished` order.
- In the wrapper `.py` files `_parent` is the extension, not the package: reach sibling modules
  through `sys.modules["ferrosql.<name>"]`.

Open: `find_tables` (expressions owner; `test_execute_tpcds` needs it), `Python().generate`
(`generators/python.py`; `test_py_dialect` needs it).

## Known differences
- `Python` dialect and its code strings are not ported.
- Integers are 128 bit (`OverflowError` beyond); no `Decimal` or `bytes` values.
- `CURRENT_*` are UTC: std has no local time zone.
- `strptime` and `strftime` cover the numeric and English name directives.
- A custom function replaces `ENV` names, but `AND` and `OR` are not replaceable.
- Step order is deterministic; Python iterates sets of steps.
- Plan ids are step indexes, not `id()`.
- Sets holding strings keep insertion order; Python's order changes per process.

### Python package
- `Table` rows read as dicts, not live row readers; there is no `column_range=`. It must stay
  sendable: a worker's result is unpickled on a helper thread of the process pool.
- Values without a `Value` variant (`Decimal`, `bytes`, objects) raise `TypeError`.
- `execute(tables=ensure_tables(...))` is not supported, nor `PythonExecutor.context(tables)`;
  `generate` returns the expression, not code.
- `Plan` steps hold copies of their expressions, without `source`, `group` or `key`; no `Step.__repr__`.
- `lineage(scope=)` only reads `scope.expression`. Its errors are `OptimizeError` where sqlglot
  raises the base `SqlglotError`; no "Unknown subquery scope" warning.
- `to_html` needs Python for the JSON: the core has `html_node` and `graph_html`.
