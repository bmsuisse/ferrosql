# Python bindings of the optimizer and schema (owner A)

Files: `crates/ferrosql-python/src/optimizer.{rs,py}`.

## Rules
- `optimizer/optimizer.py::optimize`: the loop over `rules` is in `optimizer.py`, because `rules`
  may hold any Python callable; `inspect` picks each rule's keyword arguments, so the wrappers keep
  Python's parameter names. Example: `optimize("x = 1 + 1", identify=False)` gives `x = 2`.
- `schema.py::MappingSchema`: pickled by replaying its calls. Pitfall: `ProcessPoolExecutor` pickles
  on a thread of its own and the class is `unsendable` (`Dialect` holds an `Rc`), so `__reduce__`
  must not touch the Rust object.
- `optimizer/scope.py::Scope`: a snapshot. `columns`, `selected_sources` and the like are computed on
  first use by traversing again. Pitfall: eager `columns` is quadratic on a chain of 10000 unions.
- `qualify*.py` `on_qualify`: the core records the tables, Python calls the callback after the rule.

## Known differences
- `Scope` does not follow later changes of the tree; no `rename_source`, `ref_count`, `replace`.
- `on_qualify` runs after the whole rule, so what it changes does not reach later steps.
- `TypeAnnotator` has `annotate` and `clear` only, with no own metadata or coercions.
- `qualify_columns(infer_schema=)`, `walk_in_scope(prune=, include_udtfs=)`, `gen(comments=True)`,
  `journal=` and `annotate_types(expression_metadata=, coerces_to=)` raise `NotImplementedError`.
- A user's own `Schema` subclass is not accepted.
- `db` and `catalog` identifiers are passed as SQL text and parsed again.

## Open
- `tests.test_typing` reads the source files of `sqlglot.typing`; there is nothing to bind.
- `test_schema`: `_find_cache` (a private attribute) and a custom `Schema` subclass.
- Not bound: `Resolver`, `journal`, `join_condition`, `merge_ctes`, `merge_derived_tables`,
  `projection_reachability`, `prune_projections`.

## State
`test_optimizer` 175 of 194, `test_schema` 15 of 17. Left in `test_optimizer`: TypeAnnotator
internals, Python patches of core internals, `journal`, `Scope.ref_count`, unported generator
methods (`match_sql`, `strtotime_sql`, `pseudocolumn_sql`), and not yet looked into:
`test_qualify_columns__with_invisible`, `test_file_schema`, the Snowflake positional column with a
visible schema, `test_scope_warning`, `test_mysql_family_integer_overflow`.
