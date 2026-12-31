# Performance

How many times faster ferrosql is than sqlglot 30.41.0, on one core with nothing cached.
`sqlglot[c]` is sqlglot's compiled version.

| Operation | vs `sqlglot[c]` | vs `sqlglot` |
|---|--:|--:|
| Tokenize | 12x | 66x |
| Parse | 6x | 30x |
| Generate | 8x | 21x |
| Transpile | 29x | 111x |
| Optimize | 13x | 21x |
| Lineage | 11x | 20x |

Measured 2026-12-30 with ferrosql 1.0.0 (non-PGO release build; `llvm-tools` was not installed), Apple M2
(8 cores), Python 3.13.1. The machine was busy (load 27 to 49), so the engines ran in turns, in six processes
each, and each call counts with its fastest run of 150 (`optimize` and `lineage`: 30). Each number is the
geometric mean over the 22 TPC-H and 99 TPC-DS queries in sqlglot's tests, in DuckDB's and Databricks' dialect
(`tokenize`, `optimize` and `lineage`: DuckDB's). `lineage` traces the first named column.

Measure it yourself, from a [clone](https://github.com/bmsuisse/ferrosql) with sqlglot checked out next to it:

```sh
uv run tools/bench.py ../sqlglot --speedup --published 1.0.0   # the table above
uv run tools/bench.py ../sqlglot --pgo                          # latency per statement
uv run tools/bench.py ../sqlglot --pgo --throughput             # threads, batches, awaitables, cache
```

`--pgo` builds a profile-guided wheel like the published ones, trained on other SQL (`tools/pgo_train.py`); a plain
build is slower.

Multi-core and repeated queries, through APIs sqlglot does not have, measured 2026-12-30 with ferrosql 1.0.0
(non-PGO release build) on the same machine (load 25.1 at start, 6.2 at end), on batches of 880 statements
(44 TPC queries, 20 times). These are throughput and cache-hit figures, not single-query latency; the ratio is
against one core of `sqlglot[c]`.

| Case | ferrosql | vs `sqlglot[c]` |
|---|--:|--:|
| `parse_many`, 8 cores | 69,352 statements/s | 15x |
| `transpile_many`, 8 cores | 308,695–402,439 statements/s | 121–189x |
| `optimize_many`, 8 cores | 5,359 statements/s | 54x |
| transpile, cache hit | 1.92–2.36 us | about 200x |
| optimize, cache hit | 2.16 us | about 4,600x |

The awaitables (`atranspile`, ...) keep the event loop free but cost about 104 us per `SELECT 1` call, more than
`asyncio.to_thread` (71.7 us), though `gather` on `optimize duckdb` runs faster with the native awaitable
(4,681 statements/s vs 1,349 statements/s). For many small queries use a batch, or `atranspile_many`.
A cache is fixed to one set of dialects, options and schema, and refuses custom dialects.

