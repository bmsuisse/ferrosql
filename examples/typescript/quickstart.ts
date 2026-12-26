import assert from 'node:assert/strict'
import { check, transpile } from '../../crates/ferrosql-node/index.js'

const [sql] = transpile('SELECT TOP 5 name FROM users', { read: 'tsql', write: 'postgres' })
assert.equal(sql, 'SELECT name FROM users LIMIT 5')
console.log(sql)

const [problem] = check('SELECT nmae FROM users', { users: ['id', 'name'] })
assert.deepEqual(problem?.suggestions, ['name'])
console.log(problem?.message)
