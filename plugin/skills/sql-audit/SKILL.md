---
name: sql-audit
description: Use when auditing a SQL codebase or data warehouse for bottlenecks, tech debt, duplicated logic, architectural layer violations, or high-ROI cleanup opportunities.
---

# SQL Codebase Audit

Use the `ferrosql` MCP tools to gather warehouse-wide evidence before reading raw files.

1. Call `summary()` (paginate `offset=next_offset` until absent) to collect `by_layer`, `top_upstream` and `top_downstream` hubs, `errors`/`error_tables`, `unresolved`, and `coverage` gaps.
2. Call `duplicates()` (paginate `offset=next_offset`). For any group with `next_occurrence_offset`, fetch the rest with `offset=<group_index>, limit=1, occurrence_offset=<next_occurrence_offset>`. Rank candidates by `total_occurrences * len(sql)` and `files` spread to spot copy-pasted CTEs/subqueries worth extracting. Check `sql_truncated` and read full text via `sql(table)`.
3. Call `tables()` (paginate `offset=next_offset`) and inspect by `columns`, `unresolved`, `error`, and `meta` (`rows`, `size`, `files`) to flag:
   - Overly wide tables and high-`unresolved` (`SELECT *`) chains.
   - Tables with parse/analysis `error`.
   - Stale `_test`, `_beta`, `_old`, `_bak`, or `_tmp` copies.
4. Call `lineage(table)` on hubs and cross-layer tables to catch layer-boundary violations (e.g., staging/transf reading core/marts, semantic/marts bypassing core straight to raw).
5. Call `search(query)` (paginate `offset=next_offset`) for common SQL smells (`SELECT *`, `CROSS JOIN`, `SELECT DISTINCT`, `UNION` vs `UNION ALL`), prioritizing high-fan-out hubs and large tables from `meta`.
6. Report findings prioritized by ROI (fan-out, duplication impact, table size) and include concrete file/table IDs. If `meta` lacks row or size stats, recommend `setup-lineage-meta`.
