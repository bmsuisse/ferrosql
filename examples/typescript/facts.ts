import assert from 'node:assert/strict'
import { queryFacts } from '../../crates/ferrosql-node/index.js'

const [facts] = queryFacts('INSERT INTO archive SELECT * FROM orders WHERE year < 2020')
assert.ok(facts)
assert.deepEqual(
  [facts.reads.map((t) => t.name), facts.writes.map((t) => t.name)],
  [['orders'], ['archive']],
)
console.log('reads', facts.reads, 'writes', facts.writes)
// literals are redacted unless `redact: false`
console.log(facts.predicates.map((p) => p.sql))
