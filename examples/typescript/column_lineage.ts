import assert from 'node:assert/strict'
import { partialLineage } from '../../crates/ferrosql-node/index.js'

const columns = partialLineage(
  'WITH c AS (SELECT amount + tax AS gross FROM orders) SELECT SUM(gross) AS total FROM c',
  { schema: { orders: ['amount', 'tax'] } },
)
assert.deepEqual([...(columns[0]?.sources ?? [])].sort(), ['orders.amount', 'orders.tax'])

for (const column of columns) {
  console.log(`${column.name} <- ${column.sources.join(', ')}`)
}
