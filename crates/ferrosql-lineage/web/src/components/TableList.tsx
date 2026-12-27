import { useEffect, useMemo, useRef, useState } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { layerClass, splitTableId } from '../lineage';
import type { TableSummary } from '../types';

const ROW_HEIGHT = 32;
const OVERSCAN = 10;

type StatusFilter = 'all' | 'unresolved' | 'errors';

interface TableListProps {
  tables: TableSummary[];
  selectedId: string | null;
  loading: boolean;
  error: string | null;
  onSelect: (id: string) => void;
  onPrefetch?: (id: string, isSource: boolean) => void;
}

export function TableList({
  tables,
  selectedId,
  loading,
  error,
  onSelect,
  onPrefetch,
}: TableListProps) {
  const [query, setQuery] = useState('');
  const [status, setStatus] = useState<StatusFilter>('all');
  const listRef = useRef<HTMLDivElement | null>(null);

  const sorted = useMemo(() => {
    return [...tables]
      .sort((a, b) => a.id.localeCompare(b.id))
      .map((table) => {
        const { schema, name } = splitTableId(table.id);
        return {
          table,
          idLower: table.id.toLowerCase(),
          layerLower: table.layer.toLowerCase(),
          schema,
          name,
        };
      });
  }, [tables]);

  const counts = useMemo(() => {
    let unresolved = 0;
    let unresolvedTables = 0;
    let errorTables = 0;
    for (const t of tables) {
      unresolved += t.unresolved;
      if (t.unresolved > 0) unresolvedTables += 1;
      if (t.error) errorTables += 1;
    }
    return { unresolved, unresolvedTables, errorTables };
  }, [tables]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return sorted.filter((item) => {
      if (status === 'unresolved' && item.table.unresolved === 0) return false;
      if (status === 'errors' && !item.table.error) return false;
      if (!q) return true;
      return item.idLower.includes(q) || item.layerLower.includes(q);
    });
  }, [sorted, query, status]);

  const virtualizer = useVirtualizer({
    count: filtered.length,
    getScrollElement: () => listRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: OVERSCAN,
    paddingStart: 6,
    paddingEnd: 6,
  });

  useEffect(() => {
    if (!selectedId) return;
    const idx = filtered.findIndex((item) => item.table.id === selectedId);
    if (idx !== -1) {
      virtualizer.scrollToIndex(idx, { align: 'auto' });
    }
  }, [selectedId, filtered, virtualizer]);

  const items = virtualizer.getVirtualItems();

  return (
    <aside className="pane pane-left" aria-label="Tables">
      <div className="pane-head">
        <div className="pane-title-row">
          <h2 className="sub">Tables</h2>
          <span className="pane-count tabular">
            {filtered.length === tables.length
              ? tables.length
              : `${filtered.length} / ${tables.length}`}
          </span>
        </div>
        <div className="search-wrap">
          <input
            type="search"
            className="search-input"
            placeholder="Filter tables or layer..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            aria-label="Filter tables"
          />
        </div>
        {(counts.unresolvedTables > 0 || counts.errorTables > 0) && (
          <div className="filter-pills" role="group" aria-label="Status filter">
            <button
              type="button"
              className={`filter-pill${status === 'all' ? ' is-on' : ''}`}
              onClick={() => setStatus('all')}
            >
              All
            </button>
            {counts.unresolvedTables > 0 && (
              <button
                type="button"
                className={`filter-pill is-warn${status === 'unresolved' ? ' is-on' : ''}`}
                onClick={() => setStatus((s) => (s === 'unresolved' ? 'all' : 'unresolved'))}
                title={`${counts.unresolved} unresolved columns`}
              >
                ! {counts.unresolvedTables}
              </button>
            )}
            {counts.errorTables > 0 && (
              <button
                type="button"
                className={`filter-pill is-err${status === 'errors' ? ' is-on' : ''}`}
                onClick={() => setStatus((s) => (s === 'errors' ? 'all' : 'errors'))}
              >
                err {counts.errorTables}
              </button>
            )}
          </div>
        )}
      </div>

      <div
        ref={listRef}
        className="table-list"
        role="listbox"
        aria-label="Table list"
      >
        {loading && <div className="pane-state">Loading tables...</div>}
        {error && !loading && <div className="pane-state is-error">{error}</div>}
        {!loading && !error && filtered.length === 0 && (
          <div className="pane-state">No matching tables.</div>
        )}
        {!loading && !error && filtered.length > 0 && (
          <div
            style={{
              height: virtualizer.getTotalSize(),
              width: '100%',
              position: 'relative',
            }}
          >
            {items.map((vItem) => {
              const { table: t, schema, name } = filtered[vItem.index];
              const active = t.id === selectedId;
              return (
                <button
                  key={t.id}
                  type="button"
                  role="option"
                  aria-selected={active}
                  style={{
                    position: 'absolute',
                    top: 0,
                    left: 0,
                    width: '100%',
                    height: `${vItem.size}px`,
                    transform: `translateY(${vItem.start}px)`,
                  }}
                  className={`tbl-item${active ? ' is-active' : ''}${t.error ? ' has-error' : ''}`}
                  onClick={() => onSelect(t.id)}
                  onMouseEnter={() => onPrefetch?.(t.id, t.layer === 'source')}
                  title={t.error ? `${t.id}\nError: ${t.error}` : t.id}
                >
                  <div className="tbl-item-main">
                    <span className={`badge ${layerClass(t.layer)}`}>{t.layer}</span>
                    <span className="tbl-item-id mono">
                      {schema && <span className="tbl-schema">{schema}.</span>}
                      <span className="tbl-name">{name}</span>
                    </span>
                  </div>
                  <div className="tbl-item-meta tabular">
                    <span className="meta-cols" title={`${t.columns} columns`}>
                      {t.columns}
                    </span>
                    {t.unresolved > 0 && (
                      <span
                        className="pill-warn"
                        title={`${t.unresolved} unresolved column${t.unresolved === 1 ? '' : 's'}`}
                      >
                        !{t.unresolved}
                      </span>
                    )}
                    {t.error && (
                      <span className="pill-err" title={t.error}>
                        err
                      </span>
                    )}
                  </div>
                </button>
              );
            })}
          </div>
        )}
      </div>
    </aside>
  );
}
