---
name: impact-analysis
description: Use when dropping, renaming, changing the type or semantics of a SQL table or column, or assessing blast radius before a breaking schema refactor.
---

# Impact Analysis

Assess downstream blast radius with the `ferrosql` MCP tools before approving or editing any breaking change.

1. Call `summary()` first (paginate with `offset=next_offset` until `next_offset` is absent). Inspect `coverage`: `complete`, `parse_errors`, `write_gaps`, `hook_files`, `ambiguous_names`, `notebook_gaps`, `notebooks_not_read`, and `notebooks_unresolved`.
2. Resolve the exact table ID with `tables(filter=...)` when unsure.
3. Call `impact(table, column=...)` and **paginate every `next_offset` page** until absent. Compare returned counts against `total_tables`, `total_columns`, `total_used_by`, and `total_used_by_unknown`. If `truncated` is `true` without `next_offset` on page 1, raise `max_depth` (default `16`, max `32`).
4. Inspect all four surfaces:
   - `affected_tables`: transitive table consumers by hop `depth`.
   - `affected_columns`: downstream column derivations.
   - `used_by`: non-output reads (`WHERE`, `JOIN`, `GROUP BY`, window clauses, notebooks).
   - `used_by_unknown`: table-specific blind spots (hook files, failed parses, unresolved notebooks).
5. Call `trace(table, column)` before altering transformation logic so upstream expressions and clauses are checked.
6. After edits, call `reload()`, verify modified SQL with `check`, and re-run `impact`.

## Mandatory Blind-Spot Disclosure

Never approve a drop or rename without explicitly stating:

- Any gaps when `coverage.complete` is `false` (list concrete files/counts from `summary` and `impact`).
- That `unresolved` and `used_by_unknown` mean **unknown**, not unused.
- That external consumers outside the scanned folder (BI dashboards, apps, exports, other repos) are not visible.
