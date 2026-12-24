# Optimizer rules, optimizer.py and lineage.py

Owns `optimizer/{simplify,normalize,canonicalize,optimize_joins,py_values}.rs` and
`conformance/src/ops/port_optimizer.rs`; also the files under "Rules on scope",
`lineage.rs` and `conformance/src/ops/lineage.rs`.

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

## Rules on scope
- `eliminate_ctes`: drops CTEs nothing selects from, innermost first. `WITH y AS (..) SELECT a FROM z`
  loses `y`. Pitfall: dropping one lowers the counts of what it read.
- `eliminate_joins`: drops a LEFT JOIN whose columns are unused and which cannot multiply rows
  (DISTINCT or GROUP BY on the join keys, or a single row).
- `eliminate_subqueries`: `FROM (SELECT ..) AS y` becomes `WITH y AS (..)`; equal bodies share a CTE.
  Pitfall: Python keys the dict by the hash at insertion time.
- `merge_subqueries`: folds a simple derived table or CTE into the outer select. Pitfalls: window,
  aggregate and join conditions block it; `max_copy_factor` limits growth.
- `unnest_subqueries`: correlated `> ALL (..)` becomes a LEFT JOIN on `ARRAY_AGG` and
  `ARRAY_ALL(c, _x -> ..)`. Pitfall: `_x` has no table.
- `pushdown_predicates`: moves WHERE and ON conditions into the source they read.
- `pushdown_projections`: removes projections no parent reads; `SELECT 1 AS _` when none is left.
- `canonicalize_internal_names`: table and column aliases become `_tN`, `_cN`. Unqualified physical
  table names are renamed too (`FROM x AS x` becomes `FROM "_t0" AS "_t0"`).
- `helpers.py` GROUP BY ALL helpers: `qualify_columns.rs` has its own private copy of one.
- `optimizer.py::optimize`: exported as `optimizer::optimize`; the module is private because a
  module cannot be named like its parent (clippy `module_inception`).
- `lineage.py::lineage`: the graph is an arena (`Lineage::nodes`), because cached nodes are shared.

## Known differences (rules on scope and lineage)
- `journal` arguments (`journal.py`) are not ported.
- Where Python iterates a set, Rust uses first-seen order: `column_table_names`, the conflict
  renames of `merge_subqueries`, the source columns of `lineage`. Two recorded `test_lineage`
  cases (`test_lineage_all_columns_shares_nodes_across_outputs`, `test_subquery`) expect the
  order of one Python hash seed and fail on the order of two downstream nodes only.
- `lineage`: no `GraphHTML`/`to_html`, `on_node` or `Node.payload`; a `sources` cycle raises
  `ValueError` at depth 100 where Python raises `RecursionError`.

## Open
- PyO3 and Python bindings for these functions.
- `transforms.rs` still has its own inline `canonicalize.py::ensure_bools`.
- Comparison with Python on random inputs has not been done for the rules on scope.
