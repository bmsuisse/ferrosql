# pyexpressions (owner C): expressions, builders, transforms

`test_expressions` 79/80, `test_build` 1/1, `test_transforms` 8/8.

## Rules (sqlglot file::function)
- `transforms.py`: each plain transform is one row of `TRANSFORMS` in `transforms.rs`. Its `assert`s
  (`eliminate_join_marks`) surface as `AssertionError`; the core reports them as value errors.
- `expressions/builders.py::func` is `Dialect::func`. Example: `func("abs", 5)` is `ABS(5)`. Pitfall:
  an unknown name is `Anonymous`, but a known one that only parsing can build is a `ValueError`.
- `expressions/datatypes.py::DataType.from_str` is `data_type_from_str`: it parses with
  `ErrorLevel.IGNORE`, so `varchar(100) collate 'x'` is `VARCHAR(100)`. `is_type` passes `udt=True`.
- `parse_one(into=Expr)` parses an expression, not a statement: `select("begin")` is a column, while
  `with_(as_=...)` passes no `into`.

## Open
- `test_expressions.test_assert_is` needs `Identifier.__module__` to read
  `sqlglot.expressions.core` under the stand-in package: `compat/sqlglot/__init__.py`, owner lead.
- Not bound: `apply_index_offset`, `column_table_names`, `find_tables`, `maybe_copy`,
  `normalize_table_name`, `replace_children`, `replace_tree`, `unwrap_text_casts`, `Expr.to_s`,
  the members `Bracket.index_offset`, `IntervalOp.interval`, `HexString.literal_type`,
  `Join.is_semi_or_anti_join`, `Limit.is_limit_all`, `Map.keys`/`values`, `Pivot.fields`/
  `output_columns`, `Subquery.is_wrapper`, `Table.to_column`, `TsOrDsAdd.return_type`,
  `VarMap.keys`/`values`, and `transforms.preprocess`.

## Known differences from sqlglot
- `eliminate_window_clause(should_inline=)` and `ctas_with_tmp_tables_to_create_tmp_view(
  tmp_storage_provider=)` raise `NotImplementedError`: a Python callback cannot run on a locked tree.
