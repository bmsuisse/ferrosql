---
name: optimize-sql
description: Use when simplifying, rewriting, or optimizing SQL queries in a codebase with ferrosql's lineage and optimize tools.
---

# Optimize SQL with ferrosql

Ask the `ferrosql` MCP tools before reading files.

1. `tables` to find the table, `lineage` for where a column comes from and who reads it, `sql` for the query.
2. `duplicates` for CTEs and subqueries repeated across files.
3. `optimize` for schema-aware query rewrites, then propose the change as a diff. Check every rewritten query with `check`.
4. After editing SQL files, call `reload` so subsequent `tables`, `lineage`, `trace`, `impact`, `duplicates`, and `check` calls reflect the changes.
5. Before removing a column or table, say that readers outside the scanned folder (reports, exports) are not seen.
6. Lineage marked unresolved is unknown, not absent. Never claim a rewrite returns the same rows unless you ran both.

Related skills: `impact-analysis` (breaking drops/renames), `sql-audit` (warehouse-wide debt & ROI), `transpile-sql` (cross-dialect migrations), and `setup-lineage-meta` (`lineage.meta.toml` & catalog stats).
