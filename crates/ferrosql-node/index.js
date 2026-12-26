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
}
