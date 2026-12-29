# Performance

How many times faster ferrosql is than sqlglot 30.41.0, on one core with nothing cached.
`sqlglot[c]` is sqlglot's compiled version.

| Operation | vs `sqlglot[c]` | vs `sqlglot` |
|---|--:|--:|
| Tokenize | 11x | 60x |
| Parse | 8x | 34x |
| Generate | 13x | 32x |
| Transpile | 39x | 125x |
| Optimize | 14x | 22x |
| Lineage | 13x | 22x |

Measured 2026-12-29 with ferrosql 0.6.2 from PyPI, AMD Ryzen 9 7900X3D (24 threads), Python 3.13.17. The machine
was busy (load 24 to 33), so the engines ran in turns, in six processes each, and each call counts with its fastest
run of 150 (`optimize` and `lineage`: 30). Against `sqlglot[c]`, the two halves of the runs differ by 0x to 3x. Each number is the geometric mean over the 22 TPC-H and 99 TPC-DS queries in
sqlglot's tests, in DuckDB's and Databricks' dialect (`tokenize`, `optimize` and `lineage`: DuckDB's). `lineage`
traces the first named column.

Measure it yourself, from a [clone](https://github.com/bmsuisse/ferrosql) with sqlglot checked out next to it:

```sh
uv run tools/bench.py ../sqlglot --speedup --published 0.6.2   # the table above
uv run tools/bench.py ../sqlglot --pgo                          # latency per statement
uv run tools/bench.py ../sqlglot --pgo --throughput             # threads, batches, awaitables, cache
```

`--pgo` builds a profile-guided wheel like the published ones, trained on other SQL (`tools/pgo_train.py`); a plain
build is slower.

Multi-core and repeated queries, through APIs sqlglot does not have, measured before 0.6. These are throughput
and cache-hit figures, not single-query latency; the ratio is against one core of `sqlglot[c]`.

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

