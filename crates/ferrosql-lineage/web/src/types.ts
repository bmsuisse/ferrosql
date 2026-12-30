export type MetaKind = 'count' | 'bytes' | 'duration';

export type MetaValue = { value: number; unit: MetaKind } | boolean | string;

export type TableMeta = Record<string, MetaValue>;

export interface TableSummary {
  id: string;
  layer: string;
  columns: number;
  unresolved: number;
  error: string | null;
  meta?: TableMeta;
}

export interface ColumnSource {
  table: string;
  column: string;
}

export interface ColumnInfo {
  name: string;
  sources: ColumnSource[];
  unresolved: string[];
}

export interface NeighborhoodTable {
  id: string;
  layer: string;
  file: string | null;
  error: string | null;
  columns: ColumnInfo[];
  meta?: TableMeta;
}

export interface TableEdge {
  from: string;
  to: string;
}

export interface NeighborhoodResponse {
  tables: NeighborhoodTable[];
  edges: TableEdge[];
}

export interface SqlResponse {
  file: string | null;
  sql: string;
}

export interface GraphTable {
  id: string;
  layer: string;
  columns: number;
  unresolved?: number;
  error?: string | null;
  meta?: TableMeta;
}

export interface GraphResponse {
  tables: GraphTable[];
  edges: [string, string][];
  terminal: boolean;
}

export interface SelectedColumn {
  table: string;
  column: string;
}

export type HighlightRole = 'selected' | 'upstream' | 'downstream';

export type TransformKind =
  | 'copy'
  | 'rename'
  | 'calculation'
  | 'aggregation'
  | 'unresolved'
  | 'source';

export interface TraceColumnRef {
  table: string;
  column: string;
}

export interface TraceInnerStep {
  name: string;
  expression: string;
  kind: TransformKind;
  truncated?: boolean;
}

export interface TraceStep {
  table: string;
  column: string;
  file?: string;
  expression: string;
  kind: TransformKind;
  truncated?: boolean;
  depth: number;
  sources: TraceColumnRef[];
  inner_steps?: TraceInnerStep[];
  unresolved?: string[];
  clauses?: string[];
  branches?: TraceBranch[];
  counts_rows_of?: string[];
}

export interface TraceBranch {
  from: string[];
  expression: string;
  clauses?: string[];
}

export interface UsedBy {
  table: string;
  file: string;
  clause: string;
  expression: string;
  /** Of a notebook, whose `table` is empty. */
  cell?: number;
}

export interface UsedByUnknown {
  table: string;
  file: string;
  cell?: number;
  expression?: string;
  reason: string;
}

export interface TraceConsumer {
  table: string;
  column: string;
  file?: string;
  expression: string;
  kind: TransformKind;
  truncated?: boolean;
}

export interface TraceResponse {
  table: string;
  column: string;
  steps: TraceStep[];
  consumers: TraceConsumer[];
  used_by: UsedBy[];
  used_by_unknown?: UsedByUnknown[];
  truncated: boolean;
}

export interface SearchTableHit {
  id: string;
  layer: string;
  columns: number;
  unresolved: number;
  error?: string | null;
}

export interface SearchColumnHit {
  table: string;
  column: string;
  layer: string;
}

export interface SearchSqlHit {
  table: string;
  file: string;
  line: number;
  snippet: string;
}

export interface SearchResponse {
  query: string;
  tables: SearchTableHit[];
  columns: SearchColumnHit[];
  sql: SearchSqlHit[];
  total_tables: number;
  total_columns: number;
  total_sql: number;
  offset: number;
  next_offset?: number;
  truncated: boolean;
}

export interface ImpactTable {
  id: string;
  layer: string;
  depth: number;
  file?: string | null;
}

export interface ImpactColumn {
  table: string;
  column: string;
  depth: number;
}

export interface ImpactResponse {
  table: string;
  column?: string | null;
  affected_tables: ImpactTable[];
  affected_columns?: ImpactColumn[];
  total_tables: number;
  total_columns: number;
  total_used_by: number;
  total_used_by_unknown: number;
  offset: number;
  next_offset?: number;
  used_by?: UsedBy[];
  used_by_unknown?: UsedByUnknown[];
  truncated: boolean;
  coverage: { complete: boolean; notebooks_not_read: number; notebooks_unresolved: number };
}

export interface TranspileResponse {
  read: string;
  write: string;
  statements: string[];
}

export interface CheckDiagnostic {
  kind: string;
  is_error: boolean;
  start: number;
  end: number;
  snippet: string;
  message: string;
  suggestions?: string[];
}

export interface CheckResponse {
  ok: boolean;
  diagnostics: CheckDiagnostic[];
}

export interface OptimizeResponse {
  dialect: string;
  sql: string;
}

export interface ReloadResponse {
  files: number;
  tables: number;
  columns: number;
  unresolved: number;
  errors: number;
  seconds: number;
}
