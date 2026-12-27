import { queryOptions, type QueryClient } from '@tanstack/react-query';
import {
  fetchGraph,
  fetchImpact,
  fetchNeighborhood,
  fetchSearch,
  fetchSql,
  fetchTrace,
  postCheck,
  postOptimize,
  postTranspile,
} from './api';

export const graphQueryOptions = () =>
  queryOptions({
    queryKey: ['graph'] as const,
    queryFn: ({ signal }) => fetchGraph(signal),
    staleTime: Infinity,
  });

export const neighborhoodQueryOptions = (id: string, up: number, down: number) =>
  queryOptions({
    queryKey: ['neighborhood', id, up, down] as const,
    queryFn: ({ signal }) => fetchNeighborhood(id, up, down, signal),
    staleTime: Infinity,
  });

export const sqlQueryOptions = (id: string) =>
  queryOptions({
    queryKey: ['sql', id] as const,
    queryFn: ({ signal }) => fetchSql(id, signal),
    staleTime: Infinity,
  });

export const traceQueryOptions = (table: string, column: string) =>
  queryOptions({
    queryKey: ['trace', table, column] as const,
    queryFn: ({ signal }) => fetchTrace(table, column, signal),
    staleTime: Infinity,
  });

export const impactQueryOptions = (table: string, column?: string | null, depth = 16) =>
  queryOptions({
    queryKey: ['impact', table, column ?? '', depth] as const,
    queryFn: ({ signal }) => fetchImpact(table, column, depth, signal),
    staleTime: Infinity,
  });

export const searchQueryOptions = (query: string, limit = 15) =>
  queryOptions({
    queryKey: ['search', query, limit] as const,
    queryFn: ({ signal }) => fetchSearch(query, limit, signal),
    staleTime: 60_000,
  });

export const transpileQueryOptions = (sql: string, write: string, read = 'databricks', pretty = true) =>
  queryOptions({
    queryKey: ['transpile', read, write, pretty, sql] as const,
    queryFn: ({ signal }) => postTranspile(sql, write, read, pretty, signal),
    staleTime: Infinity,
  });

export const checkQueryOptions = (sql: string, read = 'databricks') =>
  queryOptions({
    queryKey: ['check', read, sql] as const,
    queryFn: ({ signal }) => postCheck(sql, read, signal),
    staleTime: Infinity,
  });

export const optimizeQueryOptions = (sql: string, dialect = 'databricks', pretty = true) =>
  queryOptions({
    queryKey: ['optimize', dialect, pretty, sql] as const,
    queryFn: ({ signal }) => postOptimize(sql, dialect, pretty, signal),
    staleTime: Infinity,
  });

export function prefetchTable(
  queryClient: QueryClient,
  tableId: string,
  up: number,
  down: number,
  isSource: boolean,
) {
  void queryClient.prefetchQuery(neighborhoodQueryOptions(tableId, up, down));
  if (!isSource) {
    void queryClient.prefetchQuery(sqlQueryOptions(tableId));
  }
}
