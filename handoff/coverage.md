# Rust line coverage (2026-12-24, branch test/coverage, base 096a87a)

Goal (PLAN.md): 100%. Measured with cargo-llvm-cov 0.9.4, CPython 3.13, sqlglot e43ff35.
1913/1917 sqlglot tests pass in both runs (the other 4: test_sqlglotc, test_typing).

## Measure

```sh
cargo install cargo-llvm-cov --locked && rustup component add llvm-tools-preview
python3 tools/run_sqlglot_tests.py ../sqlglot --coverage              # sqlglot's tests only
python3 tools/run_sqlglot_tests.py ../sqlglot --coverage --own-tests  # plus our Python comparisons
```

`--own-tests` runs `tests/python/test_coverage_*.py` and `crates/ferrosql-python/tests/test_*.py`
(the anonymize test existed already and was not counted before).
Run from the repository root, about 4 minutes. For missed lines, keep the profile data and run
`cargo llvm-cov report --text` under the `cargo llvm-cov show-env` environment before the clean.

## Totals

| Crate | sqlglot tests | with our tests |
|---|---|---|
| ferrosql-core | 91.7% (76229/83147) | 93.8% (78013/83147) |
| ferrosql-python | 86.7% (5170/5964) | 89.6% (5344/5964) |
| total | 91.3% (81399/89111) | 93.5% (83357/89111) |

## Our tests

