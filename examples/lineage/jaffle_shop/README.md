# jaffle_shop lineage example

Adapted from dbt Labs' [`jaffle_shop`](https://github.com/dbt-labs/jaffle_shop) example project
(Apache-2.0 licence). The models are rewritten as plain Databricks SQL (`CREATE OR REPLACE VIEW ... AS`)
without Jinja:

- `raw.customers`, `raw.orders`, and `raw.payments` have no SQL files and appear as `source` nodes.
- `staging/` contains `stg_customers`, `stg_orders`, and `stg_payments`.
- `marts/` contains `customers` and `orders`, using CTEs, joins, and aggregations.

```sh
cargo run -p ferrosql-lineage -- examples/lineage/jaffle_shop
# or with uv:
uv run python -m ferrosql lineage examples/lineage/jaffle_shop
```
