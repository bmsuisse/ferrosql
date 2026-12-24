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
- `Scope` does not follow later changes of the tree; no `rename_source`, `replace`.
- `Scope.ref_count` counts scope sources only, not table nodes.
- `on_qualify` runs after `qualify_tables` has visited every table, not during the visit.
- `TypeAnnotator` takes no `expression_metadata` or `coerces_to`. A `binary_coercions` callable gets
  copies of the operands (no parents). `annotate_scope` traverses the tree again on each call.
- `record`/`revert` of a Python journal are in `optimizer.py`, since the list is the caller's.
- `qualify_columns(infer_schema=)`, `walk_in_scope(prune=, include_udtfs=)`,
  `annotate_types(expression_metadata=, coerces_to=)` raise `NotImplementedError`.
- Another `Schema` subclass and a replaced `column_names` are called through `SchemaHost`, on a
  stand-in: only `column_names` and, for a subclass, `get_column_type` are asked.
- A patched dialect alias flag is read by `qualify` only, not by `qualify_columns`.
- `db` and `catalog` identifiers are passed as SQL text and parsed again.

## Rules added
- `schema.py::MappingSchema._find_cache`, `_normalized_table_cache`: in the core; Python sees `len` and `clear`.
- `schema.py::Schema` (another subclass or a patched method): `with_schema` in `optimizer.rs`. Pitfall: the
  object must not be borrowed while it is called, so the rule runs on a clone.
- `optimizer/annotate_types.py::TypeAnnotator`: `Memory` holds `NodeId`s, `_TypeAnnotator` keeps a `Handle`
  for each and remaps them. Pitfall: an id is only valid inside one `Handle::with`.
- `generators/python.py`: `executor/python_generator.rs`, an `Overrides` of the base dialect.

## Open
- `tests.test_typing` reads the source files of `sqlglot.typing`; there is nothing to bind.
- Not bound: `Resolver`, `join_condition`, `merge_ctes`, `merge_derived_tables`,
  `projection_reachability`, `prune_projections`.

## State
`test_optimizer`, `test_schema`, `test_executor` and `test_expressions` pass.
