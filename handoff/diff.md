# diff and the leaf ops

`sqlglot/diff.py` is `ferrosql-core/src/diff.rs`. The scorer side is
`ferrosql-conformance/src/ops/{diff,leaf}.rs` (diff, generate, parse, validate, validate_transpile,
assert_duckdb_sql, anonymize, anonymize_render).

## Rules and pitfalls
- diff.py::diff: both trees live in one arena; shared or repeated nodes make it copy, so edit nodes
  may be copies. Example: diffing a tree with itself returns only `Keep`.
- diff.py::ChangeDistiller._compute_leaf_matching_set: the heap key ends in the push count, which is a
  stable sort by (score, parent score) descending.
- diff.py::_lcs: walking back over a length table picks the same subsequence as Python's lists.
- diff.py::_bigram_histo: one generator for the whole diff, so generated names keep counting.
- anonymize.py::anonymize: `anonymize::is_function(dialect, name)` is the parser lookup.
- Compare with sqlglot on mutated pairs of `identity.sql` trees (dump both, `common.diff_edits`).

## Open
- `eliminate_join_marks` needs `traverse_scope` (optimizer).
- `schema`, `lineage`, `annotate_types`, `check_file` wait for the optimizer.
- No `diff` binding in `ferrosql-core-python` yet.
- Logs are not produced, so cases recording them do not count.

## Known differences
- diff.py::diff evicts every node's cached hash on return; the port keeps the caches (only matters
  after writing `args` directly).
- A set operation whose `this` was removed prints `X(UNION ..)`; sqlglot keeps the leading space
  (`X( UNION ..)`). Generator, seen only with hand broken trees.
- BigQuery identifiers and INITCAP delimiters print form feed and backspace as `\u{c}`, `\u{8}`
  where sqlglot prints `\f`, `\b`. Generator owners to fix.
