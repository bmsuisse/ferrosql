import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { keepPreviousData, useQuery, useQueryClient } from '@tanstack/react-query';
import { postReload } from './api';
import { CatalogView } from './components/CatalogView';
import { CommandPalette } from './components/CommandPalette';
import { ImpactPanel } from './components/ImpactPanel';
import { LineageGraph } from './components/LineageGraph';
import { SkyView } from './components/SkyView';
import { SqlPanel } from './components/SqlPanel';
import { TableList } from './components/TableList';
import { TerminalPanel, type TerminalPrompt } from './components/TerminalPanel';
import { TracePanel } from './components/TracePanel';
import { findColumn, layerClass } from './lineage';
import { numericMetaKeys } from './meta';
import {
  graphQueryOptions,
  neighborhoodQueryOptions,
  prefetchTable,
  sqlQueryOptions,
  traceQueryOptions,
} from './queries';
import type { SkyNodeInput } from './sky';
import type { SelectedColumn, TableSummary } from './types';

type ViewMode = 'sky' | 'lineage' | 'catalog';

const MIN_DEPTH = 0;
const MAX_DEPTH = 8;

function readInitialParams(): {
  table: string | null;
  colTable: string | null;
  column: string | null;
  sizeBy: string;
} {
  const params = new URLSearchParams(window.location.search);
  const table = params.get('table');
  const colTable = params.get('colTable');
  const column = params.get('column');
  const sizeBy = params.get('sizeBy');
  const validTable = table && table.length > 0 ? table : null;
  const validCol = validTable && column && column.length > 0 ? column : null;
  return {
    table: validTable,
    colTable: validCol && colTable && colTable.length > 0 ? colTable : validTable,
    column: validCol,
    sizeBy: sizeBy && sizeBy.length > 0 ? sizeBy : 'connections',
  };
}

function writeUrlParams(table: string | null, selected: SelectedColumn | null, sizeBy: string) {
  const params = new URLSearchParams(window.location.search);
  if (table) params.set('table', table);
  else params.delete('table');
  if (table && selected) {
    params.set('column', selected.column);
    if (selected.table !== table) params.set('colTable', selected.table);
    else params.delete('colTable');
  } else {
    params.delete('column');
    params.delete('colTable');
  }
  if (sizeBy && sizeBy !== 'connections') params.set('sizeBy', sizeBy);
  else params.delete('sizeBy');
  const qs = params.toString();
  const next = `${window.location.pathname}${qs ? `?${qs}` : ''}${window.location.hash}`;
  window.history.replaceState(null, '', next);
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable) {
    return true;
  }
  return target.closest('.xterm') !== null;
}

function DepthStepper({
  label,
  value,
  onChange,
}: {
  label: string;
  value: number;
  onChange: (next: number) => void;
}) {
  return (
    <div className="stepper" role="group" aria-label={`${label} depth`}>
      <span className="stepper-label">{label}</span>
      <button
        type="button"
        className="stepper-btn"
        disabled={value <= MIN_DEPTH}
        onClick={() => onChange(Math.max(MIN_DEPTH, value - 1))}
        aria-label={`Decrease ${label} depth`}
      >
        −
      </button>
      <span className="stepper-val tabular">{value}</span>
      <button
        type="button"
        className="stepper-btn"
        disabled={value >= MAX_DEPTH}
        onClick={() => onChange(Math.min(MAX_DEPTH, value + 1))}
        aria-label={`Increase ${label} depth`}
      >
        +
      </button>
    </div>
  );
}

function BrandMark() {
  return (
    <svg
      className="brand-sym"
      viewBox="0 0 20 20"
      width="20"
      height="20"
      fill="none"
      aria-hidden="true"
    >
      <path
        d="M4 14.5L9.5 6.5L16 10.5M9.5 6.5L13.5 15"
        stroke="currentColor"
        strokeOpacity="0.48"
        strokeWidth="1.2"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <circle cx="4" cy="14.5" r="1.7" fill="var(--ink-2)" />
      <circle cx="9.5" cy="6.5" r="2.2" fill="var(--ok)" />
      <circle cx="16" cy="10.5" r="1.8" fill="var(--info-text)" />
      <circle cx="13.5" cy="15" r="1.4" fill="var(--ink-3)" />
    </svg>
  );
}

