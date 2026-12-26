// bun run demo.ts   (after `bun install && bun run build`)
import { check, format, partialLineage, transpile } from './index.js'

const sql = 'SELECT TOP 3 o.id, c.name FROM orders AS o JOIN customers AS c ON o.customer_id = c.id'
const schema = { orders: ['id', 'customer_id'], customers: ['id', 'name'] }

console.log('transpile tsql -> postgres:')
console.log(transpile(sql, { read: 'tsql', write: 'postgres' })[0])

console.log('\nformat:')
console.log(format(sql, { dialect: 'tsql' })[0])

console.log('\npartialLineage:')
for (const column of partialLineage(sql, { dialect: 'tsql', schema })) {
  console.log(`${column.name} <- ${column.sources.join(', ')}`)
}

console.log('\ncheck:')
for (const found of check('SELECT nmae FROM customers', schema)) {
  console.log(`${found.message} (at ${found.start}..${found.end}, did you mean ${found.suggestions.join(', ')}?)`)
}
