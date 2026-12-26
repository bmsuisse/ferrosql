# ferrosql for Bun and Node

A SQL parser and transpiler, built in Rust and inspired by [sqlglot](https://github.com/tobymao/sqlglot).
Typed, and made for [Bun](https://bun.sh) first; Node 18 or later works too.

Not on npm yet. To build it from a clone, with Bun and Rust installed:

```sh
cd crates/ferrosql-node
bun install
bun run build     # makes ferrosql.<platform>.node
bun test
bun run demo.ts
```

## Use

```ts
// from a clone; installed from npm it is '@bmsuisse/ferrosql'
import { check, format, partialLineage, queryBlocks, queryFacts, transpile, transpileBatch } from './index.js'

transpile('SELECT TOP 5 name FROM users', { read: 'tsql', write: 'postgres' })
// ['SELECT name FROM users LIMIT 5']

format('select a from t', { dialect: 'duckdb' })
// ['SELECT\n  a\nFROM t']

partialLineage('SELECT * FROM orders', { schema: { orders: ['id', 'total'] } })
// [{ name: 'id', sources: ['orders.id'], unresolved: [], complete: true }, ...]

check('SELECT nmae FROM users', { users: ['id', 'name'] })
// [{ kind: 'unknown_column', start: 7, end: 11, message: "unknown column 'nmae'", suggestions: ['name'] }]

queryFacts('DELETE FROM t WHERE k IN (SELECT k FROM u)')[0]?.reads
// [{ name: 't' }, { name: 'u' }]

queryBlocks('SELECT a FROM t WHERE a = 1').blocks[0]?.where[0]?.sql
// 'a = ?'

// off the main thread, on all cores
await transpileBatch(['SELECT 1', 'SELECT ('], { write: 'duckdb' })
// [{ ok: true, sql: ['SELECT 1'] }, { ok: false, error: FerrosqlError }]
```

| Function | Gives |
|---|---|
| `transpile(sql, { read, write, pretty, identify, strict })` | one SQL string per statement |
| `format(sql, { dialect, pretty, identify, strict })` | the same within one dialect, pretty |
| `transpileBatch(sqls, { ...transpile, threads })` | a promise of `{ ok, sql }` or `{ ok, error }` each |
| `parse(sql, { dialect })` | each statement's tree as the JSON of sqlglot's `dump()` |
| `tokenize(sql, { dialect })` | tokens with positions |
| `check(sql, schema, { dialect, incomplete })` | problems of a query, with suggestions |
| `partialLineage(sql, { dialect, schema })` | the sources of each output column |
| `queryFacts(sql, { dialect, redact, knownFunctions })` | tables read and written, filters |
| `queryBlocks(sql, { dialect, redact, schema })` | a query taken apart, one block per `SELECT` |

- A schema is table name to column names, to `{ column: type }`, or to `null` if unknown.
- `start` and `end` of tokens and problems are string offsets: `sql.slice(start, end)`.
- Errors are a `FerrosqlError` with a `kind`; a parse error also has `line` and `col`.
- `queryFacts` and `queryBlocks` replace literals with `?` unless `redact: false`.
- The analysis functions refuse SQL beyond their size and work limits (1 MiB of text).
- The syntax tree can be read, not changed.

Platforms of the npm release: Linux x64 and arm64 (glibc 2.28 or later), macOS arm64 and x64,
Windows x64. Alpine (musl) is not built.
