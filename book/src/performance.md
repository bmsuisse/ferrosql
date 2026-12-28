# Performance

Run from a [clone](https://github.com/bmsuisse/ferrosql), with sqlglot checked out next to it:

```sh
uv run tools/bench.py ../sqlglot --pgo                # latency per statement
uv run tools/bench.py ../sqlglot --pgo --throughput   # threads, batches, awaitables, cache
```

Method: sqlglot's 22 TPC-H queries, against `sqlglot[c]==30.41.0` (compiled) and pure `sqlglot`, each
in its own process. Percentiles are over 100 calls of each statement, garbage collector on. `--pgo`
builds a profile-guided wheel trained on other SQL (`tools/pgo_train.py`); a plain build is slower.

Measured 2026-12-28 for `0.5.1` at `8eb6b2a`, AMD Ryzen 9 7900X3D (24 threads), Python 3.13.17,
load 1.3–2.3, PGO wheel, one core, nothing cached, median over 3 rounds.

<p>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed-dark.svg">
    <img alt="Single-core speedup vs sqlglot[c] (compiled)" src="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed.svg" width="720">
  </picture>
</p>

<p>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed-pure-dark.svg">
    <img alt="Single-core speedup vs pure sqlglot" src="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed-pure.svg" width="720">
  </picture>
</p>

Geometric-mean speedup across TPC-H and TPC-DS (DuckDB and Databricks) — all 6/6 operations above 10×
vs `sqlglot[c]`:

| Operation | vs sqlglot[c] | vs pure sqlglot |
|---|--:|--:|
| `tokenize` | 11.0× | 65.7× |
| `parse` | 10.3× | 37.0× |
| `generate` | 18.7× | 38.9× |
| `transpile` | 37.3× | 110.1× |
| `optimize` | 13.6× | 22.6× |
| `lineage` | 11.7× | 22.1× |

Representative median latency (`us` per statement, DuckDB except where noted):

| Task | ferrosql | sqlglot[c] | pure sqlglot | vs sqlglot[c] |
|---|--:|--:|--:|--:|
| TPC-H tokenize | 3.18 | 34.97 | 203.45 | 11.0× |
| TPC-H parse | 15.03 | 156.47 | 552.66 | 10.4× |
| TPC-H parse (`databricks`) | 14.84 | 167.35 | 568.56 | 11.3× |
| TPC-H generate | 6.57 | 114.61 | 255.93 | 17.4× |
| TPC-H generate (`databricks`) | 10.06 | 212.60 | 420.13 | 21.1× |
| TPC-H transpile (`duckdb -> databricks`) | 3.67 | 342.88 | 903.99 | 93.3× |
| TPC-H transpile (`databricks -> duckdb`) | 4.76 | 256.44 | 750.74 | 53.9× |
| TPC-H optimize | 401.76 | 5,576.57 | 9,027.51 | 13.9× |
| TPC-H lineage | 80.09 | 938.40 | 1,801.47 | 11.7× |
| TPC-DS tokenize | 7.30 | 78.62 | 497.05 | 10.8× |
| TPC-DS parse | 33.79 | 321.99 | 1,204.15 | 9.5× |
| TPC-DS parse (`databricks`) | 33.01 | 328.80 | 1,232.08 | 10.0× |
| TPC-DS generate | 15.46 | 271.51 | 592.06 | 17.6× |
| TPC-DS transpile (`duckdb -> databricks`) | 28.57 | 616.73 | 1,799.28 | 21.6× |
| TPC-DS optimize | 859.75 | 11,651.25 | 19,841.84 | 13.6× |
| TPC-DS lineage | 204.75 | 2,514.44 | 4,527.93 | 12.3× |

Including the tiny `identity` benchmark, 5-corpus geomeans vs `sqlglot[c]` are `tokenize` 10.7×,
`parse` 9.3×, `generate` 16.3×, `transpile` 26.9×, `optimize` 13.6×, `lineage` 11.7×.

Multi-core and repeated queries, through APIs sqlglot does not have. These are throughput and
cache-hit figures, not single-query latency; the ratio is against one core of `sqlglot[c]`.

<p>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed-batch-dark.svg">
    <img alt="Batches on 24 threads vs sqlglot[c] on one core" src="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/speed-batch.svg" width="720">
  </picture>
</p>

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

