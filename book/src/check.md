# Check a query before it runs

A ferrosql extra: sqlglot has no counterpart. `check` validates a query against a schema and returns
every finding, each with a kind, the bytes of the SQL it is about, a message and close names.

```python
{{#include ../../examples/python/check.py}}
```

## Files

```sh
ferrosql check models/ --dialect databricks
ferrosql check models/ --dialect databricks --names
ferrosql check --names --schema models/ --dialect databricks changed.sql
```

Every statement of the files, or of the `.sql` files of the folders, is checked, and each finding is
printed as `file:line:col: message`. The exit code is 1 if there is one, and 2 if a path or the
dialect cannot be read.

By default only what ferrosql cannot read is reported. With `--names`, unknown tables and columns are
reported too. Hints and what was left `unchecked` are not printed.

**`--names` may report a valid name in rare statements**, so do not let a blocking hook depend on it.
The [pre-commit hook](format.md#pre-commit) does not pass it.

## Names

A finding about a name is meant to be printed only where it is certain; in doubt there is none. With
no `--dialect`, the command says so when it found something.

Names are looked up in three kinds of statement only: a query, `INSERT` with a query and without
`ON CONFLICT` or `RETURNING`, and `CREATE TABLE` or `CREATE VIEW` with a query, each reading at
least one table. No name at all is reported in

- a file of which any statement cannot be read, since that statement could have defined it,
- a script which changes what names mean, with `USE` or a `search_path`,
- a script with a statement which may bring any table: `CALL`, `EXEC`, `ATTACH`, `CREATE DATABASE`,
  a notebook's `-- MAGIC %python` cell and whatever else is not understood,
- a T-SQL or Fabric file with `GO`,
- a script with blocks, loops or procedures.

The tables are those of a folder: `--schema`, else the folder which is checked, and for files the
current folder. The [MCP server's](lineage-app.md) `check` reads them the same way. A table's columns
are known where

- a `CREATE TABLE t (..)` or `CREATE VIEW v (..)` lists them, with what `ALTER TABLE .. ADD` adds, or
- a `CREATE .. AS` query, or a file of one query without a `CREATE`, names every one of them.

An `INSERT` never defines columns, so a folder of `CREATE TABLE` statements alone checks table names
and columns. Nothing is reported about the columns of a table which is renamed, swapped, loses or
renames a column, is temporary or external, is made `LIKE` another one, is written by a statement
which is not followed, is read by a script before the script creates it, or whose query has an
unnamed expression such as `count(*)`. A name stands for the table of the same name as written:
where only `s.t` is defined, `t` and `other.t` exist, with unknown columns.

In a script, what `DECLARE` and `SET VARIABLE` name are variables. Names starting with `__` are
taken for the columns a framework adds.

`ferrosql cannot read this:` is a statement which ferrosql does not parse. That is no proof that it
is wrong: a vendor may have added the syntax lately.

A table which a file of that folder reads but none defines is taken to be a source table, with unknown
columns. So a misspelled table name in a file which is part of the folder is not reported. To catch
it, give `--schema` a folder which holds the definitions and not the queries you check.

A file over 10 MiB is not checked, and a notice says so. In the schema folder only the names of its
tables are read.

## Kinds

| Kind | Meaning |
| --- | --- |
| `syntax_error` | ferrosql does not parse the SQL. Nothing else is checked then. |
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
`VALUES` without column names, a function or macro body, `CONNECT BY`, `FOR UPDATE OF`, a CTE which
is no query (a writing CTE, `PIVOT`) or, in BigQuery, `UNNEST`. `seq.NEXTVAL` and names starting with
`$` are not looked up, nor are `window` and `session_window`. No name is reported in a query with a
parenthesized source which is no query, such as `(PIVOT ..)` or `(DESCRIBE t)`.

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
