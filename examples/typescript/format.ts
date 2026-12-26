import assert from 'node:assert/strict'
import { format } from '../../crates/ferrosql-node/index.js'

const [sql] = format('select id, total from orders where total > 10', { dialect: 'duckdb' })
assert.equal(sql, 'SELECT\n  id,\n  total\nFROM orders\nWHERE\n  total > 10')
console.log(sql)
