# SQL templating

A ferrosql extra; sqlglot has none. The template is parsed with a placeholder per slot, and each
placeholder node is then replaced by a node built from its value. No value is ever written into the
SQL text.

## Python

`ferrosql.sql(t"...", dialect=...)` takes a t-string, so it needs Python 3.14+. It returns an
expression.

```python
{{#include ../../examples/python/tstring.py}}
```

## Rust

`sql!` takes named slots and returns the tree and its root. `ferrosql::template::sql` is the same
with a slice of `(name, Arg)`. `{{` and `}}` are literal braces.

```rust
{{#include ../../crates/ferrosql/examples/template.rs:main}}
```

## Slots

| Slot | Value | Written as |
|---|---|---|
| `{v}` | `str`, `int`, `float`, `Decimal`, `bool`, `None`, `date`, `datetime`, `bytes` | a literal (`bytes` as `UNHEX('..')`) |
| `{v}` after `IN` | list or tuple of the above | the items of `IN (...)` |
| `{v}` | a ferrosql expression | a copy of the tree, in parentheses where needed |
| `{v:ident}` | `str` or `Identifier` | one quoted name, dots included |
| `{v:table}` | `str` or `Table` | 1 to 3 quoted names, split at dots |
| `{v:column}` | `str` or `Column` | 1 to 4 quoted names, split at dots |

Anything else raises: other types (`TypeError`), and unknown specs, `!r`, `!s`, `!a`, `=`, NaN,
infinity, empty lists, or a slot inside a string, quoted name or comment or glued to other text
(`ValueError`).

## Limits

- Generate with the database's dialect: `query.sql("databricks")`. Without a dialect, text is
  escaped for the base dialect, which leaves backslashes alone.
- Some generators write a function name, collation or JSON key without quotes. A slot with text is
  therefore tried in every built-in dialect and refused if one would not quote it: for example
  `x[{k}]`, `SHA2(x, {n})` with a str, or `COLLATE`. Custom dialects are not tried.
- Only built-in escaping is checked. Changing the returned tree afterwards is not.
- An expression you pass in is inserted as built: what is in it is your own.
- Quoted names are case sensitive in some databases.
- The template is parsed before the values go in, so a literal that the parser would rewrite, such as
  a date format, is kept as given.
- One slot stands where the parser reads a value or a name. Type names, units, function names and
  other keywords cannot be slots.