export function App() {
  const queryClient = useQueryClient();
  const initial = useMemo(() => readInitialParams(), []);
  const [view, setView] = useState<ViewMode>(initial.table ? 'lineage' : 'sky');
  const [sizeBy, setSizeBy] = useState<string>(initial.sizeBy);
  const [skySearch, setSkySearch] = useState('');
  const [skyMatchCount, setSkyMatchCount] = useState<number | null>(null);
  const [paletteOpen, setPaletteOpen] = useState(false);

  const [selectedTableId, setSelectedTableId] = useState<string | null>(initial.table);
  const [selectedColumn, setSelectedColumn] = useState<SelectedColumn | null>(
    initial.colTable && initial.column
      ? { table: initial.colTable, column: initial.column }
      : null,
  );
  const [up, setUp] = useState(2);
  const [down, setDown] = useState(1);
  const [sqlOpen, setSqlOpen] = useState(true);
  const [rightTab, setRightTab] = useState<'sql' | 'impact'>('sql');
  const [sqlHighlightLine, setSqlHighlightLine] = useState<number | null>(null);
  const [navHistory, setNavHistory] = useState<string[]>(initial.table ? [initial.table] : []);
  const [navIdx, setNavIdx] = useState<number>(initial.table ? 0 : -1);
  const [reloading, setReloading] = useState(false);
  const [reloadMsg, setReloadMsg] = useState<string | null>(null);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const reloadTimerRef = useRef<number | null>(null);
  const [termMounted, setTermMounted] = useState(false);
  const [termOpen, setTermOpen] = useState(false);
  const [termPrompt, setTermPrompt] = useState<TerminalPrompt | null>(null);

  // Single cached graph fetch powers tables list, sky view, catalog view, and connection counts.
  const graphQuery = useQuery(graphQueryOptions());
  const fullGraph = graphQuery.data ?? null;
  const tablesLoading = graphQuery.isLoading;
  const tablesError = graphQuery.isError
    ? graphQuery.error instanceof Error
      ? graphQuery.error.message
      : 'Failed to load graph'
    : null;

  const tables = useMemo<TableSummary[]>(() => {
    if (!fullGraph) return [];
    return fullGraph.tables.map((gt) => ({
      id: gt.id,
      layer: gt.layer,
      columns: gt.columns,
      unresolved: gt.unresolved ?? 0,
      error: gt.error ?? null,
      meta: gt.meta,
    }));
  }, [fullGraph]);

  useEffect(() => {
    if (tables.length === 0) return;
    setSelectedTableId((curr) => {
      if (curr) return curr;
      const preferred = tables.find((t) => t.layer !== 'source') ?? tables[0];
      return preferred ? preferred.id : null;
    });
  }, [tables]);

  useEffect(() => {
    writeUrlParams(selectedTableId, selectedColumn, sizeBy);
  }, [selectedTableId, selectedColumn, sizeBy]);

  const neighborhoodQuery = useQuery({
    ...neighborhoodQueryOptions(selectedTableId ?? '', up, down),
    enabled: view === 'lineage' && Boolean(selectedTableId),
    placeholderData: keepPreviousData,
  });

  const neighborhood = neighborhoodQuery.data ?? null;
  const graphLoading = neighborhoodQuery.isLoading;
  const graphError = neighborhoodQuery.isError
    ? neighborhoodQuery.error instanceof Error
      ? neighborhoodQuery.error.message
      : 'Failed to load neighborhood'
    : null;

  useEffect(() => {
    if (!neighborhood || neighborhoodQuery.isPlaceholderData) return;
    setSelectedColumn((curr) => (curr && !findColumn(neighborhood, curr) ? null : curr));
  }, [neighborhood, neighborhoodQuery.isPlaceholderData]);

  const skyNodes = useMemo<SkyNodeInput[]>(
    () =>
      tables.map((t) => ({
        id: t.id,
        layer: t.layer,
        columns: t.columns,
        unresolved: t.unresolved,
        error: t.error,
        meta: t.meta,
      })),
    [tables],
  );

  const skyEdges = useMemo<[string, string][]>(
    () => (fullGraph ? fullGraph.edges : []),
    [fullGraph],
  );

  const sizeOptions = useMemo(
    () => ['connections', 'columns', ...numericMetaKeys(skyNodes.map((n) => n.meta))],
    [skyNodes],
  );

  const effectiveSizeBy = sizeOptions.includes(sizeBy) ? sizeBy : 'connections';

  const connectionCounts = useMemo(() => {
    const map = new Map<string, number>();
    for (const [from, to] of skyEdges) {
      const f = from.toLowerCase();
      const t = to.toLowerCase();
      map.set(f, (map.get(f) ?? 0) + 1);
      map.set(t, (map.get(t) ?? 0) + 1);
    }
    return map;
  }, [skyEdges]);

  const selectedSummary = useMemo(
    () => tables.find((t) => t.id === selectedTableId) ?? null,
    [tables, selectedTableId],
  );

  const focusNode = useMemo(
    () => neighborhood?.tables.find((t) => t.id === selectedTableId) ?? null,
    [neighborhood, selectedTableId],
  );

  const activeLayer = focusNode?.layer ?? selectedSummary?.layer ?? null;
  const activeError = focusNode?.error ?? selectedSummary?.error ?? null;
  const isSource = selectedSummary?.layer === 'source' || focusNode?.file === null;

  const sqlQuery = useQuery({
    ...sqlQueryOptions(selectedTableId ?? ''),
    enabled: view === 'lineage' && sqlOpen && rightTab === 'sql' && Boolean(selectedTableId) && !isSource,
  });

  const sqlData = isSource
    ? { file: null, sql: '' }
    : (sqlQuery.data ?? null);
  const sqlLoading = !isSource && sqlQuery.isLoading;
  const sqlError = sqlQuery.isError
    ? sqlQuery.error instanceof Error
      ? sqlQuery.error.message
      : 'Failed to load SQL'
    : null;
  const activeFile = focusNode?.file ?? sqlData?.file ?? null;

  const traceQuery = useQuery({
    ...traceQueryOptions(selectedColumn?.table ?? '', selectedColumn?.column ?? ''),
    enabled: view === 'lineage' && Boolean(selectedColumn),
  });

  const traceData = selectedColumn ? (traceQuery.data ?? null) : null;
  const traceLoading = Boolean(selectedColumn) && traceQuery.isLoading;
  const traceError = traceQuery.isError
    ? traceQuery.error instanceof Error
      ? traceQuery.error.message
      : 'Failed to trace column'
    : null;

  const pushHistory = useCallback((tableId: string) => {
    setNavHistory((prev) => {
      const head = prev.slice(0, navIdx + 1);
      if (head[head.length - 1] === tableId) return prev;
      const next = [...head, tableId];
      if (next.length > 50) next.shift();
      setNavIdx(next.length - 1);
      return next;
    });
  }, [navIdx]);

  const handleSelectTable = useCallback((tableId: string) => {
    setSelectedTableId(tableId);
    setSelectedColumn(null);
    setSqlHighlightLine(null);
    pushHistory(tableId);
  }, [pushHistory]);

  const handleOpenTable = useCallback((tableId: string) => {
    setSelectedTableId(tableId);
    setSelectedColumn(null);
    setSqlHighlightLine(null);
    pushHistory(tableId);
    setView('lineage');
  }, [pushHistory]);

  const handleOpenColumn = useCallback((tableId: string, column: string) => {
    setSelectedTableId(tableId);
    setSelectedColumn({ table: tableId, column });
    setSqlHighlightLine(null);
    pushHistory(tableId);
    setView('lineage');
  }, [pushHistory]);

  const handleOpenSqlHit = useCallback((tableId: string, line: number) => {
    setSelectedTableId(tableId);
    setSelectedColumn(null);
    setRightTab('sql');
    setSqlOpen(true);
    setSqlHighlightLine(line);
    pushHistory(tableId);
    setView('lineage');
  }, [pushHistory]);

  const handleNavBack = useCallback(() => {
    if (navIdx <= 0) return;
    const nextIdx = navIdx - 1;
    const target = navHistory[nextIdx];
    if (!target) return;
    setNavIdx(nextIdx);
    setSelectedTableId(target);
    setSelectedColumn(null);
    setSqlHighlightLine(null);
    setView('lineage');
  }, [navIdx, navHistory]);

  const handleNavForward = useCallback(() => {
    if (navIdx >= navHistory.length - 1) return;
    const nextIdx = navIdx + 1;
    const target = navHistory[nextIdx];
    if (!target) return;
    setNavIdx(nextIdx);
    setSelectedTableId(target);
    setSelectedColumn(null);
    setSqlHighlightLine(null);
    setView('lineage');
  }, [navIdx, navHistory]);

  const handleReload = useCallback(async () => {
    if (reloading) return;
    setReloading(true);
    try {
      const res = await postReload();
      await queryClient.invalidateQueries();
      setReloadMsg(`Rescanned ${res.tables} tables in ${res.seconds.toFixed(2)}s`);
    } catch (err) {
      setReloadMsg(err instanceof Error ? `Rescan failed: ${err.message}` : 'Rescan failed');
    } finally {
      setReloading(false);
      if (reloadTimerRef.current !== null) window.clearTimeout(reloadTimerRef.current);
      reloadTimerRef.current = window.setTimeout(() => setReloadMsg(null), 3000);
    }
  }, [reloading, queryClient]);

  useEffect(() => {
    return () => {
      if (reloadTimerRef.current !== null) window.clearTimeout(reloadTimerRef.current);
    };
  }, []);

  const handleExpandDown = useCallback((maxDepth: number) => {
    setDown((curr) => Math.max(curr, Math.min(MAX_DEPTH, maxDepth)));
  }, []);

  const handleOpenLineage = useCallback(() => {
    setSelectedTableId((curr) => {
      if (curr) return curr;
      const preferred = tables.find((t) => t.layer !== 'source') ?? tables[0];
      return preferred ? preferred.id : null;
    });
    setView('lineage');
  }, [tables]);

  const handlePrefetch = useCallback(
    (tableId: string, tableIsSource: boolean) => {
      prefetchTable(queryClient, tableId, up, down, tableIsSource);
    },
    [queryClient, up, down],
  );

  const handleSelectColumn = useCallback((tableId: string, column: string) => {
    setSelectedColumn((curr) =>
      curr &&
      curr.table.toLowerCase() === tableId.toLowerCase() &&
      curr.column.toLowerCase() === column.toLowerCase()
        ? null
        : { table: tableId, column },
    );
  }, []);

  const handleClearColumn = useCallback(() => {
    setSelectedColumn(null);
  }, []);

  const handleToggleTerminal = useCallback(() => {
    setTermMounted(true);
    setTermOpen((o) => !o);
  }, []);

  const handleAskAboutThis = useCallback(() => {
    const target = selectedColumn
      ? `${selectedColumn.table}.${selectedColumn.column}`
      : selectedTableId;
    if (!target) return;
    setTermMounted(true);
    setTermOpen(true);
    setTermPrompt((prev) => ({ text: target, seq: (prev?.seq ?? 0) + 1 }));
  }, [selectedColumn, selectedTableId]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setPaletteOpen((o) => !o);
        return;
      }
      if (e.key === 'Escape') {
        if (shortcutsOpen) {
          setShortcutsOpen(false);
        } else if (paletteOpen) {
          setPaletteOpen(false);
        } else if (selectedColumn) {
          setSelectedColumn(null);
        }
        return;
      }
      if (e.altKey && !e.metaKey && !e.ctrlKey) {
        if (e.key === 'ArrowLeft') {
          e.preventDefault();
          handleNavBack();
        } else if (e.key === 'ArrowRight') {
          e.preventDefault();
          handleNavForward();
        }
        return;
      }
      if (paletteOpen || shortcutsOpen || isEditableTarget(e.target) || e.metaKey || e.ctrlKey || e.altKey) {
        return;
      }
      if (e.key === '/') {
        e.preventDefault();
        setPaletteOpen(true);
      } else if (e.key === '?') {
        e.preventDefault();
        setShortcutsOpen(true);
      } else if (e.key === 'r' || e.key === 'R') {
        void handleReload();
      } else if (e.key === '1') {
        setView('sky');
      } else if (e.key === '2') {
        handleOpenLineage();
      } else if (e.key === '3') {
        setView('catalog');
      } else if (e.key === '[') {
        setUp((v) => Math.max(MIN_DEPTH, v - 1));
      } else if (e.key === ']') {
        setUp((v) => Math.min(MAX_DEPTH, v + 1));
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [paletteOpen, shortcutsOpen, selectedColumn, handleOpenLineage, handleNavBack, handleNavForward, handleReload]);

  const activeColumnLabel = selectedColumn
    ? selectedColumn.table.toLowerCase() !== (selectedTableId ?? '').toLowerCase()
      ? `${selectedColumn.table}.${selectedColumn.column}`
      : selectedColumn.column
    : '';

  return (
    <div className={`shell${view === 'sky' ? ' is-sky' : ''}`}>
      <header className={`masthead${view === 'sky' ? ' is-overlay' : ''}`}>
        <div className="brand">
          <button
            type="button"
            className="brand-btn"
            onClick={() => setView('sky')}
            title="Show codebase sky"
          >
            <BrandMark />
            <span className="brand-word">ferrosql</span>
          </button>
          <span className="masthead-tag">
            {view === 'sky'
              ? 'Constellation view'
              : view === 'catalog'
                ? 'Table catalog'
                : 'Table & column lineage'}
          </span>
        </div>

        <div className="masthead-actions">
          {view === 'sky' && (
            <label className="sky-finder">
              {skyMatchCount !== null && (
                <span className="sky-found tabular" aria-live="polite">
                  {skyMatchCount.toLocaleString()} found
                </span>
              )}
              <input
                type="search"
                className="sky-find"
                placeholder="Find a table"
                aria-label="Find a table"
                autoComplete="off"
                spellCheck={false}
                value={skySearch}
                onChange={(e) => setSkySearch(e.target.value)}
              />
            </label>
          )}

          <button
            type="button"
            className="btn-outline cmdk-trigger"
            onClick={() => setPaletteOpen(true)}
            title="Search tables, columns, and SQL (Ctrl/Cmd+K)"
          >
            Search <kbd className="cmdk-kbd">⌘K</kbd>
          </button>

          <div className="view-seg" role="group" aria-label="View mode">
            <button
              type="button"
              className={`view-seg-btn${view === 'sky' ? ' is-on' : ''}`}
              aria-pressed={view === 'sky'}
              onClick={() => setView('sky')}
            >
              Sky
            </button>
            <button
              type="button"
              className={`view-seg-btn${view === 'lineage' ? ' is-on' : ''}`}
              aria-pressed={view === 'lineage'}
              onClick={handleOpenLineage}
            >
              Lineage
            </button>
            <button
              type="button"
              className={`view-seg-btn${view === 'catalog' ? ' is-on' : ''}`}
              aria-pressed={view === 'catalog'}
              onClick={() => setView('catalog')}
            >
              Catalog
            </button>
          </div>

          {reloadMsg && (
            <span className="reload-toast mono" role="status">
              {reloadMsg}
            </span>
          )}

          <button
            type="button"
            className="btn-outline"
            disabled={reloading}
            onClick={() => void handleReload()}
            title="Rescan SQL folder (r)"
          >
            {reloading ? 'Rescanning…' : 'Rescan'}
          </button>

          <button
            type="button"
            className="btn-outline shortcuts-trigger"
            onClick={() => setShortcutsOpen(true)}
            title="Keyboard shortcuts (?)"
            aria-label="Keyboard shortcuts"
          >
            ?
          </button>

          {fullGraph?.terminal && (
            <button
              type="button"
              className={`btn-outline${termOpen ? ' is-active' : ''}`}
              aria-pressed={termOpen}
              onClick={handleToggleTerminal}
            >
              Terminal
            </button>
          )}

          {view === 'lineage' && !sqlOpen && !selectedColumn && (
            <button type="button" className="btn-outline" onClick={() => setSqlOpen(true)}>
              Show Inspector
            </button>
          )}
        </div>
      </header>

      {view === 'sky' ? (
        <SkyView
          nodes={skyNodes}
          edges={skyEdges}
          edgesAvailable={fullGraph !== null}
          loading={tablesLoading}
          error={tablesError}
          searchQuery={skySearch}
          sizeOptions={sizeOptions}
          sizeBy={effectiveSizeBy}
          onSizeByChange={setSizeBy}
          onMatchCountChange={setSkyMatchCount}
          onSelectTable={handleOpenTable}
          onOpenLineage={handleOpenLineage}
        />
      ) : view === 'catalog' ? (
        <CatalogView
          tables={tables}
          edges={skyEdges}
          loading={tablesLoading}
          error={tablesError}
          onOpenTable={handleOpenTable}
          onPrefetch={handlePrefetch}
        />
      ) : (
        <>
          <section className="focus-bar" aria-label="Selected table and graph controls">
            <div className="focus-info">
              <div className="nav-history" role="group" aria-label="Navigation history">
                <button
                  type="button"
                  className="nav-btn"
                  disabled={navIdx <= 0}
                  onClick={handleNavBack}
                  title="Back (Alt+←)"
                  aria-label="Navigate back"
                >
                  ←
                </button>
                <button
                  type="button"
                  className="nav-btn"
                  disabled={navIdx >= navHistory.length - 1}
                  onClick={handleNavForward}
                  title="Forward (Alt+→)"
                  aria-label="Navigate forward"
                >
                  →
                </button>
              </div>
              {selectedTableId ? (
                <>
                  {activeLayer && (
                    <span className={`badge ${layerClass(activeLayer)}`}>{activeLayer}</span>
                  )}
                  <h1 className="focus-title">{selectedTableId}</h1>
                  {activeFile && <span className="focus-file mono">{activeFile}</span>}
                  {activeError && <span className="pill-err">error</span>}
                </>
              ) : (
                <h1 className="focus-title">No table selected</h1>
              )}
            </div>

            <div className="focus-controls">
              {selectedColumn && (
                <button
                  type="button"
                  className="active-col-chip"
                  onClick={handleClearColumn}
                  title="Clear column trace"
                >
                  <span className="mono">{activeColumnLabel}</span>
                  <span className="chip-x" aria-hidden="true">×</span>
                </button>
              )}
              {fullGraph?.terminal && selectedTableId && (
                <button
                  type="button"
                  className="btn-outline"
                  onClick={handleAskAboutThis}
                  title="Type selected table and column into terminal"
                >
                  Ask about this
                </button>
              )}
              <DepthStepper label="Up" value={up} onChange={setUp} />
              <DepthStepper label="Down" value={down} onChange={setDown} />
            </div>
          </section>

          <main className={`workspace${sqlOpen || selectedColumn ? '' : ' sql-hidden'}`}>
            <TableList
              tables={tables}
              selectedId={selectedTableId}
              loading={tablesLoading}
              error={tablesError}
              onSelect={handleSelectTable}
              onPrefetch={handlePrefetch}
            />

            <LineageGraph
              data={neighborhood}
              focusTableId={selectedTableId}
              selectedColumn={selectedColumn}
              traceData={traceData}
              up={up}
              down={down}
              loading={graphLoading}
              error={graphError}
              sizeOptions={sizeOptions}
              sizeBy={effectiveSizeBy}
              onSizeByChange={setSizeBy}
              connectionCounts={connectionCounts}
              onSelectTable={handleSelectTable}
              onSelectColumn={handleSelectColumn}
              onClearColumn={handleClearColumn}
            />

            {selectedColumn ? (
              <TracePanel
                table={selectedColumn.table}
                column={selectedColumn.column}
                trace={traceData}
                loading={traceLoading}
                error={traceError}
                onSelectTable={handleSelectTable}
                onClose={handleClearColumn}
              />
            ) : (
              sqlOpen &&
              (rightTab === 'impact' ? (
                <ImpactPanel
                  tableId={selectedTableId}
                  activeTab={rightTab}
                  onTabChange={setRightTab}
                  onSelectTable={handleSelectTable}
                  onPrefetch={handlePrefetch}
                  onExpandDown={handleExpandDown}
                  onClose={() => setSqlOpen(false)}
                />
              ) : (
                <SqlPanel
                  tableId={selectedTableId}
                  layer={activeLayer}
                  sqlData={sqlData}
                  tableError={activeError}
                  loading={sqlLoading}
                  error={sqlError}
                  highlightLine={sqlHighlightLine}
                  onHighlightLineChange={setSqlHighlightLine}
                  activeTab={rightTab}
                  onTabChange={setRightTab}
                  onClose={() => setSqlOpen(false)}
                />
              ))
            )}
          </main>
        </>
      )}

      <CommandPalette
        open={paletteOpen}
        tables={tables}
        onClose={() => setPaletteOpen(false)}
        onOpenTable={handleOpenTable}
        onOpenColumn={handleOpenColumn}
        onOpenSqlHit={handleOpenSqlHit}
        onPrefetch={handlePrefetch}
      />

      {shortcutsOpen && (
        <div
          className="cmdk-backdrop"
          role="dialog"
          aria-modal="true"
          aria-label="Keyboard shortcuts"
          onMouseDown={(e) => {
            if (e.target === e.currentTarget) setShortcutsOpen(false);
          }}
        >
          <div className="shortcuts-modal">
            <div className="pane-title-row">
              <h2 className="sub">Keyboard shortcuts</h2>
              <button
                type="button"
                className="btn-quiet"
                onClick={() => setShortcutsOpen(false)}
              >
                Close
              </button>
            </div>
            <dl className="shortcuts-grid">
              <div><kbd className="cmdk-kbd">⌘K</kbd> / <kbd className="cmdk-kbd">/</kbd><dd>Search tables, columns, SQL</dd></div>
              <div><kbd className="cmdk-kbd">1</kbd> <kbd className="cmdk-kbd">2</kbd> <kbd className="cmdk-kbd">3</kbd><dd>Sky / Lineage / Catalog view</dd></div>
              <div><kbd className="cmdk-kbd">[</kbd> / <kbd className="cmdk-kbd">]</kbd><dd>Decrease / increase upstream depth</dd></div>
              <div><kbd className="cmdk-kbd">Alt+←</kbd> / <kbd className="cmdk-kbd">Alt+→</kbd><dd>Navigate back / forward</dd></div>
              <div><kbd className="cmdk-kbd">r</kbd><dd>Rescan SQL folder</dd></div>
              <div><kbd className="cmdk-kbd">?</kbd><dd>Toggle shortcuts help</dd></div>
              <div><kbd className="cmdk-kbd">Esc</kbd><dd>Close modal or clear trace</dd></div>
            </dl>
          </div>
        </div>
      )}

      {termMounted && (
        <TerminalPanel
          open={termOpen}
          prompt={termPrompt}
          onClose={() => setTermOpen(false)}
        />
      )}
    </div>
  );
}
