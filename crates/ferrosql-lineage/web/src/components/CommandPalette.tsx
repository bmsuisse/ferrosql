import { useEffect, useMemo, useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { layerClass } from '../lineage';
import { searchQueryOptions } from '../queries';
import type { TableSummary } from '../types';

type Hit =
  | { kind: 'table'; key: string; id: string; layer: string; columns: number }
  | { kind: 'column'; key: string; table: string; column: string; layer: string }
  | { kind: 'sql'; key: string; table: string; file: string; line: number; snippet: string };

interface CommandPaletteProps {
  open: boolean;
  tables: TableSummary[];
  onClose: () => void;
  onOpenTable: (tableId: string) => void;
  onOpenColumn: (tableId: string, column: string) => void;
  onOpenSqlHit?: (tableId: string, line: number) => void;
  onPrefetch?: (tableId: string, isSource: boolean) => void;
}

export function CommandPalette({
  open,
  tables,
  onClose,
  onOpenTable,
  onOpenColumn,
  onOpenSqlHit,
  onPrefetch,
}: CommandPaletteProps) {
  const [raw, setRaw] = useState('');
  const [debounced, setDebounced] = useState('');
  const [activeIdx, setActiveIdx] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!open) {
      setRaw('');
      setDebounced('');
      setActiveIdx(0);
      return;
    }
    const timer = window.setTimeout(() => inputRef.current?.focus(), 0);
    return () => window.clearTimeout(timer);
  }, [open]);

  useEffect(() => {
    const timer = window.setTimeout(() => setDebounced(raw.trim()), 140);
    return () => window.clearTimeout(timer);
  }, [raw]);

  const { data: remote, isFetching } = useQuery({
    ...searchQueryOptions(debounced, 15),
    enabled: open && debounced.length >= 2,
  });

  const hits = useMemo<Hit[]>(() => {
    const q = raw.trim().toLowerCase();
    const out: Hit[] = [];
    const seenTables = new Set<string>();

    const localTables = q
      ? tables.filter(
          (t) =>
            t.id.toLowerCase().includes(q) || t.layer.toLowerCase().includes(q),
        )
      : [...tables].sort((a, b) => a.id.localeCompare(b.id));

    for (const t of localTables.slice(0, 12)) {
      seenTables.add(t.id);
      out.push({
        kind: 'table',
        key: `t:${t.id}`,
        id: t.id,
        layer: t.layer,
        columns: t.columns,
      });
    }

    if (remote && debounced.length >= 2) {
      for (const t of remote.tables) {
        if (seenTables.has(t.id)) continue;
        out.push({
          kind: 'table',
          key: `t:${t.id}`,
          id: t.id,
          layer: t.layer,
          columns: t.columns,
        });
      }
      for (const c of remote.columns) {
        out.push({
          kind: 'column',
          key: `c:${c.table}.${c.column}`,
          table: c.table,
          column: c.column,
          layer: c.layer,
        });
      }
      for (const s of remote.sql) {
        out.push({
          kind: 'sql',
          key: `s:${s.table}:${s.line}:${s.snippet.slice(0, 24)}`,
          table: s.table,
          file: s.file,
          line: s.line,
          snippet: s.snippet,
        });
      }
    }
    return out;
  }, [raw, tables, remote, debounced]);

  useEffect(() => {
    setActiveIdx(0);
  }, [hits.length, raw]);

  if (!open) return null;

  const selectHit = (hit: Hit) => {
    if (hit.kind === 'column') {
      onOpenColumn(hit.table, hit.column);
    } else if (hit.kind === 'table') {
      onOpenTable(hit.id);
    } else if (onOpenSqlHit) {
      onOpenSqlHit(hit.table, hit.line);
    } else {
      onOpenTable(hit.table);
    }
    onClose();
  };

  return (
    <div
      className="cmdk-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Search tables, columns, and SQL"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="cmdk-panel">
        <div className="cmdk-input-row">
          <input
            ref={inputRef}
            type="text"
            className="cmdk-input"
            placeholder="Search tables, columns, or SQL..."
            value={raw}
            onChange={(e) => setRaw(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.preventDefault();
                onClose();
              } else if (e.key === 'ArrowDown') {
                e.preventDefault();
                setActiveIdx((i) => Math.min(hits.length - 1, i + 1));
              } else if (e.key === 'ArrowUp') {
                e.preventDefault();
                setActiveIdx((i) => Math.max(0, i - 1));
              } else if (e.key === 'Enter' && hits[activeIdx]) {
                e.preventDefault();
                selectHit(hits[activeIdx]);
              }
            }}
          />
          {isFetching && <span className="cmdk-status mono">searching...</span>}
          <kbd className="cmdk-kbd">Esc</kbd>
        </div>

        <div className="cmdk-list" role="listbox">
          {hits.length === 0 ? (
            <div className="pane-state">
              {debounced.length >= 2 && isFetching ? 'Searching...' : 'No matches found.'}
            </div>
          ) : (
            hits.map((hit, idx) => {
              const active = idx === activeIdx;
              const targetTable = hit.kind === 'table' ? hit.id : hit.table;
              const isSource = hit.kind === 'table' ? hit.layer === 'source' : false;
              return (
                <button
                  key={hit.key}
                  type="button"
                  role="option"
                  aria-selected={active}
                  className={`cmdk-item${active ? ' is-active' : ''}`}
                  onMouseEnter={() => {
                    setActiveIdx(idx);
                    onPrefetch?.(targetTable, isSource);
                  }}
                  onClick={() => selectHit(hit)}
                >
                  <span className="cmdk-kind mono">{hit.kind}</span>
                  {hit.kind === 'table' && (
                    <>
                      <span className={`badge ${layerClass(hit.layer)}`}>{hit.layer}</span>
                      <span className="cmdk-title mono">{hit.id}</span>
                      <span className="cmdk-meta tabular">{hit.columns} cols</span>
                    </>
                  )}
                  {hit.kind === 'column' && (
                    <>
                      <span className={`badge ${layerClass(hit.layer)}`}>{hit.layer}</span>
                      <span className="cmdk-title mono">
                        {hit.table}.<strong>{hit.column}</strong>
                      </span>
                    </>
                  )}
                  {hit.kind === 'sql' && (
                    <>
                      <span className="cmdk-title mono">{hit.snippet}</span>
                      <span className="cmdk-meta mono">
                        {hit.file}:{hit.line}
                      </span>
                    </>
                  )}
                </button>
              );
            })
          )}
        </div>

        <div className="cmdk-foot">
          <span>↑↓ navigate</span>
          <span>↵ open</span>
          <span>Esc close</span>
        </div>
      </div>
    </div>
  );
}
