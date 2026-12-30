# Does the translated SQL mean the same?

Parity tests compare ferrosql with sqlglot, so they cannot see what both get wrong. These checks run the SQL.
Testing finds counterexamples and stops them returning; it does not prove that every query is right.

| Command | Finds | Engines |
|---|---|---|
| `python tools/semantic_ablation.py` | arguments lost on the way, listed in `tests/semantics/ablation_allowed.json` | none |
| `python tools/semantic_runner.py` | a ledger case that no longer does what its status says | DuckDB, Spark |
| `python tools/semantic_catalogue.py check` | functions the engines have gained or lost | DuckDB, Spark |
| `python tools/semantic_sweep.py --check` | a DuckDB signature whose status changed | DuckDB, Spark |
| `python tools/semantic_harvest.py` | a new failure among the engines' documented examples, or one that was loud and is now a wrong result | DuckDB, Spark |

Run them with `uv run --group semantics`; Spark needs Java 17 or newer. `--update` (runner), a plain run (sweep) and
`--update` (harvest) rewrite the recorded files: review the diff. `semantic_sweep.py report` lists the known
differences, silent ones first: `known-different` is a wrong result, `target-error` a query the target engine rejects. The fields of a ledger line are in `tools/semantics.py`.

Spark is not Databricks, so its evidence is `spark-verified`. Not checked: functions that only Databricks has,
Photon and warehouse behaviour and settings, Unity Catalog, and which row wins a tie.
