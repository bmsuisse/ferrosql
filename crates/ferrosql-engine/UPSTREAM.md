# Upstream

Derived from `polyglot-sql` 0.14.11, https://github.com/tobilg/polyglot commit
`7398943370e83832bf2c3d0d0ec5c8d423d07da9`, MIT (see `LICENSE`). This is now ferrosql's own code.

Removed: OpenLineage export, TypeScript bindings, function catalogs, examples, benchmarks.
The commit "Vendor polyglot-sql 0.14.11 unchanged" is the base for comparing with upstream.

Four tests fail here exactly as they do in the unchanged 0.14.11 package: `test_clickhouse_parser_all`
(needs a ClickHouse checkout), two `sqlglot_compat` integer alias tests and
`tpch_query2_transpile_postgres_to_fabric`.
