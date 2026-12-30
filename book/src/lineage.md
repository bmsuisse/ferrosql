# Column lineage

`lineage(column, sql, schema=...)` returns the node of an output column. `walk()` goes down to the
source columns.

```python
{{#include ../../examples/python/column_lineage.py}}
```

## Partial lineage

`lineage` is sqlglot's: without a schema, one column it cannot resolve fails the query.
`partial_lineage` is ferrosql's own. It reports every output column, gives the sources
which are certain, says why the others are not, and never guesses.

```rust,ignore
{{#include ../../crates/ferrosql/examples/partial_lineage.rs:main}}
```

The result has one `OutputColumn` per output, in select order: `name`, `sources` (catalog, db,
table, column and struct path), `unresolved` (empty when the sources are complete) and `node`, its
node in the graph `graph`, which `walk()` follows as for `lineage`.

`unresolved` | Meaning
---|---
`Ambiguous` | several tables could own the column
`LateralAlias` | the name is an earlier projection's alias or a column of a table without a schema. `sources` and `projection` (its position in that select list) say what the alias would give; they are not sources of the column
`UnknownColumn` | no source has the column
`AllColumns` | `*` over a table without a complete column list
`Unsupported` | a PIVOT or UNPIVOT output which depends on the data or an unknown schema, `* REPLACE`, set operations by name, table functions, lateral
subqueries, `struct.*`, column positions after a `*` of unknown width

- The schema is a function `(catalog, db, table) -> Option<TableSchema>`, called once per table of
  the query. `complete: false` means the table may have more columns.
- The query is taken to run: a name only one source can be seen to have is that source's.
- A name a CTE or subquery lists twice is one column if both pass on the same column unchanged
  (`SELECT v.x, v.x`), as in Spark; else it is `Ambiguous`.
- `CREATE ... AS` and `INSERT` give the lineage of their query.
- Columns go through `PIVOT` and `UNPIVOT`, also in DuckDB's statement forms `PIVOT t ON ..` and
  `UNPIVOT t ON ..`. A pivoted column comes from the pivot's `FOR` column and the columns of its aggregate;
  the value column of an `UNPIVOT` from the columns it unpivots, its name column from none. A pivot without a list
  of values (`PIVOT t ON year`) keeps the columns which pass through; the others are `Unsupported`.
- Empty statements are ignored. A script of several others is an error. Parse it with `Dialect::parse` and give the
  statement you want to `partial_lineage_of`; a `USE` or a view of an earlier one is not applied.
- The call fails only if the SQL does not parse, holds no query, or is over a limit: 1 MiB or
  500000 tokens of text, a tree 3000 deep or 200000 nodes, 1000 CTEs, joins and lateral views,
  1000000 names of CTEs over all scopes, 2000000 names and steps. The parser limits nesting by itself.
