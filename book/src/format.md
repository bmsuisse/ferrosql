# Format SQL

A ferrosql extra: sqlglot has no formatter that keeps the SQL as it is written. `format_sql` changes
line breaks, indentation and spaces, and on request the case of keywords. Names, functions, literals
and comments stay as you wrote them: `nvl` does not become `COALESCE`, as it does with
`transpile(..., pretty=True)`.

```python
{{#include ../../examples/python/format.py}}
```

## Files

```sh
python -m ferrosql format --dialect databricks models/*.sql
python -m ferrosql format --dialect databricks --check models/*.sql
```

The first writes the files in place, the second writes nothing and exits with 1 if a file would
change. An exit code of 2 means that a file could not be read or written. A statement which cannot
be formatted is reported with its line on stderr, and does not change the exit code.

`-` reads stdin and writes the SQL to stdout, as an editor expects of an external formatter. Here
the exit code is 1 if a statement could not be formatted (it is written out as it was), so that the
editor can keep the buffer and show stderr.

```sh
ferrosql format - --dialect databricks < query.sql
```

## Pre-commit

```yaml
repos:
  - repo: https://github.com/bmsuisse/ferrosql
    rev: <tag>
    hooks:
      - id: ferrosql-format
        args: [--dialect, databricks]
      - id: ferrosql-check
        args: [--dialect, databricks]
```

pre-commit builds these hooks from source on the first run, which needs Rust and takes minutes. A
local hook installs the wheel from PyPI instead:

```yaml
repos:
  - repo: local
    hooks:
      - id: ferrosql-format
        name: ferrosql format
        language: python
        additional_dependencies: [ferrosql]
        entry: ferrosql format
        types: [sql]
```

## Style

A statement, clause or parenthesis that fits on a line stays on one. Otherwise its clauses, list
items or conditions each get their own line.

| Option | Default | |
| --- | --- | --- |
| `style` | `default` | or `sqlfmt` (defaults: `indent=4`, `width=88`, `keyword_case="lower"`, compatible with `shandy-sqlfmt`) |
| `indent` | 2 (4 for `sqlfmt`) | Spaces per level, up to 120 columns in all |
| `width` | 88 | Longest line, where there is a place to break it |
| `keyword_case` | `preserve` (`lower` for `sqlfmt`) | or `upper`, `lower`. Functions and types keep their case in `default` and lowercase in `sqlfmt` |
| `comma` | `trailing` | or `leading` |

With `style="sqlfmt"`, `CASE` stays on one line when short and breaks each `when`, `then`, `else`
and `end` onto its own line when long; set operations and the query after CTEs always break;
`IN (...)` and `OVER (...)` fill across lines; trailing line comments get two spaces before them;
and `-- fmt: off` / `-- fmt: on` preserve spans verbatim (both between and within statements).
Because ferrosql parses and checks every statement rather than re-flowing arbitrary tokens, rare
dialect edge cases or statements that do not parse (such as unrendered Jinja blocks) stay unchanged
instead of matching `shandy-sqlfmt` character for character.

A comment stays on its own line or at the end of its line. At the end of a list item it moves behind
the comma, or before it with `leading`. One blank line is kept between statements and before comments.

## Refuse rather than change

Every formatted statement is parsed again. If its tree, its tokens, a literal or a comment differs
from the source, or if formatting it again would change it, the statement stays exactly as it was and
is listed in `unchanged` with its line and the reason. For a statement which does not parse, they are
the line, column and message of the parser. The same happens to a statement that

- does not parse. This includes most templated SQL, such as dbt models with Jinja;
- is only kept as raw text by the parser (`exp.Command`), such as `VACUUM`;
- is a block, such as `BEGIN ... END` with several statements, or a T-SQL script with `GO`.

A script with an unclosed string or comment stays as it is as a whole. Notebook cells need a
semicolon at their end: `-- COMMAND ----------` is a comment like any other. If changing the case of a
keyword would change the tree, the statement is formatted with its keywords as they are.

Databricks and DuckDB are the dialects this is made for. The others work with the same rules, except
Athena and DAX, which are an error.

## Rust

```rust
{{#include ../../crates/ferrosql/examples/format.rs:main}}
```
