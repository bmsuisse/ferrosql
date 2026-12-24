# helpers: `transforms.rs` and `dialects/helpers.rs`

`sqlglot/transforms.py` and the module level helpers of `sqlglot/dialects/dialect.py`.

## How to use from a dialect file
- `TRANSFORMS` chains: `transforms::preprocess(g, id, &[t1, |a, i| t2(a, i, args)], None)`. A chain made of
  `transforms.py` steps only belongs in `transforms::composed` (the `Select` ones are there already);
  an entry in the class file's own `transform` wins.
- Generator helpers take `(g, node, factory arguments)`: `if_sql(g, id, "IIF", Value::None)`.
- Parser builders take `(&mut p.ast, &args, ...)`. `rename_func` entries need no code.

## Rules and pitfalls
- transforms.py::preprocess: an `UnsupportedError` in a step goes to `unsupported` and stops the chain.
- transforms.py::eliminate_semi_and_anti_joins / eliminate_full_outer_join: `where` returns a new node
  when it copies. Example: `a FULL JOIN b ON a.id = b.id` keeps `ON` in both halves of the union.
- transforms.py::move_ctes_to_top_level: only for statement roots; on a `With` node it builds a cycle
  (as Python would).
- dialects/dialect.py::build_*: `known_type` stands in for `annotate_types` for literals, casts and
  columns; other arguments raise `NotPorted`.

## Open
- Not ported (need code that is missing): `merge_without_target_sql` (`merge_sql`,
  `normalize_identifier`), `build_timetostr_or_tochar`/`build_trunc` on expressions that need type
  annotation, `eliminate_join_marks` (`traverse_scope`, `normalize`), `apply_index_offset`,
  `convert_concat_args`. `pivot_column_names` (needs a node transform that generates SQL) is left.
- Not exercised against Python yet: the `helpers.rs` functions (no dialect calls them yet) and
  `unnest_with_offset`, `unqualify_columns` on pivots, `remove_unique_constraints`,
  `move_schema_columns_to_partitioned_by`, `move_partitioned_by_to_schema_columns`,
  `struct_kv_to_alias`, `inherit_struct_field_names` (parser or generator support missing).
- generator/expr.rs::bracket_sql reads `offset` with `as_int`, so `offset=True` (set by
  `explode_projection_to_unnest` on EXPLODE_OUTER) counts as 0: `x[0]` where sqlglot prints `x[-1]`.
  Owner of the generator to fix.

## Known differences
- `exp.cast` is built without a type mapping, so `CAST(CAST(x AS NCHAR) AS CHAR)` keeps both casts.
- `explode_projection_to_unnest` checks `is_type(MAP)` on the node's own type only.
