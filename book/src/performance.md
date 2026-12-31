# Performance

How many times faster ferrosql is than sqlglot 30.41.0, on one core with nothing cached.
`sqlglot[c]` is sqlglot's compiled version.

| Operation | vs `sqlglot[c]` | vs `sqlglot` |
|---|--:|--:|
| Tokenize | 13x | 72x |
| Parse | 8x | 39x |
| Generate | 12x | 32x |
| Transpile | 32x | 128x |
| Optimize | 15x | 25x |
| Lineage | 12x | 23x |

Measured 2026-12-31 with ferrosql 1.0.0 (PGO release build), Apple M2 (8 cores), Python 3.13.1.
The machine had background load (load ~14 at start), so the engines ran in turns, in three processes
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

Multi-core and repeated queries, through APIs sqlglot does not have, measured 2026-12-31 with ferrosql 1.0.0
(PGO release build) on the same machine (load 9.4 at start, 5.6 at end), on batches of 880 statements
(44 TPC queries, 20 times). These are throughput and cache-hit figures, not single-query latency; the ratio is
against one core of `sqlglot[c]`.

| Case | ferrosql | vs `sqlglot[c]` |
|---|--:|--:|
| `parse_many`, 8 cores | 82,718 statements/s | 21x |
| `transpile_many`, 8 cores | 348,595–456,156 statements/s | 125–238x |
| `optimize_many`, 8 cores | 5,921 statements/s | 64x |
| transpile, cache hit | 0.63–0.80 us | about 560–650x |
| optimize, cache hit | 0.75 us | over 14,000x |

The awaitables (`atranspile`, ...) keep the event loop free but cost about 137 us per `SELECT 1` call, more than
`asyncio.to_thread` (113 us), though `gather` on `optimize duckdb` runs faster with the native awaitable
(3,427 statements/s vs 1,375 statements/s). For many small queries use a batch, or `atranspile_many`.
A cache is fixed to one set of dialects, options and schema, and refuses custom dialects.

