import assert from 'node:assert/strict'
import { FerrosqlError, transpile, transpileBatch } from '../../crates/ferrosql-node/index.js'

const sql = "SELECT DATE_TRUNC('month', ordered_at), IFNULL(amount, 0) FROM orders"
const [duckdb] = transpile(sql, { read: 'snowflake', write: 'duckdb' })
assert.equal(duckdb, "SELECT DATE_TRUNC('MONTH', ordered_at), COALESCE(amount, 0) FROM orders")
console.log(duckdb)

assert.throws(() => transpile('SELECT ('), (e) => e instanceof FerrosqlError && e.kind === 'parse')

// off the main thread, on all cores; a bad script does not reject the batch
const found = await transpileBatch(['SELECT 1', 'SELECT ('], { write: 'duckdb' })
assert.deepEqual(
  found.map((r) => r.ok),
  [true, false],
)
console.log(found.map((r) => (r.ok ? r.sql.join(';') : r.error.message.split('\n')[0])))
