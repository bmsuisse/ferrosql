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

Multi-core and repeated queries, through APIs sqlglot does not have, measured 2026-12-30 with ferrosql 0.6.2 on the
same machine, now quiet (load 1), on batches of 880 statements (44 TPC queries, 20 times). These are throughput and
cache-hit figures, not single-query latency; the ratio is against one core of `sqlglot[c]`.

| Case | ferrosql | vs `sqlglot[c]` |
|---|--:|--:|
| `parse_many`, 24 threads | 91,000 statements/s | 14x |
| `transpile_many`, 24 threads | 860,000 statements/s | 220-300x |
| `optimize_many`, 24 threads | 11,000 statements/s | 66x |
| transpile, cache hit | 0.25 us | about 1,000x |
| optimize, cache hit | 0.26 us | over 10,000x |

The awaitables (`atranspile`, ...) keep the event loop free but cost about 70 us per call, more than
`asyncio.to_thread` (24 us). For many small queries use a batch, or `atranspile_many`.
A cache is fixed to one set of dialects, options and schema, and refuses custom dialects.

