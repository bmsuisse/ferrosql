'use strict'

const native = require('./native.js')

class FerrosqlError extends Error {
  constructor({ kind, message, line, col, errors }) {
    super(message)
    this.name = 'FerrosqlError'
    this.kind = kind
    this.line = line ?? undefined
    this.col = col ?? undefined
    this.errors = errors ?? []
  }
}

/** The addon throws JSON; anything else, such as a wrong argument type, is left as it is. */
function typed(error) {
  const reason = typeof error === 'string' ? error : error?.message
  if (typeof reason !== 'string' || !reason.startsWith('{')) return error
  return new FerrosqlError(JSON.parse(reason))
}

function run(fun) {
  try {
    return fun()
  } catch (error) {
    throw typed(error)
  }
}

function tables(schema, incomplete = []) {
  return Object.entries(schema).map(([name, columns]) => {
    // A string would read as its characters
    if (columns !== null && typeof columns !== 'object') {
      throw new TypeError(`the columns of ${name} must be an array, an object or null`)
    }
    return {
      name,
      columns: columns && (Array.isArray(columns) ? columns : Object.keys(columns)),
      incomplete: incomplete.includes(name),
    }
  })
}

const parse = (sql, options) => run(() => JSON.parse(native.parse(sql, options)))
const transpile = (sql, options) => run(() => native.transpile(sql, options))
const format = (sql, { dialect, ...options } = {}) =>
  transpile(sql, { pretty: true, ...options, read: dialect, write: dialect })
const tokenize = (sql, options) => run(() => native.tokenize(sql, options))

async function transpileBatch(sqls, { threads, ...options } = {}) {
  try {
    const found = await native.transpileBatch(sqls, options, threads)
    return found.map(({ sql, error }) =>
      error === undefined || error === null ? { ok: true, sql } : { ok: false, error: typed(error) },
    )
  } catch (error) {
    throw typed(error)
  }
}

const check = (sql, schema, { incomplete, ...options } = {}) =>
  run(() => native.check(sql, tables(schema, incomplete), options))
const partialLineage = (sql, { schema = {}, ...options } = {}) =>
  run(() => native.partialLineage(sql, tables(schema), options))
const queryFacts = (sql, options) => run(() => native.queryFacts(sql, options))
const queryBlocks = (sql, { schema = {}, ...options } = {}) =>
  run(() => native.queryBlocks(sql, tables(schema), options))

const SLOT_MARK = Symbol('ferrosql.slot')

function isTemplateStrings(value) {
  return Array.isArray(value) && Array.isArray(value.raw)
}

function wrapSlot(spec, value) {
  return { [SLOT_MARK]: true, spec, value }
}

const ident = (name) => wrapSlot('i', name)
const table = (name) => wrapSlot('table', name)
const column = (name) => wrapSlot('column', name)
const literal = (value) => wrapSlot('l', value)

function isSlot(value) {
  return Boolean(value && typeof value === 'object' && value[SLOT_MARK])
}

function isFragment(value) {
  return isSlot(value) && value.spec === 'fragment'
}

function normalizeFragmentData(data) {
  if ('texts' in data) return data
  const texts = Array.from(data.strings)
  const slots = []
  const values = []
  for (let idx = 0; idx < data.values.length; idx++) {
    const raw = data.values[idx]
    const name = `arg${idx}`
    if (isSlot(raw)) {
      if (raw.spec === 'fragment') {
        slots.push([name, 'q'])
        values.push(raw)
      } else {
        slots.push([name, raw.spec])
        values.push(raw.value)
      }
    } else {
      slots.push([name, ''])
      values.push(raw)
    }
  }
  return { texts, slots, values }
}

function makeFragment(value) {
  return {
    [SLOT_MARK]: true,
    spec: 'fragment',
    value,
    isEmpty() {
      const { texts, slots } = normalizeFragmentData(value)
      return slots.length === 0 && texts.every((t) => t.trim() === '')
    },
  }
}

function encodeValue(value, inList = false) {
  if (value === null || value === undefined) return { kind: 'null' }
  if (typeof value === 'boolean') return { kind: 'bool', value }
  if (typeof value === 'number') return { kind: 'number', value: String(value) }
  if (typeof value === 'bigint') return { kind: 'number', value: String(value) }
  if (typeof value === 'string') return { kind: 'str', value }
  if (value instanceof Uint8Array) return { kind: 'bytes', value: Array.from(value) }
  if (value instanceof Date) {
    if (Number.isNaN(value.getTime())) throw new TypeError('cannot write an invalid Date into SQL')
    const iso = value.toISOString().replace('T', ' ').replace(/Z$/, '')
    return { kind: 'datetime', value: iso }
  }
  if (isFragment(value)) {
    return { kind: 'fragment', value: encodeFragment(value.value, null) }
  }
  if (Array.isArray(value) && !inList) {
    return { kind: 'list', value: value.map((item) => encodeValue(item, true)) }
  }
  throw new TypeError(`cannot write a ${typeof value} into SQL`)
}

