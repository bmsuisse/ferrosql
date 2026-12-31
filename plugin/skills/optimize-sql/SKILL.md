---
name: optimize-sql
description: Analyse and simplify a SQL codebase with ferrosql's lineage tools. Use for lineage questions, impact of a column change, duplicated CTEs or queries, and SQL optimization.
---

# Optimize SQL with ferrosql

Ask the `ferrosql` MCP tools before reading files.

1. `tables` to find the table, `lineage` for where a column comes from and who reads it, `sql` for the query.
2. `duplicates` for CTEs and subqueries repeated across files.
3. Propose the change as a diff. Check every rewritten query with `check`.
4. After editing SQL files, call `reload` so subsequent `tables`, `lineage`, `trace`, `impact`, `duplicates`, and `check` calls reflect the changes.
5. Before removing a column or table, say that readers outside the scanned folder (reports, exports) are not seen.
6. Lineage marked unresolved is unknown, not absent. Never claim a rewrite returns the same rows unless you ran both.
