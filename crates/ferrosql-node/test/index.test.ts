// Runs under `bun test` and `node --test`.
import assert from 'node:assert/strict'
import { test } from 'node:test'

import {
  FerrosqlError,
  check,
  format,
  parse,
  partialLineage,
  queryBlocks,
  queryFacts,
  tokenize,
  transpile,
  transpileBatch,
} from '../index.js'

/** A `FerrosqlError` of this kind. */
const failure = (kind: string) => (error: unknown) =>
  error instanceof FerrosqlError && error.kind === kind && error.message.length > 0

test('transpile and format', () => {
  assert.deepEqual(transpile('SELECT TOP 1 a FROM t', { read: 'tsql', write: 'postgres' }), [
    'SELECT a FROM t LIMIT 1',
  ])
  assert.deepEqual(transpile('SELECT a; SELECT b', { identify: true }), ['SELECT "a"', 'SELECT "b"'])
  assert.deepEqual(format('select a from t'), ['SELECT\n  a\nFROM t'])
})

test('parse gives the payloads of sqlglot', () => {
  const [tree, ...rest] = parse('SELECT a FROM t')
  assert.equal(rest.length, 0)
  assert.equal(tree?.[0]?.c, 'sqlglot.expressions.query.Select')
  assert.ok(tree?.some((node) => node.v === 'a'))
})

test('errors are typed and positioned', () => {
  assert.throws(
    () => parse('SELECT a\nFROM (t'),
    (error: unknown) => failure('parse')(error) && (error as FerrosqlError).line === 2,
  )
  assert.throws(() => transpile("SELECT '"), failure('tokenize'))
  assert.throws(() => transpile('SELECT 1', { read: 'nope' }), failure('value'))
  assert.throws(() => check('SELECT 1', { t: 'abc' as unknown as string[] }), TypeError)
  assert.throws(() => transpile(1 as unknown as string), Error)
})

test('positions are UTF-16 offsets', () => {
  const sql = "SELECT '🦀é', prise FROM items"
  const [found] = check(sql, { items: ['price'] })
  assert.equal(sql.slice(found!.start, found!.end), 'prise')
  assert.deepEqual(found!.suggestions, ['price'])
  for (const token of tokenize('SELECT `🦀`, b FROM t', { dialect: 'spark' })) {
    assert.ok('SELECT `🦀`, b FROM t'.slice(token.start, token.end).includes(token.text))
  }
})

test('partialLineage follows a CTE and a star', () => {
  const sql = 'WITH c AS (SELECT * FROM s.t) SELECT a AS x FROM c'
  const [column] = partialLineage(sql, { schema: { 's.t': { a: 'int' } } })
  assert.equal(column!.name, 'x')
  assert.deepEqual(column!.sources, ['s.t.a'])
  assert.equal(column!.complete, true)
})

test('queryFacts redacts, also its errors', () => {
  const sql = "DELETE FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.k = 'secret')"
  const [facts] = queryFacts(sql, { dialect: 'databricks' })
  assert.equal(facts!.kind, 'delete')
  assert.deepEqual(facts!.reads.map((t) => t.name), ['t', 'u'])
  assert.deepEqual(facts!.writes.map((t) => t.name), ['t'])
  assert.ok(!JSON.stringify(facts!.predicates).includes('secret'))
  assert.throws(
    () => queryFacts("SELECT ('secret'"),
    (error: unknown) => failure('other')(error) && !(error as Error).message.includes('secret'),
  )
})

test('queryBlocks', () => {
  const { blocks } = queryBlocks(
    'SELECT a.k, count(*) FROM a LEFT JOIN b ON a.k = b.k AND b.x > 0 GROUP BY 1',
    { dialect: 'duckdb' },
  )
  assert.equal(blocks[0]!.joins[0]!.kind, 'left')
  assert.equal(blocks[0]!.joins[0]!.on[1]!.sql, 'b.x > ?')
  assert.equal(blocks[0]!.projections[1]!.aggregate, true)
  assert.deepEqual(blocks[0]!.groupBy, ['a.k'])
})

test('the limits of the analysis functions apply', () => {
  const huge = `SELECT '${'x'.repeat(2 << 20)}'`
  assert.throws(() => partialLineage(huge), failure('other'))
  assert.equal(check(huge, {}).length, 1)
})

test('deep nesting is an answer or an error, never a crash', () => {
  const deep = `SELECT ${'('.repeat(20_000)}1${')'.repeat(20_000)}`
  for (const fun of [parse, transpile]) {
    try {
      fun(deep)
    } catch (error) {
      assert.ok(error instanceof FerrosqlError)
    }
  }
})

test('transpileBatch runs off the main thread', async () => {
  const sqls = Array.from({ length: 4000 }, (_, i) => `SELECT TOP ${i} a, b, c FROM t WHERE a > ${i}`)
  let ticks = 0
  const timer = setInterval(() => ticks++, 0)
  const pending = transpileBatch([...sqls, 'SELECT ('], { read: 'tsql', write: 'postgres', threads: 1 })
  const found = await pending
  clearInterval(timer)
  assert.equal(found.length, sqls.length + 1)
  assert.deepEqual(found[1], { ok: true, sql: ['SELECT a, b, c FROM t WHERE a > 1 LIMIT 1'] })
  const last = found.at(-1)!
  assert.ok(!last.ok && failure('parse')(last.error))
  assert.ok(ticks > 0, 'the event loop was blocked')

  // several at once
  const many = await Promise.all(Array.from({ length: 16 }, () => transpileBatch(['SELECT 1'])))
  assert.equal(many.length, 16)
  await assert.rejects(transpileBatch(['x'], { read: 'nope' }), failure('value'))
})