| File in tests/python | Targets |
|---|---|
| test_coverage_dax.py | parsers/dax.rs, parsers/dax/translator.rs |
| test_coverage_executor.py | executor/{env,python,python_generator,table,context}.rs, planner.rs, python executor.rs |
| test_coverage_duckdb.py | generators/duckdb/*.rs |
| test_coverage_helpers.py | helper.rs, transforms.rs (both crates), overrides.rs (both crates) |
| parity.py | shared: expected values come from real sqlglot at run time |

Where sqlglot itself crashes (a non-sqlglot exception), the comparison is skipped.

## Differences found (port bugs, not fixed)

Tests assert these still differ (or mark them expected failures), so a fix must update the test.

1. DAX translator ignores the parser's `schema`: `EVALUATE ADDCOLUMNS(Sales, "d", 1)` with a schema
   gives `SELECT *, ...` instead of the expanded columns.
2. DAX `NATURALLEFTOUTERJOIN(FOO(x), Sales)` and `SUBSTITUTEWITHINDEX(FOO(x), ...)` raise
   `ValueError("'this'")`; sqlglot returns SQL.
3. `transpile(..., write="")`: port writes the `read` dialect, sqlglot the generic one
   (crates/ferrosql-python/src/api.rs `transpile` tests truthiness; Python tests `is None`). No test pins this.
4. `explode_projection_to_unnest` in the generic dialect with two explodes: port wraps `GREATEST` in a
   `CASE ... IS NULL` that sqlglot does not.
5. `helper.is_int/is_float/to_int` reject non-ASCII digits; `to_int` fails above i128; `merge_ranges`
   fails on floats and strings.
6. Generator overrides: no `super().literal_sql`, `format_args`, `unsupported`; `expressions()` lacks
   sqlglot's arguments.
7. Executor: `-0.0` sign of `%`; `str % list` and `interval % interval` results; `POW` of a negative base
   with a fractional exponent (Python returns complex); `SUBSTRING` of an array; `UNION` row order.

## No caller in the library (reported, not deleted)

Found by grep over ferrosql-core and ferrosql-python only; all are `pub`, so outside users may exist.

- `ferrosql-core/src/expressions/constraints.rs` `Ast::constraint_kind` (only in conformance case data).
- `ferrosql-core/src/helper.rs` `csv` (the generator has its own).
- `ferrosql-core/src/trie.rs` `new_trie_from_sequences` (only its own Rust test).

## Per file, sorted by lines still missed

| File (under crates/) | sqlglot tests | with our tests | lines gained | still missed |
|---|---|---|---|---|
| ferrosql-core/src/executor/env.rs | 57.6% | 81.8% | +319 | 239 |
| ferrosql-core/src/optimizer/typing/rules.rs | 83.2% | 83.2% | +0 | 188 |
| ferrosql-python/src/expressions.rs | 85.3% | 85.3% | +0 | 175 |
| ferrosql-core/src/optimizer/qualify_columns.rs | 92.5% | 92.5% | +0 | 163 |
| ferrosql-core/src/dialect_tokenizers.rs | 94.8% | 94.8% | +0 | 141 |
| ferrosql-python/src/optimizer.rs | 88.8% | 88.8% | +0 | 133 |
| ferrosql-core/src/executor/python_generator.rs | 33.0% | 33.0% | +0 | 132 |
| ferrosql-core/src/planner.rs | 79.5% | 79.5% | +0 | 113 |
| ferrosql-python/src/executor.rs | 77.9% | 78.7% | +4 | 111 |
| ferrosql-core/src/executor/python.rs | 86.3% | 90.2% | +43 | 106 |
| ferrosql-core/src/optimizer/simplify.rs | 94.8% | 94.8% | +0 | 104 |
| ferrosql-core/src/parser/ddl.rs | 96.5% | 96.5% | +0 | 103 |
| ferrosql-core/src/transforms.rs | 91.9% | 92.8% | +14 | 103 |
| ferrosql-core/src/lineage.rs | 87.6% | 87.6% | +0 | 89 |
| ferrosql-core/src/parser/query.rs | 96.4% | 96.4% | +0 | 89 |
| ferrosql-core/src/optimizer/annotate_types.rs | 94.6% | 94.6% | +0 | 80 |
| ferrosql-core/src/optimizer/typing/data.rs | 88.0% | 90.1% | +16 | 77 |
| ferrosql-core/src/tokenizer_core.rs | 91.1% | 93.1% | +22 | 76 |
| ferrosql-core/src/generator/expr.rs | 96.9% | 97.0% | +1 | 74 |
| ferrosql-core/src/generators/duckdb/methods.rs | 90.3% | 90.3% | +0 | 74 |
| ferrosql-core/src/executor/table.rs | 62.2% | 62.2% | +0 | 73 |
| ferrosql-core/src/dialects/helpers.rs | 96.2% | 96.2% | +0 | 70 |
| ferrosql-core/src/optimizer/merge_subqueries.rs | 92.1% | 92.1% | +0 | 69 |
| ferrosql-core/src/optimizer/pushdown_projections.rs | 87.1% | 87.8% | +4 | 69 |
| ferrosql-core/src/parsers/snowflake.rs | 95.3% | 95.3% | +0 | 67 |
| ferrosql-core/src/expressions/core.rs | 89.6% | 89.6% | +0 | 65 |
| ferrosql-python/src/builders.rs | 93.8% | 93.8% | +0 | 63 |
| ferrosql-core/src/parser/port.rs | 93.0% | 93.0% | +0 | 62 |
| ferrosql-core/src/optimizer/schema.rs | 89.8% | 89.8% | +0 | 61 |
| ferrosql-core/src/generators/duckdb/more.rs | 80.3% | 89.5% | +52 | 59 |
| ferrosql-core/src/parsers/clickhouse.rs | 93.7% | 93.7% | +0 | 58 |
| ferrosql-core/src/generators/tsql.rs | 94.5% | 94.5% | +0 | 54 |
| ferrosql-core/src/generators/singlestore.rs | 91.3% | 91.3% | +0 | 52 |
| ferrosql-core/src/helper.rs | 82.5% | 92.5% | +70 | 52 |
| ferrosql-core/src/parser/primary.rs | 95.4% | 95.4% | +0 | 51 |
| ferrosql-core/src/parser/functions.rs | 96.7% | 96.7% | +0 | 48 |
| ferrosql-core/src/generators/sqlite.rs | 93.7% | 93.7% | +0 | 47 |
| ferrosql-core/src/parsers/tsql.rs | 94.4% | 94.4% | +0 | 47 |
| ferrosql-core/src/generator/jsonpath.rs | 72.8% | 72.8% | +0 | 46 |
| ferrosql-core/src/generators/postgres.rs | 95.2% | 95.2% | +0 | 46 |
| ferrosql-core/src/executor/context.rs | 74.5% | 83.6% | +25 | 45 |
| ferrosql-core/src/optimizer/unnest_subqueries.rs | 95.2% | 95.2% | +0 | 45 |
| ferrosql-core/src/generators/redshift.rs | 80.5% | 80.5% | +0 | 44 |
| ferrosql-core/src/generators/duckdb/extra.rs | 90.8% | 90.8% | +0 | 43 |
| ferrosql-core/src/generators/hive.rs | 93.7% | 93.7% | +0 | 43 |
| ferrosql-core/src/generators/duckdb/transform.rs | 77.1% | 94.5% | +132 | 42 |
| ferrosql-core/src/parsers/sqlite.rs | 90.6% | 90.6% | +0 | 42 |
| ferrosql-core/src/parsers/spark2.rs | 86.7% | 86.7% | +0 | 40 |
| ferrosql-core/src/generators/exasol.rs | 91.9% | 91.9% | +0 | 39 |
| ferrosql-core/src/generators/presto.rs | 94.9% | 95.1% | +1 | 39 |
| ferrosql-core/src/parser/expr.rs | 95.9% | 95.9% | +0 | 38 |
| ferrosql-core/src/parsers/dax/translator.rs | 19.6% | 96.8% | +923 | 38 |
| ferrosql-core/src/expressions/query.rs | 93.7% | 93.7% | +0 | 35 |
| ferrosql-core/src/generators/doris.rs | 94.2% | 94.2% | +0 | 35 |
| ferrosql-core/src/parsers/bigquery.rs | 96.1% | 96.1% | +0 | 35 |
| ferrosql-core/src/generator/query.rs | 97.8% | 97.8% | +0 | 34 |
| ferrosql-python/src/overrides.rs | 60.2% | 86.9% | +69 | 34 |
| ferrosql-core/src/generators/bigquery.rs | 94.4% | 94.4% | +0 | 33 |
| ferrosql-core/src/parsers/redshift.rs | 81.8% | 81.8% | +0 | 33 |
| ferrosql-core/src/optimizer/resolver.rs | 94.2% | 94.2% | +0 | 32 |
| ferrosql-core/src/parsers/teradata.rs | 94.6% | 94.6% | +0 | 32 |
| ferrosql-core/src/ast/core.rs | 95.4% | 95.4% | +0 | 31 |
| ferrosql-core/src/optimizer/scope.rs | 96.7% | 96.7% | +0 | 31 |
| ferrosql-core/src/generator/commands.rs | 94.1% | 94.1% | +0 | 30 |
| ferrosql-core/src/optimizer/optimizer.rs | 65.1% | 65.1% | +0 | 30 |
| ferrosql-core/src/generators/clickhouse/transforms.rs | 90.3% | 90.3% | +0 | 29 |
| ferrosql-core/src/generators/snowflake.rs | 96.7% | 96.8% | +1 | 29 |
| ferrosql-core/src/generators/drill.rs | 80.0% | 80.0% | +0 | 28 |
| ferrosql-core/src/parsers/exasol.rs | 85.1% | 85.1% | +0 | 28 |
| ferrosql-core/src/generators/starrocks.rs | 90.2% | 90.2% | +0 | 26 |
| ferrosql-core/src/parsers/hive.rs | 94.0% | 94.0% | +0 | 26 |
| ferrosql-core/src/parsers/mysql.rs | 96.8% | 96.8% | +0 | 26 |
| ferrosql-core/src/generators/duckdb/scalar.rs | 96.4% | 96.5% | +1 | 24 |
| ferrosql-core/src/dialects/mod.rs | 92.9% | 92.9% | +0 | 23 |
| ferrosql-core/src/generator/properties.rs | 96.5% | 96.5% | +0 | 23 |
| ferrosql-core/src/trie.rs | 51.1% | 51.1% | +0 | 23 |
| ferrosql-core/src/generators/snowflake/unnest.rs | 93.1% | 93.1% | +0 | 22 |
| ferrosql-core/src/parsers/postgres.rs | 95.6% | 95.6% | +0 | 22 |
| ferrosql-python/src/modules.rs | 88.4% | 93.8% | +19 | 22 |
| ferrosql-core/src/generators/duckdb/temporal.rs | 96.3% | 96.3% | +0 | 21 |
| ferrosql-core/src/parser/types.rs | 95.1% | 95.1% | +0 | 21 |
| ferrosql-core/src/diff.rs | 95.1% | 95.1% | +0 | 20 |
| ferrosql-core/src/expressions/functions.rs | 42.9% | 42.9% | +0 | 20 |
| ferrosql-core/src/generator/extras.rs | 93.5% | 93.5% | +0 | 20 |
| ferrosql-core/src/generator/ddl.rs | 97.9% | 97.9% | +0 | 19 |
| ferrosql-core/src/generator/mod.rs | 95.8% | 96.0% | +1 | 19 |
| ferrosql-core/src/lib.rs | 0.0% | 0.0% | +0 | 19 |
| ferrosql-core/src/parser/commands.rs | 97.4% | 97.4% | +0 | 19 |
| ferrosql-python/src/api.rs | 94.6% | 94.6% | +0 | 19 |
| ferrosql-core/src/generators/mysql.rs | 96.3% | 96.3% | +0 | 18 |
| ferrosql-core/src/optimizer/canonicalize_internal_names.rs | 95.0% | 95.0% | +0 | 18 |
| ferrosql-core/src/optimizer/normalize.rs | 90.5% | 90.5% | +0 | 18 |
| ferrosql-core/src/parsers/oracle.rs | 95.2% | 95.2% | +0 | 18 |
| ferrosql-core/src/expressions/builders.rs | 97.2% | 97.2% | +0 | 17 |
| ferrosql-core/src/parser/statement.rs | 97.9% | 97.9% | +0 | 17 |
| ferrosql-core/src/anonymize.rs | 94.6% | 95.2% | +2 | 16 |
| ferrosql-core/src/executor/mod.rs | 82.1% | 83.2% | +1 | 16 |
| ferrosql-core/src/parsers/dax.rs | 29.9% | 92.5% | +134 | 16 |
| ferrosql-core/src/parsers/duckdb.rs | 97.5% | 97.5% | +0 | 16 |
| ferrosql-python/src/statements.rs | 97.4% | 97.4% | +0 | 16 |
| ferrosql-core/src/generator/types.rs | 91.2% | 91.2% | +0 | 15 |
| ferrosql-core/src/parsers/doris.rs | 96.1% | 96.1% | +0 | 15 |
| ferrosql-core/src/serde.rs | 87.5% | 87.5% | +0 | 15 |
| ferrosql-core/src/optimizer/pushdown_predicates.rs | 96.0% | 96.0% | +0 | 14 |
| ferrosql-core/src/parser/dml.rs | 97.1% | 97.1% | +0 | 14 |
| ferrosql-core/src/ast/repr.rs | 89.1% | 89.1% | +0 | 13 |
| ferrosql-core/src/generators/spark.rs | 95.3% | 95.3% | +0 | 13 |
| ferrosql-core/src/generators/teradata.rs | 95.0% | 95.0% | +0 | 13 |
| ferrosql-core/src/generators/trino.rs | 93.6% | 93.6% | +0 | 13 |
| ferrosql-core/src/optimizer/qualify_tables.rs | 96.6% | 96.6% | +0 | 13 |
| ferrosql-core/src/parsers/prql.rs | 93.0% | 93.0% | +0 | 13 |
| ferrosql-python/src/anonymize.rs | 43.0% | 86.0% | +40 | 13 |
| ferrosql-core/src/generators/fabric.rs | 91.7% | 91.7% | +0 | 12 |
| ferrosql-core/src/jsonpath.rs | 93.8% | 93.8% | +0 | 12 |
| ferrosql-core/src/parser/mod.rs | 97.6% | 97.6% | +0 | 12 |
| ferrosql-core/src/parsers/singlestore.rs | 95.4% | 95.4% | +0 | 12 |
| ferrosql-python/src/transforms.rs | 48.0% | 88.2% | +41 | 12 |
| ferrosql-core/src/generators/databricks.rs | 95.8% | 95.8% | +0 | 11 |
| ferrosql-core/src/optimizer/canonicalize.rs | 95.0% | 95.4% | +1 | 11 |
| ferrosql-core/src/parsers/trino.rs | 96.2% | 96.2% | +0 | 11 |
| ferrosql-core/src/generators/bigquery/transforms.rs | 98.0% | 98.0% | +0 | 10 |
| ferrosql-core/src/generators/oracle.rs | 95.8% | 95.8% | +0 | 10 |
| ferrosql-core/src/optimizer/py_values.rs | 95.3% | 96.7% | +4 | 10 |
| ferrosql-core/src/parsers/drill.rs | 56.5% | 56.5% | +0 | 10 |
| ferrosql-core/src/parsers/mod.rs | 37.5% | 37.5% | +0 | 10 |
| ferrosql-core/src/parsers/presto.rs | 97.0% | 97.0% | +0 | 10 |
| ferrosql-core/src/ast/handle.rs | 93.8% | 93.8% | +0 | 9 |
| ferrosql-core/src/errors.rs | 93.2% | 93.2% | +0 | 9 |
| ferrosql-core/src/generators/spark2.rs | 97.3% | 97.3% | +0 | 9 |
| ferrosql-core/src/optimizer/eliminate_subqueries.rs | 95.5% | 95.5% | +0 | 9 |
| ferrosql-python/src/lineage.rs | 91.8% | 91.8% | +0 | 9 |
| ferrosql-python/src/tokens.rs | 86.8% | 86.8% | +0 | 9 |
| ferrosql-core/src/ast/walk.rs | 94.7% | 94.7% | +0 | 8 |
| ferrosql-core/src/expressions/temporal.rs | 55.6% | 55.6% | +0 | 8 |
| ferrosql-core/src/generators/duckdb/arrays.rs | 98.5% | 98.5% | +0 | 8 |
| ferrosql-core/src/parsers/databricks.rs | 93.3% | 93.3% | +0 | 8 |
| ferrosql-core/src/parsers/dremio.rs | 91.6% | 91.6% | +0 | 8 |
| ferrosql-core/src/expressions/mod.rs | 50.0% | 50.0% | +0 | 7 |
| ferrosql-core/src/overrides.rs | 0.0% | 0.0% | +0 | 7 |
| ferrosql-core/src/parsers/tableau.rs | 58.8% | 58.8% | +0 | 7 |
| ferrosql-core/src/expressions/datatypes.rs | 89.5% | 89.5% | +0 | 6 |
| ferrosql-core/src/parsers/risingwave.rs | 90.0% | 90.0% | +0 | 6 |
| ferrosql-core/src/generator/dml.rs | 98.6% | 98.6% | +0 | 5 |
| ferrosql-core/src/generator/port.rs | 98.9% | 98.9% | +0 | 5 |
| ferrosql-core/src/generators/clickhouse.rs | 99.0% | 99.0% | +0 | 5 |
| ferrosql-core/src/optimizer/optimize_joins.rs | 96.1% | 96.1% | +0 | 5 |
| ferrosql-core/src/parsers/starrocks.rs | 98.3% | 98.3% | +0 | 5 |
| ferrosql-core/src/ast/mod.rs | 97.7% | 97.7% | +0 | 4 |
| ferrosql-core/src/athena.rs | 94.8% | 94.8% | +0 | 4 |
| ferrosql-core/src/dialects/attributes.rs | 90.7% | 90.7% | +0 | 4 |
| ferrosql-core/src/generators/materialize.rs | 94.5% | 94.5% | +0 | 4 |
| ferrosql-core/src/optimizer/isolate_table_selects.rs | 91.8% | 91.8% | +0 | 4 |
| ferrosql-core/src/optimizer/journal.rs | 42.9% | 42.9% | +0 | 4 |
| ferrosql-core/src/parser/misc.rs | 91.7% | 91.7% | +0 | 4 |
| ferrosql-core/src/parsers/materialize.rs | 91.5% | 91.5% | +0 | 4 |
| ferrosql-core/src/unported.rs | 87.9% | 87.9% | +0 | 4 |
| ferrosql-python/src/errors.rs | 93.9% | 95.1% | +1 | 4 |
| ferrosql-core/src/ast/builders.rs | 94.8% | 94.8% | +0 | 3 |
| ferrosql-core/src/expressions/constraints.rs | 0.0% | 0.0% | +0 | 3 |
| ferrosql-core/src/expressions/ddl.rs | 0.0% | 0.0% | +0 | 3 |
| ferrosql-core/src/generator/hive_base.rs | 97.4% | 97.4% | +0 | 3 |
| ferrosql-core/src/generator/ml.rs | 97.7% | 97.7% | +0 | 3 |
| ferrosql-core/src/generator/nodes.rs | 96.3% | 96.3% | +0 | 3 |
| ferrosql-core/src/generators/dremio.rs | 95.8% | 95.8% | +0 | 3 |
| ferrosql-core/src/optimizer/eliminate_joins.rs | 98.5% | 98.5% | +0 | 3 |
| ferrosql-core/src/optimizer/helpers.rs | 95.8% | 95.8% | +0 | 3 |
| ferrosql-core/src/parsers/spark.rs | 97.5% | 97.5% | +0 | 3 |
| ferrosql-core/src/dialects/data.rs | 99.3% | 99.3% | +0 | 2 |
| ferrosql-core/src/expressions/array.rs | 84.6% | 84.6% | +0 | 2 |
| ferrosql-core/src/generator/misc.rs | 98.6% | 98.6% | +0 | 2 |
| ferrosql-core/src/generators/bigquery/array_agg.rs | 98.8% | 98.8% | +0 | 2 |
| ferrosql-core/src/generators/dax.rs | 17.4% | 91.3% | +17 | 2 |
| ferrosql-core/src/generators/duckdb/build.rs | 97.4% | 97.4% | +0 | 2 |
| ferrosql-core/src/generators/risingwave.rs | 90.5% | 90.5% | +0 | 2 |
| ferrosql-core/src/generators/tableau.rs | 94.1% | 94.1% | +0 | 2 |
| ferrosql-core/src/optimizer/normalize_identifiers.rs | 98.0% | 98.0% | +0 | 2 |
| ferrosql-core/src/parser/schema.rs | 98.4% | 98.4% | +0 | 2 |
| ferrosql-core/src/generators/athena.rs | 98.8% | 98.8% | +0 | 1 |
| ferrosql-core/src/generators/druid.rs | 90.9% | 90.9% | +0 | 1 |
| ferrosql-core/src/generators/dune.rs | 90.9% | 90.9% | +0 | 1 |
| ferrosql-core/src/log.rs | 90.9% | 90.9% | +0 | 1 |
| ferrosql-core/src/optimizer/eliminate_ctes.rs | 97.4% | 97.4% | +0 | 1 |
| ferrosql-core/src/parsers/athena.rs | 97.3% | 97.3% | +0 | 1 |
| ferrosql-core/src/parsers/druid.rs | 80.0% | 80.0% | +0 | 1 |
| ferrosql-core/src/parsers/fabric.rs | 92.3% | 92.3% | +0 | 1 |
| ferrosql-core/src/time.rs | 98.2% | 98.2% | +0 | 1 |
| ferrosql-core/src/ast/class.rs | 100.0% | 100.0% | +0 | 0 |
| ferrosql-core/src/expressions/dml.rs | 100.0% | 100.0% | +0 | 0 |
| ferrosql-core/src/expressions/properties.rs | 100.0% | 100.0% | +0 | 0 |
| ferrosql-core/src/generators/duckdb.rs | 100.0% | 100.0% | +0 | 0 |
| ferrosql-core/src/generators/mod.rs | 100.0% | 100.0% | +0 | 0 |
| ferrosql-core/src/optimizer/qualify.rs | 100.0% | 100.0% | +0 | 0 |
| ferrosql-core/src/tokens.rs | 100.0% | 100.0% | +0 | 0 |
| ferrosql-python/src/lib.rs | 100.0% | 100.0% | +0 | 0 |
| ferrosql-python/src/time.rs | 100.0% | 100.0% | +0 | 0 |
