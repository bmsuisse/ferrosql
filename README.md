<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/logo-dark.svg">
    <img alt="ferrosql" src="https://raw.githubusercontent.com/bmsuisse/ferrosql/main/assets/logo.svg" width="420">
  </picture>
</p>

ferrosql is a SQL toolkit written in Rust, for Python, TypeScript (Bun and Node), C# (.NET) and Rust.
It can parse, transpile between dialects, format, optimize, trace column lineage, template SQL safely and
execute queries on tables in memory. It is inspired by [sqlglot](https://github.com/tobymao/sqlglot),
started as a port of it, and we try to stay in parity.

[User guide](https://bmsuisse.github.io/ferrosql/) | [Examples](https://github.com/bmsuisse/ferrosql/blob/main/examples/README.md) | [Changelog](https://github.com/bmsuisse/ferrosql/blob/main/CHANGELOG.md)

## Install

Python 3.10 or later:

```sh
pip install ferrosql    # or: uv add ferrosql
```

There are wheels for Linux (x86_64, aarch64), macOS (arm64, x86_64) and Windows (x64). Elsewhere
pip builds from source, which needs a recent Rust toolchain.

Rust:

```sh
cargo add ferrosql
```

TypeScript and C# are not on npm or NuGet yet: build them from a clone, as shown below.

## Python

```python
import ferrosql
from ferrosql.executor import execute
from ferrosql.lineage import lineage
from ferrosql.optimizer import optimize

# Parse
tree = ferrosql.parse_one("SELECT IFNULL(a, 0) FROM t", read="mysql")
print(tree.sql("postgres"))
# SELECT COALESCE(a, 0) FROM t

# Transpile
print(ferrosql.transpile("SELECT TOP 5 name FROM users", read="tsql", write="postgres"))
# ['SELECT name FROM users LIMIT 5']

# Format
print(ferrosql.format_sql("select a,b from t where a>1 and b<2 -- keep me", dialect="duckdb").sql)
# select a, b from t where a > 1 and b < 2 -- keep me

# Optimize
print(optimize("SELECT a FROM t WHERE 1 = 1", schema={"t": {"a": "int"}}).sql())
# SELECT "t"."a" AS "a" FROM "t" AS "t"

# Column lineage
node = lineage("total", "SELECT SUM(amount) AS total FROM orders", schema=None)
print([step.name for step in node.walk()])
# ['total', 'orders.amount']

# Execute on tables in memory
print(execute("SELECT SUM(n) AS s FROM t", tables={"t": [{"n": 1}, {"n": 2}]}).rows)
# [(3,)]
```

## Command line

```sh
ferrosql format models/*.sql                  # in place; --check writes nothing
ferrosql format - < query.sql                 # stdin to stdout, for editors
ferrosql check models/ --dialect databricks   # file:line:col: message, exit code 1
ferrosql check models/ --names                # unknown tables and columns too
```

`check` reports what it cannot read. With `--names` it also reports unknown tables and columns, against
what a folder's own SQL defines and reads ([details](https://bmsuisse.github.io/ferrosql/check.html));
that may be wrong about rare statements, so it is not for a blocking hook. Both are
[pre-commit hooks](https://bmsuisse.github.io/ferrosql/format.html#pre-commit).

## Performance

How many times faster ferrosql 1.0.0 is than sqlglot 30.41.0, on one core with nothing cached.
`sqlglot[c]` is sqlglot's compiled version.

| Operation | vs `sqlglot[c]` | vs `sqlglot` |
|---|--:|--:|
| Tokenize | 13x | 72x |
| Parse | 8x | 39x |
| Generate | 12x | 32x |
| Transpile | 32x | 128x |
| Optimize | 15x | 25x |
| Lineage | 12x | 23x |

Averages over the 121 queries of TPC-H and TPC-DS, measured 2026-12-31 on an Apple M2 (8 cores,
Python 3.13.1, PGO release build under host load ~14). See
[the performance page](https://bmsuisse.github.io/ferrosql/performance.html) for the method, batches on many
cores and caching.

## SQL templating

Values in a template become escaped literals (or bind parameters with `bind` / `bind!`), never raw
SQL. Names need `:i` (`:ident`), `:table` or `:column`; `:l` forces a literal and `:q` splices an
expression or nested fragment. See [the guide](https://bmsuisse.github.io/ferrosql/templating.html).
Python needs 3.14+ for t-strings:

```python
import ferrosql

name = "x' OR '1'='1"
query = ferrosql.sql(
    t"SELECT * FROM {'sales.customers':table} WHERE name = {name} AND id IN {[1, 2, 3]}",
    dialect="databricks",
)
written = query.sql("databricks")
print(written)
```

That prints ``SELECT * FROM `sales`.`customers` WHERE name = 'x\' OR \'1\'=\'1' AND id IN (1, 2, 3)``.

In Rust the same rules apply through `sql!`, `render!`, `bind!` and `fragment!` (inline variable
capture, shorthand `tbl`, or explicit `name = expr`):

```rust
use ferrosql::dialects::Dialect;
use ferrosql::template::{Param, TemplateError};
use ferrosql::{bind, fragment, sql};

fn main() -> Result<(), TemplateError> {
    let tbl = "sales.customers";
    let name = "x' OR '1'='1";
    let ids = vec![1, 2, 3];
    let (mut ast, root) = sql!(
        "duckdb",
        "SELECT * FROM {tbl:table} WHERE name = {name} AND id IN {ids}",
    )?;
    let duckdb = Dialect::get_or_raise("duckdb")?;
    let written = duckdb.generate(&mut ast, root, Default::default())?;
    assert_eq!(
        written,
        r#"SELECT * FROM "sales"."customers" WHERE name = 'x'' OR ''1''=''1' AND id IN (1, 2, 3)"#
    );

    let role = "admin";
    let cond = fragment!("name = {name} AND role = {role:l}")?;
    let bound = bind!("postgres", "SELECT * FROM {tbl:i} WHERE {cond}")?;
    assert_eq!(
        bound.sql,
        r#"SELECT * FROM "sales.customers" WHERE name = $1 AND role = 'admin'"#
    );
    assert_eq!(bound.params, vec![Param::Str(name.to_owned())]);
    Ok(())
}
```

In TypeScript, use tagged templates with `ident` (`i`), `table`, `column`, `literal` (`l`) and `fragment`:

```ts
import { bind, fragment, i, l, sql, table } from './index.js'

const name = "x' OR '1'='1"
const cond = fragment`name = ${name} AND role = ${l('admin')}`
sql('postgres')`SELECT * FROM ${table('sales.customers')} WHERE ${cond}`
bind('postgres')`SELECT * FROM ${i('users')} WHERE ${cond}`
```

In C#, `Sql.Render`, `Sql.Bind` and `Sql.Fragment` use `[InterpolatedStringHandler]` with `:i`,
`:table`, `:column`, `:l` and `:q`:

```csharp
var cond = Sql.Fragment($"name = {name} AND role = {"admin":l}");
string rendered = Sql.Render($"SELECT * FROM {tbl:table} WHERE {cond}", "postgres");
BoundSql bound = Sql.Bind($"SELECT * FROM {tbl:i} WHERE {cond:q}", "postgres");
```

### Composable clauses

Empty-eliding `Fragment` combinators (`where_all`/`whereAll`/`WhereAll`, `where_any`, `and_all`,
`or_all`, `set_all`, `order_by`, `comma_all`, `opt`, `asc`, `desc`) drop empty, `None`, and `null`
parts, keep single clauses free of extra parentheses, guard trailing `--` line comments with `\n`,
and expose `is_empty` / `isEmpty()` / `IsEmpty`.

Python 3.14+:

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
```

Rust:

```rust
use ferrosql::template::{TemplateError, asc, comma_all, desc, opt, or_all, order_by, where_all};
use ferrosql::{bind, fragment};

fn main() -> Result<(), TemplateError> {
    let name: Option<&str> = Some("alice");
    let min_age: Option<i64> = None;
    let role = "admin";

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
    Ok(())
}
```

TypeScript:

```ts
const w = whereAll([
  opt(name, (n) => fragment`name = ${n}`),
  opt(minAge, (a) => fragment`age >= ${a}`),
  orAll([fragment`role = ${role}`, fragment`staff = ${true}`]),
])
const o = orderBy([asc('name'), desc('id')])
const { sql, params } = bind('postgres')`SELECT id, name FROM users ${w} ${o}`

const updates = setAll([opt(name, (n) => fragment`name = ${n}`)])
if (!updates.isEmpty()) {
  const upd = bind('postgres')`UPDATE users ${updates} WHERE id = ${42}`
}
```

C#:

```csharp
var w = Sql.WhereAll([
    Sql.Opt(name, n => Sql.Fragment($"name = {n}")),
    Sql.Opt(minAge, a => Sql.Fragment($"age >= {a}")),
    Sql.OrAll([Sql.Fragment($"role = {role}"), Sql.Fragment($"staff = {true}")]),
]);
var o = Sql.OrderBy([Sql.Asc("name"), Sql.Desc("id")]);
var bound = Sql.Bind($"SELECT id, name FROM users {w} {o}", "postgres");

var updates = Sql.SetAll([Sql.Opt(name, n => Sql.Fragment($"name = {n}"))]);
if (!updates.IsEmpty)
{
    var upd = Sql.Bind($"UPDATE users {updates} WHERE id = {42}", "postgres");
}
```

## Rust

```rust
use ferrosql::errors::SqlglotError;
use ferrosql::transpile;

fn main() -> Result<(), SqlglotError> {
    let sql = transpile(
        "SELECT TOP 5 name FROM users",
        "tsql",
        "postgres",
        Default::default(),
        Default::default(),
    )?;
    assert_eq!(sql, ["SELECT name FROM users LIMIT 5"]);
    Ok(())
}
```

The `tokio` feature adds a pool that runs the work on tokio's blocking threads. More in the
[Rust examples](https://github.com/bmsuisse/ferrosql/blob/main/examples/README.md) and the [Rust page](https://bmsuisse.github.io/ferrosql/rust.html).

## TypeScript

All the logic is in Rust; the package only converts types. It is not published on npm yet, so build it
from a clone, with [Bun](https://bun.sh) 1.5 and Rust:

```sh
git clone https://github.com/bmsuisse/ferrosql
cd ferrosql/crates/ferrosql-node
bun install
bun run build
```

Saved as a file in `crates/ferrosql-node`, this runs with `bun`:

```ts
import { check, format, partialLineage, transpile } from './index.js'

console.log(transpile('SELECT TOP 5 name FROM users', { read: 'tsql', write: 'postgres' }))
// [ "SELECT name FROM users LIMIT 5" ]

console.log(format('select a from t', { dialect: 'duckdb' })[0])
// SELECT
//   a
// FROM t

console.log(partialLineage('SELECT SUM(total) AS s FROM orders')[0]?.sources)
// [ "orders.total" ]

console.log(check('SELECT nmae FROM users', { users: ['id', 'name'] })[0]?.suggestions)
// [ "name" ]
```

It offers less than the Python package: see the [TypeScript examples](https://github.com/bmsuisse/ferrosql/blob/main/examples/README.md#typescript)
and the [TypeScript page](https://github.com/bmsuisse/ferrosql/blob/main/crates/ferrosql-node/README.md).

## Lineage app

Point it at a folder of SQL files and it shows table and column lineage in the browser: the whole
codebase as one network, a searchable/sortable **Catalog** table (TanStack Table + Virtual), a
command palette (`Cmd/Ctrl+K`), and a column-level graph per table with the SQL beside it
(including inline **Check**, **Optimize** and **Transpile** to other dialects).

Pass `--dialect <name>` (default `databricks`) for DuckDB, Postgres, Snowflake, BigQuery, T-SQL, and
more. Every `summary` and `impact` response includes a machine-readable `coverage` signal
(`parse_errors`, `write_gaps`, `hook_files`, `ambiguous_names`, `notebook_gaps`,
`notebooks_not_read`, `notebooks_unresolved`, `complete`) so you know
exactly what the static folder scan covered. Notebooks (`.ipynb`) in the folder count as consumers of the
tables they read. Check `unresolved`, `used_by_unknown`, `coverage`, and consumers outside the folder
before dropping or renaming a column.

```sh
uvx ferrosql lineage path/to/sql
# from a checkout of this repository (needs Rust):
cargo run --release -p ferrosql-lineage -- examples/lineage/jaffle_shop
```

Open the URL it prints. It carries a token, without which the data is not served, and the server
listens on `127.0.0.1` only (port 7878, `--port N`). A web terminal with a coding agent is **off**
unless you start with `--terminal`. It runs with your permissions, so then treat the URL like a
password.

![the whole codebase as a network](https://raw.githubusercontent.com/bmsuisse/ferrosql/main/docs/lineage-sky.png)
![column lineage of one column](https://raw.githubusercontent.com/bmsuisse/ferrosql/main/docs/lineage.png)

### Use it from a coding agent

The repository includes a plugin with a read-only MCP server (`tables`, `lineage`, `trace`, `impact`,
`search`, `summary`, `sql`, `duplicates`, `check`, `optimize`, `reload`, `transpile`) and five skills
(`optimize-sql`, `impact-analysis`, `sql-audit`, `transpile-sql`, `setup-lineage-meta`). It needs [uv](https://docs.astral.sh/uv/). The server resolves the workspace
folder from MCP `roots/list` (and refreshes on `notifications/roots/list_changed`), falling back to
the working directory it is started in.

```bash
# Claude Code
claude plugin marketplace add https://github.com/bmsuisse/ferrosql.git && claude plugin install ferrosql@ferrosql

# Codex
codex plugin marketplace add https://github.com/bmsuisse/ferrosql.git && codex plugin add ferrosql@ferrosql

# Antigravity (agy)
git clone --depth 1 https://github.com/bmsuisse/ferrosql.git && agy plugin install ./ferrosql/plugin

# Any other MCP client: a stdio server (folder is optional when the client supports roots/list)
uvx ferrosql lineage mcp /path/to/sql
```

Then ask, for example: "Where does `marts.customers.customer_lifetime_value` come from?" or
"What breaks if I rename `staging.stg_orders.customer_id`?"

### What it does not see

What cannot be traced is marked `unresolved`, not guessed. But statements the parser keeps as raw
text, files it cannot parse, `.pre_run.sql` / `.post_run.sql` files and anything outside the folder's
SQL and notebooks (application code, reports) are not read. Check the source before you rename or drop
a column.

The [guide](https://github.com/bmsuisse/ferrosql/blob/main/book/src/lineage-app.md) covers table
metadata, how table names are derived and every option.

## C#

All the logic is in Rust; the package calls it over P/Invoke. It is not published on NuGet yet, so
build it from a clone, with Rust and the .NET 10 SDK (the library itself targets .NET 8 or later):

```sh
git clone https://github.com/bmsuisse/ferrosql
cd ferrosql
cargo build --release -p ferrosql-c
```

Saved as a file in the repository root, this runs with `dotnet run`:

```csharp
#:project dotnet/Bmsuisse.Ferrosql/Bmsuisse.Ferrosql.csproj
#:property PublishAot=false

using Bmsuisse.Ferrosql;

Console.WriteLine(Sql.Transpile("SELECT TOP 5 name FROM users", new() { Read = "tsql", Write = "postgres" })[0]);
// SELECT name FROM users LIMIT 5

Console.WriteLine(Sql.Format("select a from t", new() { Dialect = "duckdb" })[0]);
// SELECT
//   a
// FROM t

Console.WriteLine(string.Join(", ", Sql.PartialLineage("SELECT SUM(total) AS s FROM orders")[0].Sources));
// orders.total

var schema = new Dictionary<string, string[]?> { ["users"] = ["id", "name"] };
Console.WriteLine(string.Join(", ", Sql.Check("SELECT nmae FROM users", schema)[0].Suggestions));
// name
```

It offers less than the Python package: see the [C# examples](https://github.com/bmsuisse/ferrosql/blob/main/examples/README.md#c) and the
[.NET page](https://github.com/bmsuisse/ferrosql/blob/main/dotnet/README.md).

## Beyond sqlglot

Each has a page in the [user guide](https://bmsuisse.github.io/ferrosql/):
[SQL templating and composable clauses](https://bmsuisse.github.io/ferrosql/templating.html),
[check a query against a schema](https://bmsuisse.github.io/ferrosql/check.html),
[lineage that reports what it cannot resolve](https://bmsuisse.github.io/ferrosql/lineage.html),
[tables read and written](https://bmsuisse.github.io/ferrosql/facts.html),
[redaction and fingerprints](https://bmsuisse.github.io/ferrosql/redact.html),
[large scripts statement by statement](https://bmsuisse.github.io/ferrosql/statements.html),
[batches, async and cache](https://bmsuisse.github.io/ferrosql/batch.html).

## sqlglot parity

ferrosql ports sqlglot v30.41.0 (see [upstream.json](https://github.com/bmsuisse/ferrosql/blob/main/upstream.json)) with the same names: for most
Python code, change `sqlglot` in the imports to `ferrosql`. sqlglot's own tests run unchanged against it.
Some things are missing or differ: see
[known differences](https://github.com/bmsuisse/ferrosql/blob/main/docs/PORTING.md#known-differences-from-sqlglot) and
[deliberately different output](https://github.com/bmsuisse/ferrosql/blob/main/docs/fixes.md).

A package which imports `sqlglot` itself gets ferrosql after one call, made before anything imports sqlglot:

```python
import ferrosql

ferrosql.install_as_sqlglot()
```

All expression classes are there, but not all of sqlglot's other public names: most functions of its `parser`,
`optimizer.simplify` and `dialects.dialect` modules are missing. Packages which change its parser or use private
names, such as SQLMesh, do not work. [What works and what does not](https://bmsuisse.github.io/ferrosql/differences.html).

## Development

With [just](https://just.systems/), `just check` runs style checks and tests. See
[docs/ARCHITECTURE.md](https://github.com/bmsuisse/ferrosql/blob/main/docs/ARCHITECTURE.md) for the crates,
[CONTRIBUTING](https://bmsuisse.github.io/ferrosql/contributing.html) for tracking sqlglot and
[docs/RELEASING.md](https://github.com/bmsuisse/ferrosql/blob/main/docs/RELEASING.md) for releases.

## Credits and licence

ferrosql ports [sqlglot](https://github.com/tobymao/sqlglot) by Toby Mao and its contributors (MIT):
the design, the behaviour and the tests are theirs. Their licence text is in [NOTICE](https://github.com/bmsuisse/ferrosql/blob/main/NOTICE).

ferrosql is [MIT licensed](https://github.com/bmsuisse/ferrosql/blob/main/LICENSE).
