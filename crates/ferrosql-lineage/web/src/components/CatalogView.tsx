import { useMemo, useRef, useState } from 'react';
import {
  columnFilteringFeature,
  createFilteredRowModel,
  createSortedRowModel,
  filterFn_includesString,
  globalFilteringFeature,
  rowSortingFeature,
  sortFn_alphanumeric,
  sortFn_basic,
  tableFeatures,
  useTable,
  type ColumnDef,
  type SortingState,
} from '@tanstack/react-table';
import { useVirtualizer } from '@tanstack/react-virtual';
import { layerClass, splitTableId } from '../lineage';
import { numericMetaKeys } from '../meta';
import type { TableSummary } from '../types';

const _features = tableFeatures({
  rowSortingFeature,
  columnFilteringFeature,
  globalFilteringFeature,
  filteredRowModel: createFilteredRowModel(),
  sortedRowModel: createSortedRowModel(),
  filterFns: { includesString: filterFn_includesString },
  sortFns: { alphanumeric: sortFn_alphanumeric, basic: sortFn_basic },
});

interface CatalogRow {
  id: string;
  schema: string;
  name: string;
  layer: string;
  columns: number;
  upstream: number;
  downstream: number;
  unresolved: number;
  error: string | null;
  meta: Record<string, number | undefined>;
}

type StatusMode = 'all' | 'unresolved' | 'errors';

interface CatalogViewProps {
  tables: TableSummary[];
  edges: [string, string][];
  loading: boolean;
  error: string | null;
  onOpenTable: (tableId: string) => void;
  onPrefetch?: (tableId: string, isSource: boolean) => void;
}

const ROW_HEIGHT = 36;

