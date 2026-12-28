// Runs under `bun test` and `node --test`.
import assert from 'node:assert/strict'
import { test } from 'node:test'

import {
  FerrosqlError,
  andAll,
  asc,
  bind,
  check,
  column,
  commaAll,
  desc,
  format,
  fragment,
  i,
  ident,
  l,
  literal,
  opt,
  orAll,
  orderBy,
  parse,
  partialLineage,
  queryBlocks,
  queryFacts,
  setAll,
  sql,
  table,
  tokenize,
  transpile,
  transpileBatch,
  whereAll,
  whereAny,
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

test('sql and bind tagged templates', () => {
  const hostile = "x' OR '1'='1"
  const cond = fragment`name = ${hostile} AND role = ${l('admin')}`
  const rendered = sql('postgres')`SELECT ${column('u.id')} FROM ${table('sales.users')} WHERE ${cond} AND id IN ${[1, 2]}`
  assert.equal(
    rendered,
    `SELECT "u"."id" FROM "sales"."users" WHERE (name = 'x'' OR ''1''=''1' AND role = 'admin') AND id IN (1, 2)`,
  )
  assert.equal(sql`SELECT ${ident('a')}, ${literal("'")}`, `SELECT "a", ''''`)

  const obj = { id: 99 }
  const bound = bind('postgres')`SELECT * FROM ${i('users')} WHERE ${cond} AND meta = ${obj} AND id IN ${[10, 20]}`
  assert.equal(
    bound.sql,
    `SELECT * FROM "users" WHERE (name = $1 AND role = 'admin') AND meta = $2 AND id IN ($3, $4)`,
  )
  assert.deepEqual(bound.params, [hostile, obj, 10, 20])
  assert.equal(bound.params[1], obj)

  assert.equal(bind('tsql')`SELECT ${1}, ${'a'}`.sql, 'SELECT @p1, @p2')
  assert.equal(bind('oracle')`SELECT ${1}, ${'a'}`.sql, 'SELECT :1, :2')
  assert.equal(bind('databricks')`SELECT ${1}, ${'a'}`.sql, 'SELECT ?, ?')
  assert.equal(bind({ dialect: 'postgres', paramStyle: '%s' })`SELECT ${1}, ${'a'}`.sql, 'SELECT %s, %s')

  assert.throws(() => sql('SELECT 1')('not a template' as unknown as TemplateStringsArray), TypeError)
  assert.throws(() => sql('postgres')`SELECT * FROM ${'users'}`, failure('value'))
  assert.throws(() => bind('postgres')`SELECT 1 WHERE 1 IN ${[]}`, failure('value'))
})

test('fragment combinators: whereAll, whereAny, andAll, orAll, setAll, orderBy, commaAll, opt, asc, desc', () => {
  // empty / all-elided
  const empty = whereAll([])
  assert.equal(empty.isEmpty(), true)
  assert.equal(whereAll([null, undefined, fragment`   `]).isEmpty(), true)
  assert.equal(sql('postgres')`SELECT * FROM t ${empty}`, 'SELECT * FROM t')
  assert.equal(sql('postgres')`SELECT * FROM t ${whereAny([])}`, 'SELECT * FROM t')
  assert.equal(sql('postgres')`SELECT * FROM t ${orderBy([])}`, 'SELECT * FROM t')
  assert.equal(fragment`a = ${1}`.isEmpty(), false)

  // single item (not wrapped in parens)
  const one = whereAll([null, fragment`status = ${'active'}`, undefined])
  assert.equal(one.isEmpty(), false)
  assert.equal(sql('postgres')`SELECT * FROM t ${one}`, `SELECT * FROM t WHERE status = 'active'`)

  // multiple items + opt
  const minAge: number | null = 18
  const maxAge: number | null = null
  const multi = whereAll([
    opt(minAge, (v) => fragment`age >= ${v}`),
    opt(maxAge, (v) => fragment`age <= ${v}`),
    fragment`active = ${true}`,
  ])
  assert.equal(
    sql('postgres')`SELECT * FROM t ${multi}`,
    `SELECT * FROM t WHERE (age >= 18) AND (active = TRUE)`,
  )

  // whereAny
  const any = whereAny([fragment`role = ${'admin'}`, fragment`role = ${'owner'}`])
  assert.equal(
    sql('postgres')`SELECT * FROM t ${any}`,
    `SELECT * FROM t WHERE (role = 'admin') OR (role = 'owner')`,
  )

  // nested andAll / orAll
  const nested = whereAll([
    orAll([fragment`a = ${1}`, fragment`b = ${2}`]),
    andAll([fragment`c = ${3}`, opt(null, (v) => fragment`d = ${v}`)]),
  ])
  assert.equal(
    sql('postgres')`SELECT * FROM t ${nested}`,
    `SELECT * FROM t WHERE ((a = 1) OR (b = 2)) AND (c = 3)`,
  )

  // setAll
  const sets = setAll([fragment`name = ${'alice'}`, opt(42, (v) => fragment`score = ${v}`)])
  assert.equal(
    sql('postgres')`UPDATE t ${sets} ${whereAll([fragment`id = ${7}`])}`,
    `UPDATE t SET name = 'alice', score = 42 WHERE id = 7`,
  )

  // orderBy + asc/desc including hostile column name
  const hostileCol = 'x"; DROP TABLE t; --'
  const ord = orderBy([asc('u.created_at'), desc(hostileCol)])
  assert.equal(
    sql('postgres')`SELECT * FROM t ${ord}`,
    `SELECT * FROM t ORDER BY "u"."created_at" ASC, "x""; DROP TABLE t; --" DESC`,
  )

  // commaAll
  const cols = commaAll([
    fragment`${column('id')}`,
    opt(null, () => fragment`${column('secret')}`),
    fragment`${l('v')} AS tag`,
  ])
  assert.equal(sql('postgres')`SELECT ${cols} FROM t`, `SELECT "id", 'v' AS tag FROM t`)

  // trailing -- line comment guard
  const commented = whereAll([fragment`a = ${1} -- keep`, fragment`b = ${2}`])
  assert.equal(
    sql('postgres')`SELECT * FROM t ${commented}`,
    `SELECT * FROM t WHERE (a = 1 /* keep */) AND (b = 2)`,
  )
  const singleComment = whereAll([fragment`a = ${1} -- trailing`])
  assert.equal(
    sql('postgres')`SELECT * FROM t ${singleComment} ${orderBy([asc('a')])}`,
    `SELECT * FROM t WHERE a = 1 /* trailing */ ORDER BY "a" ASC`,
  )

  // bind() parameter ordering across composed fragments (including inline specs & nested fragments)
  const inner = fragment`k = ${'v1'} AND tag = ${l('inline')}`
  const bound = bind('postgres')`UPDATE ${table('items')} ${setAll([
    fragment`name = ${'n0'}`,
    fragment`meta = ${inner}`,
  ])} ${whereAll([
    orAll([fragment`a = ${10}`, fragment`b = ${20}`]),
    fragment`c = ${30}`,
  ])}`
  assert.equal(
    bound.sql,
    `UPDATE "items" SET name = $1, meta = (k = $2 AND tag = 'inline') WHERE ((a = $3) OR (b = $4)) AND (c = $5)`,
  )
  assert.deepEqual(bound.params, ['n0', 'v1', 10, 20, 30])

  // bind() with orderBy keeps column names inline and does not shift params
  const boundOrder = bind('postgres')`SELECT * FROM t ${whereAll([
    fragment`a = ${'first'}`,
    fragment`b = ${'second'}`,
  ])} ${orderBy([asc('a'), desc(hostileCol)])}`
  assert.equal(
    boundOrder.sql,
    `SELECT * FROM t WHERE (a = $1) AND (b = $2) ORDER BY "a" ASC, "x""; DROP TABLE t; --" DESC`,
  )
  assert.deepEqual(boundOrder.params, ['first', 'second'])

  assert.throws(() => whereAll(['a = 1' as unknown as ReturnType<typeof fragment>]), TypeError)
})

test('shadowed condition relations and strictShadowing option', () => {
  const shadowedSql = 'SELECT 1 FROM pub.t t JOIN (SELECT pay AS t FROM hr.sal) c ON true WHERE t.k > 5'
  const cond = queryBlocks(shadowedSql, { dialect: 'databricks' }).blocks[0]!.where[0]!
  assert.equal(cond.complete, false)
  assert.deepEqual(cond.relations, [0, 1])

  const openJoin = 'SELECT t.k AS o FROM pub.t, hr.sal WHERE t.k > 5'
  const defaultCol = partialLineage(openJoin, { dialect: 'databricks' })[0]!
  assert.equal(defaultCol.complete, true)
  assert.deepEqual(defaultCol.sources, ['pub.t.k'])

  const strictCol = partialLineage(openJoin, { dialect: 'databricks', strictShadowing: true })[0]!
  assert.equal(strictCol.complete, false)
  assert.deepEqual(strictCol.sources, [])

  const strictCond = queryBlocks(openJoin, { dialect: 'databricks', strictShadowing: true }).blocks[0]!
    .where[0]!
  assert.equal(strictCond.complete, false)
  assert.deepEqual(strictCond.relations, [0, 1])
})
