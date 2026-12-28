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

## Composable clauses

Empty-eliding `Fragment` combinators build optional `WHERE`, `SET`, `ORDER BY`, and comma lists
without string concatenation:

| Language | Combinators | Empty helpers |
|---|---|---|
| Rust (`ferrosql::template`) | `where_all`, `where_any`, `and_all`, `or_all`, `set_all`, `order_by`, `comma_all`, `opt`, `asc`, `desc` | `Fragment::empty()`, `Fragment::is_empty()` |
| Python 3.14 (`ferrosql`) | `where_all`, `where_any`, `and_all`, `or_all`, `set_all`, `order_by`, `comma_all`, `opt`, `asc`, `desc` | `Fragment.is_empty()` |
| TypeScript (`@bmsuisse/ferrosql`) | `whereAll`, `whereAny`, `andAll`, `orAll`, `setAll`, `orderBy`, `commaAll`, `opt`, `asc`, `desc` | `Fragment.isEmpty` |
| C# (`Bmsuisse.Ferrosql`) | `Sql.WhereAll`, `Sql.WhereAny`, `Sql.AndAll`, `Sql.OrAll`, `Sql.SetAll`, `Sql.OrderBy`, `Sql.CommaAll`, `Sql.Opt`, `Sql.Asc`, `Sql.Desc` | `SqlFragment.IsEmpty` |

- Empty, `None`, and `null` items are dropped. When nothing remains, `where_all`, `where_any`,
  `set_all`, `order_by`, `and_all`, `or_all`, and `comma_all` return an empty fragment that elides
  cleanly in `sql`, `render`, and `bind`.
- One item keeps its prefix (`WHERE `, `SET `, `ORDER BY `) with no extra parentheses. Two or more
  items joined with `AND` or `OR` are wrapped in parentheses per item.
- `asc(col)` and `desc(col)` quote column identifiers safely via `:column`.
- Splicing a fragment that ends in an unterminated `--` line comment inserts `\n` automatically so
  the following `)` or clause is not swallowed.
- For `UPDATE` statements, check `updates.is_empty()` before building the query with `set_all`, since
  sqlglot's parser accepts an `UPDATE` without `SET`.

### Rust

```rust
use ferrosql::template::{TemplateError, asc, comma_all, desc, opt, or_all, order_by, set_all, where_all};
use ferrosql::{bind, fragment};

fn build_query(name: Option<&str>, min_age: Option<i64>, role: &str) -> Result<(), TemplateError> {
    let w = where_all([
        opt(name, |n| fragment!("name = {n}")),
        opt(min_age, |a| fragment!("age >= {a}")),
        Ok(Some(or_all([
            fragment!("role = {role}"),
            fragment!("staff = {flag}", flag = true),
        ])?)),
    ])?;
    let cols = comma_all([fragment!("id")?, fragment!("name")?])?;
    let o = order_by([asc("name"), desc("id")])?;
    let bound = bind!("postgres", "SELECT {cols} FROM users {w} {o}")?;
    // SELECT id, name FROM users WHERE (name = $1) AND ((role = $2) OR (staff = $3)) ORDER BY "name" ASC, "id" DESC

    let updates = set_all([opt(name, |n| fragment!("name = {n}"))])?;
    if !updates.is_empty() {
        let _upd = bind!("postgres", "UPDATE users {updates} WHERE id = {id}", id = 42_i64)?;
    }
    Ok(())
}
```

### Python 3.14

```python
import ferrosql

name: str | None = "alice"
min_age: int | None = None
role = "admin"

w = ferrosql.where_all([
    ferrosql.opt(name, lambda n: t"name = {n}"),
    ferrosql.opt(min_age, lambda a: t"age >= {a}"),
    ferrosql.or_all([t"role = {role}", t"staff = {True}"]),
])
o = ferrosql.order_by([ferrosql.asc("name"), ferrosql.desc("id")])
sql, params = ferrosql.bind(t"SELECT id, name FROM users {w} {o}", dialect="postgres")
# sql:    SELECT id, name FROM users WHERE (name = $1) AND ((role = $2) OR (staff = $3)) ORDER BY "name" ASC, "id" DESC
# params: ['alice', 'admin', True]

updates = ferrosql.set_all([ferrosql.opt(name, lambda n: t"name = {n}")])
if not updates.is_empty():
    upd_sql, upd_params = ferrosql.bind(
        t"UPDATE users {updates} WHERE id = {42}", dialect="postgres"
    )
```

### TypeScript

```ts
import { asc, bind, desc, fragment, opt, orAll, orderBy, setAll, whereAll } from '@bmsuisse/ferrosql'

const name: string | null = 'alice'
const minAge: number | null = null
const role = 'admin'

const w = whereAll([
  opt(name, (n) => fragment`name = ${n}`),
  opt(minAge, (a) => fragment`age >= ${a}`),
  orAll([fragment`role = ${role}`, fragment`staff = ${true}`]),
])
const o = orderBy([asc('name'), desc('id')])
const { sql, params } = bind('postgres')`SELECT id, name FROM users ${w} ${o}`
// sql:    SELECT id, name FROM users WHERE (name = $1) AND ((role = $2) OR (staff = $3)) ORDER BY "name" ASC, "id" DESC
// params: ['alice', 'admin', true]

const updates = setAll([opt(name, (n) => fragment`name = ${n}`)])
if (!updates.isEmpty) {
  const upd = bind('postgres')`UPDATE users ${updates} WHERE id = ${42}`
}
```

### C#

```csharp
using Bmsuisse.Ferrosql;

string? name = "alice";
int? minAge = null;
var role = "admin";

var w = Sql.WhereAll([
    Sql.Opt(name, n => Sql.Fragment($"name = {n}")),
    Sql.Opt(minAge, a => Sql.Fragment($"age >= {a}")),
    Sql.OrAll([
        Sql.Fragment($"role = {role}"),
        Sql.Fragment($"staff = {true}"),
    ]),
]);
var o = Sql.OrderBy([Sql.Asc("name"), Sql.Desc("id")]);
var bound = Sql.Bind($"SELECT id, name FROM users {w} {o}", "postgres");
// bound.Sql:    SELECT id, name FROM users WHERE (name = $1) AND ((role = $2) OR (staff = $3)) ORDER BY "name" ASC, "id" DESC
// bound.Params: ["alice", "admin", true]

var updates = Sql.SetAll([Sql.Opt(name, n => Sql.Fragment($"name = {n}"))]);
if (!updates.IsEmpty)
{
    var upd = Sql.Bind($"UPDATE users {updates} WHERE id = {42}", "postgres");
}
```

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