function encodeBindArg(raw, name, bound) {
  if (Array.isArray(raw)) {
    return {
      kind: 'list',
      value: raw.map((item) => {
        if (Array.isArray(item)) throw new TypeError(`{${name}}: a list cannot be nested`)
        const bindIdx = bound.length
        bound.push(item)
        return { kind: 'bind', value: bindIdx }
      }),
    }
  }
  const bindIdx = bound.length
  bound.push(raw)
  return { kind: 'bind', value: bindIdx }
}

function encodeFragment(data, bound) {
  const { texts, slots, values } = normalizeFragmentData(data)
  const args = []
  for (let idx = 0; idx < slots.length; idx++) {
    const [name, spec] = slots[idx]
    const val = values[idx]
    if (spec === 'q' || (spec === '' && isFragment(val))) {
      if (!isFragment(val)) throw new TypeError(`{${name}:q} requires a fragment`)
      args.push({ kind: 'fragment', value: encodeFragment(val.value, bound) })
    } else if (spec === '' && bound) {
      args.push(encodeBindArg(val, name, bound))
    } else {
      args.push(encodeValue(val))
    }
  }
  return { texts, slots, args }
}

function encodeTemplate(strings, values, bound) {
  if (!isTemplateStrings(strings)) {
    throw new TypeError('expected a tagged template literal: sql`...` or sql(dialect)`...`')
  }
  return encodeFragment({ strings, values }, bound)
}

function joinParts(parts, sep, prefix, wrap) {
  const encodedParts = []
  const allValues = []
  for (const part of parts) {
    if (part === null || part === undefined) continue
    if (!isFragment(part)) {
      throw new TypeError('expected a fragment created by fragment`...` or a combinator')
    }
    const { texts, slots, values } = normalizeFragmentData(part.value)
    const argIndices = values.map((v) => {
      const idx = allValues.length
      allValues.push(v)
      return idx
    })
    encodedParts.push({ texts, slots, argIndices })
  }
  const joined = run(() =>
    native.templateJoin(JSON.stringify({ parts: encodedParts, sep, prefix, wrap })),
  )
  return makeFragment({
    texts: joined.texts,
    slots: joined.slots,
    values: joined.argIndices.map((idx) => allValues[idx]),
  })
}

const andAll = (parts) => joinParts(parts, ' AND ', '', true)
const orAll = (parts) => joinParts(parts, ' OR ', '', true)
const whereAll = (parts) => joinParts(parts, ' AND ', 'WHERE ', true)
const whereAny = (parts) => joinParts(parts, ' OR ', 'WHERE ', true)
const setAll = (parts) => joinParts(parts, ', ', 'SET ', false)
const orderBy = (parts) => joinParts(parts, ', ', 'ORDER BY ', false)
const commaAll = (parts) => joinParts(parts, ', ', '', false)
const opt = (value, fn) => (value === null || value === undefined ? null : fn(value))
const asc = (col) => makeFragment({ texts: ['', ' ASC'], slots: [['col', 'column']], values: [col] })
const desc = (col) => makeFragment({ texts: ['', ' DESC'], slots: [['col', 'column']], values: [col] })

function normalizeTemplateOptions(options) {
  if (options === undefined || options === null) return {}
  if (typeof options === 'string') return { dialect: options }
  return options
}

function fragment(strings, ...values) {
  if (!isTemplateStrings(strings)) {
    throw new TypeError('fragment must be used as a tagged template literal: fragment`...`')
  }
  return makeFragment({ strings, values })
}

function makeRenderTag(options) {
  const opts = normalizeTemplateOptions(options)
  return (strings, ...values) => {
    const payload = { ...encodeTemplate(strings, values, null), ...opts }
    return run(() => native.templateRender(JSON.stringify(payload)))
  }
}

function sql(first, ...rest) {
  if (isTemplateStrings(first)) return makeRenderTag()(first, ...rest)
  if (first === undefined || typeof first === 'string' || (typeof first === 'object' && first !== null && !Array.isArray(first))) {
    return makeRenderTag(first)
  }
  throw new TypeError('expected a tagged template literal: sql`...` or sql(dialect)`...`')
}

function makeBindTag(options) {
  const opts = normalizeTemplateOptions(options)
  return (strings, ...values) => {
    const bound = []
    const payload = { ...encodeTemplate(strings, values, bound), ...opts }
    const result = run(() => native.templateBind(JSON.stringify(payload)))
    return { sql: result.sql, params: result.paramOrder.map((idx) => bound[idx]) }
  }
}

function bind(first, ...rest) {
  if (isTemplateStrings(first)) return makeBindTag()(first, ...rest)
  if (first === undefined || typeof first === 'string' || (typeof first === 'object' && first !== null && !Array.isArray(first))) {
    return makeBindTag(first)
  }
  throw new TypeError('expected a tagged template literal: bind`...` or bind(dialect)`...`')
}

module.exports = {
  FerrosqlError,
  parse,
  transpile,
  format,
  tokenize,
  transpileBatch,
  check,
  partialLineage,
  queryFacts,
  queryBlocks,
  sql,
  bind,
  fragment,
  whereAll,
  whereAny,
  andAll,
  orAll,
  setAll,
  orderBy,
  commaAll,
  opt,
  asc,
  desc,
  ident,
  i: ident,
  table,
  column,
  literal,
  l: literal,
}
