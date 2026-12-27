import type {
  CheckResponse,
  GraphResponse,
  ImpactResponse,
  NeighborhoodResponse,
  OptimizeResponse,
  ReloadResponse,
  SearchResponse,
  SqlResponse,
  TableSummary,
  TraceResponse,
  TranspileResponse,
} from './types';

function takeToken(): string | null {
  const key = 'ferrosql-lineage-token';
  const url = new URL(window.location.href);
  const fromUrl = url.searchParams.get('token');
  if (fromUrl === null) return window.sessionStorage.getItem(key);
  // out of the address bar and history; sessionStorage keeps reload working
  window.sessionStorage.setItem(key, fromUrl);
  url.searchParams.delete('token');
  window.history.replaceState(window.history.state, '', url);
  return fromUrl;
}

export const token = takeToken();

async function fetchJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    ...init,
    headers: {
      'x-ferrosql-token': token ?? '',
      ...init?.headers,
    },
  });
  if (!res.ok) {
    const body = await res.text().catch(() => '');
    let message = body;
    if (body) {
      try {
        const parsed = JSON.parse(body) as { error?: unknown };
        if (typeof parsed?.error === 'string' && parsed.error.length > 0) {
          message = parsed.error;
        }
      } catch {
        // keep raw body text
      }
    }
    throw new Error(message || `HTTP ${res.status}`);
  }
  return (await res.json()) as T;
}

export function fetchTables(signal?: AbortSignal): Promise<TableSummary[]> {
  return fetchJson<TableSummary[]>('/api/tables', { signal });
}

export function fetchGraph(signal?: AbortSignal): Promise<GraphResponse> {
  return fetchJson<GraphResponse>('/api/graph', { signal });
}

export function fetchNeighborhood(
  id: string,
  up: number,
  down: number,
  signal?: AbortSignal,
): Promise<NeighborhoodResponse> {
  const params = new URLSearchParams({
    id,
    up: String(up),
    down: String(down),
  });
  return fetchJson<NeighborhoodResponse>(`/api/neighborhood?${params.toString()}`, { signal });
}

export function fetchSql(id: string, signal?: AbortSignal): Promise<SqlResponse> {
  const params = new URLSearchParams({ id });
  return fetchJson<SqlResponse>(`/api/sql?${params.toString()}`, { signal });
}

export function fetchTrace(
  table: string,
  column: string,
  signal?: AbortSignal,
): Promise<TraceResponse> {
  const params = new URLSearchParams({ table, column });
  return fetchJson<TraceResponse>(`/api/trace?${params.toString()}`, { signal });
}

export function fetchSearch(
  query: string,
  limit = 20,
  signal?: AbortSignal,
): Promise<SearchResponse> {
  const params = new URLSearchParams({ q: query, limit: String(limit) });
  return fetchJson<SearchResponse>(`/api/search?${params.toString()}`, { signal });
}

export function fetchImpact(
  table: string,
  column?: string | null,
  depth = 16,
  signal?: AbortSignal,
): Promise<ImpactResponse> {
  const params = new URLSearchParams({ table, depth: String(depth) });
  if (column) params.set('column', column);
  return fetchJson<ImpactResponse>(`/api/impact?${params.toString()}`, { signal });
}

export function postTranspile(
  sql: string,
  write: string,
  read?: string,
  pretty = true,
  signal?: AbortSignal,
): Promise<TranspileResponse> {
  return fetchJson<TranspileResponse>('/api/transpile', {
    method: 'POST',
    signal,
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ sql, write, read, pretty }),
  });
}

export function postCheck(
  sql: string,
  read?: string,
  signal?: AbortSignal,
): Promise<CheckResponse> {
  return fetchJson<CheckResponse>('/api/check', {
    method: 'POST',
    signal,
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ sql, read }),
  });
}

export function postOptimize(
  sql: string,
  dialect = 'databricks',
  pretty = true,
  signal?: AbortSignal,
): Promise<OptimizeResponse> {
  return fetchJson<OptimizeResponse>('/api/optimize', {
    method: 'POST',
    signal,
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ sql, dialect, pretty }),
  });
}

export function postReload(signal?: AbortSignal): Promise<ReloadResponse> {
  return fetchJson<ReloadResponse>('/api/reload', {
    method: 'POST',
    signal,
  });
}
