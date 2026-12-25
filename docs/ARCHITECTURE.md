# Architecture rounds (owner asked for 10; Claude + Codex, 2026-12-25)

Order overall: speed, architecture, cleanup, nanolize (unattended, merge if green, tag before, never push).
Keep following sqlglot: `// py:` mappings and file correspondence stay. No test weakened. Behaviour = sqlglot,
but not its crashes or silent data loss.

| Round | Goal |
|---|---|
| 1 | Trustworthy gates (cargo test --workspace, named failures) and speed baseline |
| 2 | All generators registered and reproducible |
| 3 | Audit crate split boundaries, public API, mapping scan |
| 4 | One core path for parse-with-schema and transpile (core, python, conformance) |
| 5 | Thin bindings: shared warning drain and error mapping; move business logic to core |
| 6 | Dialect method declaration (pilot two dialects first) |
| 7 | Python packaging: real .py files, private _native, stubs |
| 8 | Recorded-case checker: measure unique coverage, reduce upkeep, lose no case |
| 9 | Speed: profiled hotspots only |
| 10 | Remaining waste; then nanolize, incrementally by upstream file |

A round with no concrete finding is recorded as empty, not filled. Two empty reviews in a row end the rounds.
Every round: fmt, clippy -D warnings, cargo test --workspace, recorded-case ratchet, sqlglot tests --strict,
pytest, benchmark (investigate reproducible regressions above 3%).



## Speed stretch goals (over compiled sqlglot, `sqlglot[c]`)

| Measure | At start | Goal |
|---|---|---|
| Parse | 2.3x | 20x |
| Transpile | 2.5-3x | 30x |
| Optimize | 5x | 50x |
| Repeated query (opt-in cache) | - | 1000x |
| Batch throughput, all cores vs one sqlglot core | - | 200x |

Targets, not results. Report first-time, repeat and multi-core numbers separately.
