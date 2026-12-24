# Optimizer rules without scope or qualify

Owns `optimizer/{simplify,normalize,canonicalize,optimize_joins,py_values}.rs` and
`conformance/src/ops/port_optimizer.rs`.

## Rules
- `simplify.py::simplify`: rewrites each condition until its hash stops changing. Example:
  `x + 1 = 3` becomes `x = 2`. Pitfalls: node order comes from `gen`, not the generator; a new
  node is annotated with `overwrite_types=False` and keeps the old type; `catch` differs per rule.
- `simplify.py::gen`: the sort key. Plain string args are `repr()`'d.
- `normalize.py::normalize`: CNF or DNF. `(x AND y) OR z` becomes `(x OR z) AND (y OR z)`.
  Returns the original when the distance exceeds `max_distance`.
- `canonicalize.py::canonicalize`: needs an annotated tree. `a + b` on text becomes `CONCAT`.
- `optimize_joins.py::optimize_joins`: moves predicates to cross joins and sorts joins.
- `py_values.rs`: Python `int`, `Decimal` (28 digits, half even, signed zero), `date`,
  `datetime` and `relativedelta`.

## Known differences
- Numbers beyond 128 bits, `Infinity` and `NaN` raise `NotPorted`.
- `case_insensitive_uppercase` normalization does not exist in `NormalizationStrategy`.
- `normalize` does not log the skipped conversions.
- Python's `TypeError` on unorderable date ranges is raised as `ValueError`.

## Open
- `optimize(..., rules=...)` in `check_file` (canonicalize, merge_subqueries, optimizer cases)
  needs `qualify`. `canonicalize` therefore has no recorded case yet.
- Not ported, all on scope: `eliminate_ctes`, `eliminate_joins`, `eliminate_subqueries`,
  `merge_subqueries`, `unnest_subqueries`, `pushdown_predicates`, `pushdown_projections`,
  `isolate_table_selects`, `canonicalize_internal_names`, `optimizer.py`.
- `transforms.rs` still has its own inline `canonicalize.py::ensure_bools`.
