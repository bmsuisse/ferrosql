# Performance

Run from a [clone](https://github.com/bmsuisse/ferrosql), with sqlglot checked out next to it:

```sh
uv run tools/bench.py ../sqlglot --pgo                # latency per statement
uv run tools/bench.py ../sqlglot --pgo --throughput   # threads, batches, awaitables, cache
```

Method: sqlglot's 22 TPC-H queries, against `sqlglot[c]==30.41.0` (compiled) and pure `sqlglot`, each
in its own process. Percentiles are over 100 calls of each statement, garbage collector on. `--pgo`
builds a profile-guided wheel trained on other SQL (`tools/pgo_train.py`); a plain build is slower.

Measured 2026-12-28 for `0.5.0` at `bf78a87`, AMD Ryzen 9 7900X3D (24 threads), Python 3.13.17,
load 1.4–3.0, PGO wheel, one core, nothing cached, median over 3 rounds.

Geometric-mean speedup across TPC-H, TPC-DS and identity corpora (DuckDB and Databricks):

| Operation | vs sqlglot[c] | vs pure sqlglot |
|---|--:|--:|
| `tokenize` | 4.1x | 21.1x |
| `parse` | 8.6x | 29.3x |
| `generate` | 8.8x | 18.6x |
| `transpile` | 26.5x | 75.0x |
| `optimize` | 13.2x | 21.9x |
| `lineage` | 11.7x | 22.1x |

Representative median latency (us per statement, DuckDB except where noted):

| Task | ferrosql | sqlglot[c] | pure sqlglot | vs sqlglot[c] |
|---|--:|--:|--:|--:|
| TPC-H tokenize | 8.74 | 34.48 | 197.91 | 3.9x |
| TPC-H parse | 16.52 | 156.99 | 545.69 | 9.5x |
| TPC-H generate | 13.40 | 115.63 | 259.98 | 8.6x |
| TPC-H transpile (`duckdb -> databricks`) | 3.69 | 342.93 | 894.66 | 92.9x |
| TPC-H transpile (`databricks -> duckdb`) | 4.79 | 257.56 | 746.83 | 53.8x |
| TPC-H optimize | 420.62 | 5,653.75 | 9,173.30 | 13.4x |
| TPC-H lineage | 79.62 | 937.61 | 1,785.16 | 11.8x |
| TPC-DS parse | 37.11 | 324.99 | 1,207.13 | 8.8x |
| TPC-DS transpile (`duckdb -> databricks`) | 29.38 | 620.87 | 1,825.21 | 21.1x |
| TPC-DS optimize | 898.06 | 11,795.00 | 20,014.62 | 13.1x |
| TPC-DS lineage | 203.02 | 2,490.44 | 4,565.97 | 12.3x |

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

