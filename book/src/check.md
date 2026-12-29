# Check a query before it runs

A ferrosql extra: sqlglot has no counterpart. `check` validates a query against a schema and returns
every finding, each with a kind, the bytes of the SQL it is about, a message and close names.

```python
{{#include ../../examples/python/check.py}}
```

## Files

```sh
ferrosql check models/ --dialect databricks
ferrosql check --schema models/ --dialect databricks changed.sql
```

Every statement of the files, or of the `.sql` files of the folders, is checked, and each error is
printed as `file:line:col: message`. The exit code is 1 if there is one, and 2 if a path or the
dialect cannot be read. Hints and what was left `unchecked` are not printed.

A finding is printed only where it is certain; in doubt there is none. With no `--dialect`, the
command says so when it found something.

The tables are those of a folder: `--schema`, else the folder which is checked, and for files the
current folder. The [MCP server's](lineage-app.md) `check` reads them the same way. A table's columns
are known where

- a `CREATE TABLE t (..)` or `CREATE VIEW v (..)` lists them, with what `ALTER TABLE .. ADD` adds, or
- a `CREATE .. AS` query, or a file of one query without a `CREATE`, names every one of them.

An `INSERT` never defines columns, so a folder of `CREATE TABLE` statements alone checks table names
and columns. Nothing is reported about the columns of a table which is renamed, loses or renames a
column, is temporary, is made `LIKE` another one, is written by a statement which is not followed, or
whose query has an unnamed expression such as `count(*)`.

In a script, what `DECLARE` and `SET VARIABLE` name are variables, and after a `USE` a short name may
mean any table. Names starting with `__` are taken for the columns a framework adds. A script with
blocks, loops or procedures is not checked at all.

A syntax error means that ferrosql cannot read the statement, so syntax which a vendor added lately
may be reported.

A table which a file of that folder reads but none defines is taken to be a source table, with unknown
columns. So a misspelled table name in a file which is part of the folder is not reported. To catch
it, give `--schema` a folder which holds the definitions and not the queries you check.

## Kinds

| Kind | Meaning |
| --- | --- |
| `syntax_error` | The SQL does not parse. Nothing else is checked then. |
| `unknown_table` | A table the schema does not have, or a qualifier which names nothing. |
| `unknown_column` | No table in scope has the column, and all of them are fully known. |
| `ambiguous_column` | Two or more tables are known to have it. |
| `unknown_column_hint` | A hint, not an error: `x.nope` where the table `x` is fully known and lacks `nope`, but another source has unknown columns, so it may be the field `nope` of a column `x` of that one. |
| `unchecked` | Not an error: something was left unchecked, and the message says what. |

## What passes

A finding needs proof from the schema, so a passed check does not mean that the query runs.

- A column which could belong to a table of unknown or incomplete columns, a `PIVOT`, a table
  function, `UNNEST` or a lateral view without column names, or a derived table with an unaliased
  expression in its select list.
- A name which is also a projection alias, a table in scope or a pseudo column such as `rowid`.
- Files read as tables, `information_schema` and other system tables, `ORDER BY` of a set
  operation, lambda parameters.
- In a `LATERAL VIEW`, a name which is not qualified by a table or derived table of its query.
- Types, functions, grouping and the number of columns are not checked at all.

The `check` function takes one query and no script, so a session variable is an unknown column to it,
and temporary views and other tables made earlier in a session belong in the schema. No column is
reported in a query with pipe syntax, `MATCH_RECOGNIZE`, a recursive `SEARCH` or `CYCLE` clause,
`VALUES` without column names, a function body or, in BigQuery, `UNNEST`.

Only one statement is checked: a query, or the query of `CREATE ... AS` or `INSERT`. The target of an
`INSERT` is not looked up.

## Limits

SQL over 1 MiB, very large or deep trees and very wide joins come back `unchecked`. At most 100
findings are listed, and suggestions stop after a fixed amount of work. A tokenizer error, such as an
unclosed quote, spans from where the tokenizer gave up to the end.

## Rust

`check` asks for each table of the query through a closure, with the `TableSchema` of
`partial_lineage`; `check_tables` takes a list. Neither keeps shared state.

```rust
{{#include ../../crates/ferrosql/examples/check.rs:main}}
```
