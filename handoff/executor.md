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

## Bindings needed (crates/ferrosql-python)
- `execute(sql, schema, dialect, tables)` over `executor::execute` / `execute_expression`;
  `ExecuteError` with `__cause__` from `StepError::cause.kind` (`ZeroDivisionError`, `TypeError`, ...).
- `Table(columns, rows, column_range)`: `columns`, `rows`, `to_pylist`, `append`, `pop`, `width`,
  `len`, iteration and row readers, `repr` (`Display`).
- `ensure_tables` / `Tables.find(exp.Table)`; value conversion both ways, numpy scalars included
  (`np.bool_` becomes `Value::Bool`).
- `env.ENV` patching: `ExecuteOptions::functions`. `test_scalar_functions` patches `CURRENT*`.
- `PythonExecutor(env, tables)`, `.execute(plan)`, `.context({})`, `.generate(expr)`,
  `._subquery_plans` (`subquery_runs()` gives the cache sizes).
- `Python().generate(expr)` returning Python source: not ported (`test_py_dialect` needs it).
- `Plan(expression)`: `root`, `aggregations`, `dag`, `leaves`, `expression`, `repr`.

## Known differences
- `Python` dialect and its code strings are not ported.
- Integers are 128 bit (`OverflowError` beyond); no `Decimal` or `bytes` values.
- `CURRENT_*` are UTC: std has no local time zone.
- `strptime` and `strftime` cover the numeric and English name directives.
- A custom function replaces `ENV` names, but `AND` and `OR` are not replaceable.
- Step order is deterministic; Python iterates sets of steps.
- Plan ids are step indexes, not `id()`.
- Sets holding strings keep insertion order; Python's order changes per process.