export function CatalogView({
  tables,
  edges,
  loading,
  error,
  onOpenTable,
  onPrefetch,
}: CatalogViewProps) {
  const [globalFilter, setGlobalFilter] = useState('');
  const [layerFilter, setLayerFilter] = useState<string>('all');
  const [statusFilter, setStatusFilter] = useState<StatusMode>('all');
  const [sorting, setSorting] = useState<SortingState>([{ id: 'downstream', desc: true }]);
  const scrollRef = useRef<HTMLDivElement | null>(null);

  const metaKeys = useMemo(
    () => numericMetaKeys(tables.map((t) => t.meta)).slice(0, 3),
    [tables],
  );

  const { inDeg, outDeg } = useMemo(() => {
    const incoming = new Map<string, number>();
    const outgoing = new Map<string, number>();
    for (const [from, to] of edges) {
      const f = from.toLowerCase();
      const t = to.toLowerCase();
      outgoing.set(f, (outgoing.get(f) ?? 0) + 1);
      incoming.set(t, (incoming.get(t) ?? 0) + 1);
    }
    return { inDeg: incoming, outDeg: outgoing };
  }, [edges]);

  const layers = useMemo(() => {
    const counts = new Map<string, number>();
    for (const t of tables) counts.set(t.layer, (counts.get(t.layer) ?? 0) + 1);
    return [...counts.entries()].sort((a, b) => b[1] - a[1]);
  }, [tables]);

  const kpis = useMemo(() => {
    let columns = 0;
    let unresolved = 0;
    let errors = 0;
    for (const t of tables) {
      columns += t.columns;
      unresolved += t.unresolved;
      if (t.error) errors += 1;
    }
    return { tables: tables.length, edges: edges.length, columns, unresolved, errors };
  }, [tables, edges]);

  const data = useMemo<CatalogRow[]>(() => {
    return tables
      .filter((t) => {
        if (layerFilter !== 'all' && t.layer !== layerFilter) return false;
        if (statusFilter === 'unresolved' && t.unresolved === 0) return false;
        if (statusFilter === 'errors' && !t.error) return false;
        return true;
      })
      .map((t) => {
        const { schema, name } = splitTableId(t.id);
        const key = t.id.toLowerCase();
        const meta: Record<string, number | undefined> = {};
        for (const k of metaKeys) {
          const v = t.meta?.[k];
          if (v && typeof v === 'object' && 'value' in v && typeof v.value === 'number') {
            meta[k] = v.value;
          }
        }
        return {
          id: t.id,
          schema,
          name,
          layer: t.layer,
          columns: t.columns,
          upstream: inDeg.get(key) ?? 0,
          downstream: outDeg.get(key) ?? 0,
          unresolved: t.unresolved,
          error: t.error,
          meta,
        };
      });
  }, [tables, layerFilter, statusFilter, inDeg, outDeg, metaKeys]);

  const columns = useMemo<ColumnDef<typeof _features, CatalogRow>[]>(() => {
    const base: ColumnDef<typeof _features, CatalogRow>[] = [
      {
        accessorKey: 'id',
        header: 'Table',
        cell: ({ row }) => (
          <span className="mono catalog-id">
            {row.original.schema && <span className="tbl-schema">{row.original.schema}.</span>}
            <span className="tbl-name">{row.original.name}</span>
          </span>
        ),
      },
      {
        accessorKey: 'layer',
        header: 'Layer',
        cell: ({ row }) => (
          <span className={`badge ${layerClass(row.original.layer)}`}>{row.original.layer}</span>
        ),
      },
      {
        accessorKey: 'columns',
        header: 'Cols',
        cell: ({ getValue }) => <span className="tabular">{String(getValue())}</span>,
      },
      {
        accessorKey: 'upstream',
        header: 'Up',
        cell: ({ getValue }) => <span className="tabular">{String(getValue())}</span>,
      },
      {
        accessorKey: 'downstream',
        header: 'Down',
        cell: ({ getValue }) => <span className="tabular">{String(getValue())}</span>,
      },
      {
        accessorKey: 'unresolved',
        header: 'Unresolved',
        cell: ({ row }) =>
          row.original.unresolved > 0 ? (
            <span className="pill-warn tabular">!{row.original.unresolved}</span>
          ) : (
            <span className="catalog-dim tabular">0</span>
          ),
      },
      {
        accessorKey: 'error',
        header: 'Status',
        cell: ({ row }) =>
          row.original.error ? (
            <span className="pill-err" title={row.original.error}>
              error
            </span>
          ) : (
            <span className="catalog-ok">ok</span>
          ),
      },
    ];
    for (const k of metaKeys) {
      base.push({
        id: `meta:${k}`,
        accessorFn: (row) => row.meta[k] ?? -1,
        header: k,
        cell: ({ row }) => {
          const val = row.original.meta[k];
          return (
            <span className="tabular">
              {val === undefined ? <span className="catalog-dim">—</span> : val.toLocaleString()}
            </span>
          );
        },
      });
    }
    return base;
  }, [metaKeys]);

  const table = useTable<typeof _features, CatalogRow>({
    features: _features,
    data,
    columns,
    state: { sorting, globalFilter },
    onSortingChange: setSorting,
    onGlobalFilterChange: setGlobalFilter,
    globalFilterFn: (row, _colId, filterValue) => {
      const q = String(filterValue ?? '').toLowerCase().trim();
      if (!q) return true;
      return (
        row.original.id.toLowerCase().includes(q) ||
        row.original.layer.toLowerCase().includes(q) ||
        (row.original.error?.toLowerCase().includes(q) ?? false)
      );
    },
  });

  const rows = table.getRowModel().rows;
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: 16,
  });

  const virtualRows = virtualizer.getVirtualItems();

  return (
    <section className="catalog-wrap" aria-label="Table catalog">
      <div className="catalog-kpis">
        <div className="catalog-kpi">
          <span className="catalog-kpi-val tabular">{kpis.tables.toLocaleString()}</span>
          <span className="catalog-kpi-lbl">Tables</span>
        </div>
        <div className="catalog-kpi">
          <span className="catalog-kpi-val tabular">{kpis.edges.toLocaleString()}</span>
          <span className="catalog-kpi-lbl">Edges</span>
        </div>
        <div className="catalog-kpi">
          <span className="catalog-kpi-val tabular">{kpis.columns.toLocaleString()}</span>
          <span className="catalog-kpi-lbl">Columns</span>
        </div>
        <div className="catalog-kpi">
          <span className={`catalog-kpi-val tabular${kpis.unresolved > 0 ? ' is-warn' : ''}`}>
            {kpis.unresolved.toLocaleString()}
          </span>
          <span className="catalog-kpi-lbl">Unresolved</span>
        </div>
        <div className="catalog-kpi">
          <span className={`catalog-kpi-val tabular${kpis.errors > 0 ? ' is-err' : ''}`}>
            {kpis.errors.toLocaleString()}
          </span>
          <span className="catalog-kpi-lbl">Errors</span>
        </div>
      </div>

      <div className="catalog-toolbar">
        <input
          type="search"
          className="search-input catalog-search"
          placeholder="Search catalog..."
          value={globalFilter}
          onChange={(e) => setGlobalFilter(e.target.value)}
          aria-label="Search catalog"
        />

        <div className="filter-pills" role="group" aria-label="Layer filter">
          <button
            type="button"
            className={`filter-pill${layerFilter === 'all' ? ' is-on' : ''}`}
            onClick={() => setLayerFilter('all')}
          >
            All ({tables.length})
          </button>
          {layers.map(([layer, count]) => (
            <button
              key={layer}
              type="button"
              className={`filter-pill${layerFilter === layer ? ' is-on' : ''}`}
              onClick={() => setLayerFilter((curr) => (curr === layer ? 'all' : layer))}
            >
              {layer} ({count})
            </button>
          ))}
        </div>

        <div className="filter-pills" role="group" aria-label="Status filter">
          <button
            type="button"
            className={`filter-pill is-warn${statusFilter === 'unresolved' ? ' is-on' : ''}`}
            onClick={() => setStatusFilter((s) => (s === 'unresolved' ? 'all' : 'unresolved'))}
          >
            Unresolved
          </button>
          <button
            type="button"
            className={`filter-pill is-err${statusFilter === 'errors' ? ' is-on' : ''}`}
            onClick={() => setStatusFilter((s) => (s === 'errors' ? 'all' : 'errors'))}
          >
            Errors
          </button>
        </div>
      </div>

      <div ref={scrollRef} className="catalog-scroll">
        {loading && <div className="pane-state">Loading catalog...</div>}
        {error && !loading && <div className="pane-state is-error">{error}</div>}
        {!loading && !error && (
          <table className="catalog-table">
            <thead>
              {table.getHeaderGroups().map((hg) => (
                <tr key={hg.id}>
                  {hg.headers.map((header) => {
                    const sorted = header.column.getIsSorted();
                    return (
                      <th key={header.id}>
                        <button
                          type="button"
                          className="catalog-sort"
                          onClick={header.column.getToggleSortingHandler()}
                        >
                          <table.FlexRender header={header} />
                          <span className="catalog-sort-ind" aria-hidden="true">
                            {sorted === 'asc' ? '↑' : sorted === 'desc' ? '↓' : ''}
                          </span>
                        </button>
                      </th>
                    );
                  })}
                </tr>
              ))}
            </thead>
            <tbody
              style={{
                height: virtualizer.getTotalSize(),
                position: 'relative',
                display: 'block',
              }}
            >
              {virtualRows.map((vRow) => {
                const row = rows[vRow.index];
                return (
                  <tr
                    key={row.id}
                    className="catalog-row"
                    style={{
                      position: 'absolute',
                      top: 0,
                      left: 0,
                      width: '100%',
                      height: `${vRow.size}px`,
                      transform: `translateY(${vRow.start}px)`,
                      display: 'table',
                      tableLayout: 'fixed',
                    }}
                    onClick={() => onOpenTable(row.original.id)}
                    onMouseEnter={() => onPrefetch?.(row.original.id, row.original.layer === 'source')}
                  >
                    {row.getAllCells().map((cell) => (
                      <td key={cell.id}>
                        <table.FlexRender cell={cell} />
                      </td>
                    ))}
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </div>
    </section>
  );
}
