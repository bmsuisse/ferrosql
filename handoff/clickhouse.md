# ClickHouse port

Parser `parsers/clickhouse.rs`, generator `generators/clickhouse.rs` and `generators/clickhouse/transforms.rs`.
Every method in `ClickHouseParser` and `ClickHouseGenerator` is ported. ClickHouse cases: 73 -> 1426 of 1496, second pass 1603 -> 1622 of 1666.

## Rules and pitfalls
| sqlglot | Rule, example, pitfall |
|---|---|
| parsers/clickhouse.py::_parse_function | `f(a)(b)` and combinator suffixes: `uniqExactIf(x, y)` is a `CombinedAggFunc`. Exact names win over suffix stripping. |
| parsers/clickhouse.py::_parse_query_parameter | `{p: UInt32}` is a `Placeholder`. |
| parsers/clickhouse.py::_parse_value | `VALUES (1, 2)` becomes one tuple per value. |
| generators/clickhouse.py::values_sql | Rows that are not tuples pass `values_as_table=False`: the base writes a `UNION ALL`. |
| generators/clickhouse.py::createable_sql | The Rust base has no `locations` argument, so the override locates the properties again. |
| optimizer/simplify.py::simplify_parens | Only the branches `contains_sql` can reach are ported, inside the generator file. |

## Base code added for ClickHouse (owned by the base area)
`values_sql(values_as_table)`, set operation modifiers on a subquery, `MATCH_CONDITION` in `ON`, computed
columns, `_parse_connector_function`, `detach_sql`, the four aggregate function methods, `apply_sql`,
`altermodifysqlsecurity_sql`, `skipjsoncolumn_sql`, and new slots for the methods ClickHouse overrides.

## Known differences from sqlglot
- `json.a.b[]`: the `dialect` arg of the `JSON` type is a placeholder. Its `repr` says `at 0x?`, reading the
  arg from Python raises `NotImplementedError`, and `optimizer/simplify.rs::generate` rejects it.
- `ON CLUSTER` and `UUID` of `CREATE TABLE` written to a dialect without them are dropped; sqlglot raises `KeyError`.
- `CAST` to a zoned `DateTime64` of an ISO week date (`2023-W01-1`) raises `NotPorted`.
- `int()` of a JSON path subscript accepts ASCII digits only.

## Open (44 cases, none in a ClickHouse file)
- 22 `check_file`: optimizer `qualify_columns` and `pushdown_predicates`.
- 14 `generate` and 5 `validate_identity` expect warnings, which the port does not log.
- 3 `parse_one` with `max_nodes` during the optimizer's alias expansion.
- `lineage` is not a port op.
