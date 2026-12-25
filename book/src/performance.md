# Performance

Run from a [clone](https://github.com/bmsuisse/ferrosql), with sqlglot checked out next to it:

```sh
uv run tools/bench.py ../sqlglot --pgo                # latency per statement
uv run tools/bench.py ../sqlglot --pgo --throughput   # threads, batches, awaitables, cache
```

Method: sqlglot's 22 TPC-H queries, against `sqlglot[c]==30.41.0` (compiled) and pure `sqlglot`, each
in its own process. Percentiles are over 100 calls of each statement, garbage collector on. `--pgo`
builds a profile-guided wheel trained on other SQL (`tools/pgo_train.py`); a plain build is slower.

Measured 2026-12-25 at `fec14ed`, AMD Ryzen 9 7900X3D (24 threads), Python 3.13.17, load 3.5.
One core, nothing cached, median ms per statement:

| Task | ferrosql | sqlglot[c] | pure sqlglot | vs sqlglot[c], per pass |
|---|--:|--:|--:|--:|
| parse (duckdb) | 0.027 | 0.130 | 0.496 | 5.5x |
| parse, then walk every node | 0.068 | 0.157 | 0.538 | 2.0x |
| duckdb to databricks | 0.056 | 0.318 | 0.824 | 5.7x |
| databricks to duckdb | 0.053 | 0.224 | 0.670 | 4.5x |
| optimize (duckdb) | 0.539 | 5.06 | 7.91 | 9.7x |

Multi-core and repeated queries, through APIs sqlglot does not have. These are throughput and
cache-hit figures, not single-query latency; the ratio is against one core of `sqlglot[c]`.

| Case | ferrosql | vs sqlglot[c] | Measured at, load |
|---|--:|--:|---|
| `parse_many`, 24 threads | 246,000 statements/s | 39x | `fec14ed`, 1 |
| `transpile_many`, 24 threads | 156,000 statements/s | 40-55x | `ad52b28`, 7 |
| `optimize_many`, 24 threads | 21,000 statements/s | 120x | `fec14ed`, 1 |
| transpile, cache hit | 0.29 us | about 1,000x | `ad52b28`, 7 |
| optimize, cache hit | 0.30 us | over 10,000x | `ad52b28`, 7 |

The awaitables (`atranspile`, ...) keep the event loop free but cost about 80 us per call, more than
`asyncio.to_thread` (30 us). For many small queries use a batch, or `atranspile_many`.
A cache is fixed to one set of dialects, options and schema, and refuses custom dialects.

