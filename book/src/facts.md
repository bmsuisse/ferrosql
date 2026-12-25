# Tables a query reads and writes

A ferrosql extra: sqlglot has no counterpart. `query_facts` lists, for each statement of a script,
every table read and written, the tables each output column reads, and the conditions which filter
or join rows. It is meant for access checks and audit logs.

```python
{{#include ../../examples/python/facts.py}}
```

## Read `complete` first

The table lists are all the statement names only where `complete` is true. Otherwise `incomplete`
says why, and a table may be missing:

- syntax kept as a raw command, or a statement other than a query, `INSERT`, `UPDATE`, `DELETE`,
  `MERGE`, `TRUNCATE`, or `CREATE`, `ALTER` and `DROP` of a table or view
- a function sqlglot does not know, which may be a user's that reads tables, and any function
  qualified by a schema
- a table function, a table named by a variable or `IDENTIFIER(...)`, or syntax the parser reads
  as something else, such as `(TABLE t)` and `x IN t`
- a write to files, an external `LOCATION`, or through a name which is also a CTE's
- a script run by `TRANSFORM`, or SQL with a `/*!` comment, which MySQL runs

SQL which does not parse, or is too large or deep, is an error.

Even complete facts only name what the statement names. What a view, a policy, a trigger, a
foreign key or a built in function reads is not known here. Each statement is taken on its own:
`USE` and temporary views of earlier statements are not applied.

## Functions you vouch for

Name the functions known to read no tables and they no longer make anything incomplete:
`known_functions=["udf_*", "main.tools.clean"]` (a trailing `*` is a prefix, case is ignored) or a
`(name) -> bool`; in Rust, `query_facts_with`. A name is matched as written, with its schema if it
has one. For `databricks`, these are known already: `arrays_overlap`, `date_part`, `format_number`,
`get`, `is_account_group_member`, `is_variant_null`, `make_date`, `raise_error`, `range`,
`try_variant_get`, `url_decode`, `url_encode`, `variant_explode`, `variant_explode_outer`,
`variant_get`, `weekday` and `xxhash64`.

## Over, never under

Where it cannot be told, more is listed:

- a column of a CTE or derived table reads every table of its body
- `UPDATE` with joins writes all joined tables
- `UPDATE a ... FROM t AS a` writes `t` in T-SQL, MySQL and Teradata, and `a` and `t` elsewhere
- every table an `ALTER` or `DROP` names counts as written, also one it only references
- in a script, names are as written: `t` and `main.t` are listed apart

## Predicates

Each predicate has its clause (`where`, `having`, `qualify`, `on`, `using`, `merge_on`, `when`),
its SQL and the columns it names with the table columns they come from. A column with `complete`
false could not be traced. In Python the SQL has `?` for every literal unless `redact=False`, and
is `None` if it cannot be redacted in full, or once a million nodes of predicates are written.

## Rust

`query_facts` returns the tree with the facts, so that a predicate is a node of it.

```rust
{{#include ../../crates/ferrosql/examples/facts.rs:main}}
```
