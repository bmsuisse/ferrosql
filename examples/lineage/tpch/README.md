# TPC-H lineage example

Views in plain Databricks SQL (`CREATE OR REPLACE VIEW ... AS`) built from standard TPC-H queries
(Q1, Q3, Q5, Q6, and Q10) over `tpch.customer`, `tpch.lineitem`, `tpch.nation`, `tpch.orders`,
`tpch.region`, and `tpch.supplier`. Those base tables have no SQL files and appear as `source`
nodes.

```sh
cargo run -p ferrosql-lineage -- examples/lineage/tpch
# or with uv:
uv run python -m ferrosql lineage examples/lineage/tpch
```
