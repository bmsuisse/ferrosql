// Hand-written over native.d.ts, which `bun run build` generates from src/lib.rs.
import type {
  DialectOptions,
  Diagnostic,
  FactsOptions,
  OutputColumn,
  QueryBlocks,
  StatementFacts,
  Token,
  TranspileOptions,
} from './native'

export type {
  BlockColumn,
  ColumnFacts,
  Conjunct,
  DialectOptions,
  Diagnostic,
  FactsOptions,
  Join,
  OutputColumn,
  Predicate,
  Projection,
  QueryBlock,
  QueryBlocks,
  ReadColumn,
  Relation,
  StatementFacts,
  TableName,
  Token,
  TranspileOptions,
} from './native'

export type ErrorKind = 'parse' | 'tokenize' | 'unsupported' | 'value' | 'other' | 'panic'

export interface ErrorDetail {
  description: string | null
  line: number | null
  col: number | null
  startContext: string | null
  highlight: string | null
  endContext: string | null
}

export class FerrosqlError extends Error {
  kind: ErrorKind
  /** 1-based, of the first error of a parse; `col` counts code points. */
  line?: number
  col?: number
  errors: ErrorDetail[]
}

/** One node of sqlglot's `Expression.dump()`: a flat list, the root first. */
export interface Payload {
  /** Index of the parent. */
  i?: number
  /** The argument of the parent this is. */
  k?: string
  /** Set if the argument is a list. */
  a?: boolean
  /** Class of an expression, such as `sqlglot.expressions.query.Select`. */
  c?: string
  /** Value of a leaf. */
  v?: unknown
  /** Data type. */
  t?: Payload[]
  /** Comments. */
  o?: string[]
  /** Metadata, such as the position of an identifier. */
  m?: Record<string, unknown>
}

/** Table name, possibly dotted, to its columns (or column to type), or `null` if not known. */
export type Schema = Record<string, string[] | Record<string, string> | null>

/** The syntax tree of every statement; `null` for an empty one. */
export function parse(sql: string, options?: DialectOptions): (Payload[] | null)[]
/** One SQL string per statement. */
export function transpile(sql: string, options?: TranspileOptions): string[]
/** `transpile` within one dialect, pretty by default. */
export function format(
  sql: string,
  options?: DialectOptions & Omit<TranspileOptions, 'read' | 'write'>,
): string[]
export function tokenize(sql: string, options?: DialectOptions): Token[]

export type BatchResult = { ok: true; sql: string[] } | { ok: false; error: FerrosqlError }

/** `transpile` of many scripts off the main thread. A bad script does not reject the batch. */
export function transpileBatch(
  sqls: string[],
  options?: TranspileOptions & { threads?: number },
): Promise<BatchResult[]>

/** Problems of a query against the schema. Tables in `incomplete` may have more columns. */
export function check(
  sql: string,
  schema: Schema,
  options?: DialectOptions & { incomplete?: string[] },
): Diagnostic[]

/** What each output column of one query comes from. */
export function partialLineage(
  sql: string,
  options?: DialectOptions & { schema?: Schema; strictShadowing?: boolean },
): OutputColumn[]

/** What each statement of a script reads and writes. */
export function queryFacts(sql: string, options?: FactsOptions): StatementFacts[]

/** One query taken apart, a block per `SELECT`. */
export function queryBlocks(
  sql: string,
  options?: Omit<FactsOptions, 'knownFunctions'> & { schema?: Schema; strictShadowing?: boolean },
): QueryBlocks

export interface TemplateOptions extends DialectOptions {
  pretty?: boolean
  identify?: boolean
}

export interface BindOptions extends TemplateOptions {
  paramStyle?: 'dollar' | '$1' | '$' | 'qmark' | '?' | 'atp' | '@p1' | '@p' | 'colon' | ':1' | 'pyformat' | '%s'
}

export interface BoundQuery {
  sql: string
  params: unknown[]
}

export type SqlLiteral = string | number | bigint | boolean | null | undefined | Date | Uint8Array

export interface SqlSlot {
  readonly [key: symbol]: true
}

export interface Fragment extends SqlSlot {
  isEmpty(): boolean
}

export function ident(name: string): SqlSlot
export { ident as i }
export function table(name: string): SqlSlot
export function column(name: string): SqlSlot
export function literal(value: SqlLiteral | SqlLiteral[]): SqlSlot
export { literal as l }

export function fragment(strings: TemplateStringsArray, ...values: unknown[]): Fragment

export function whereAll(parts: Iterable<Fragment | null | undefined>): Fragment
export function whereAny(parts: Iterable<Fragment | null | undefined>): Fragment
export function andAll(parts: Iterable<Fragment | null | undefined>): Fragment
export function orAll(parts: Iterable<Fragment | null | undefined>): Fragment
export function setAll(parts: Iterable<Fragment | null | undefined>): Fragment
export function orderBy(parts: Iterable<Fragment | null | undefined>): Fragment
export function commaAll(parts: Iterable<Fragment | null | undefined>): Fragment
export function opt<T, R>(value: T | null | undefined, fn: (value: T) => R): R | null
export function asc(column: string): Fragment
export function desc(column: string): Fragment

export function sql(strings: TemplateStringsArray, ...values: unknown[]): string
export function sql(
  options?: string | TemplateOptions,
): (strings: TemplateStringsArray, ...values: unknown[]) => string

export function bind(strings: TemplateStringsArray, ...values: unknown[]): BoundQuery
export function bind(
  options?: string | BindOptions,
): (strings: TemplateStringsArray, ...values: unknown[]) => BoundQuery
