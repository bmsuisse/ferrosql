import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
} from 'react';
import {
  Background,
  BackgroundVariant,
  Controls,
  MarkerType,
  MiniMap,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
  useUpdateNodeInternals,
  type Edge,
  type NodeTypes,
} from '@xyflow/react';
import {
  colInHandle,
  colKey,
  collectAllColumnEdges,
  colOutHandle,
  estimateNodeHeight,
  findColumn,
  HEADER_HEIGHT,
  layoutTables,
  MAX_ALL_COLUMN_EDGES,
  NODE_WIDTH,
  TABLE_IN_HANDLE,
  TABLE_OUT_HANDLE,
  traceColumnLineage,
  TRANSFORM_STYLE,
  visibleColumnKeys,
  type AllColumnEdge,
} from '../lineage';
import { computeLogNorm, sizeMetricValue } from '../meta';
import type {
  HighlightRole,
  NeighborhoodResponse,
  SelectedColumn,
  TraceResponse,
  TransformKind,
} from '../types';
import { SizeBySwitch } from './SizeBySwitch';
import { TableNode, type TableFlowNode } from './TableNode';
import { StarfieldBackdrop } from './StarfieldBackdrop';

const nodeTypes: NodeTypes = { table: TableNode };
const EMPTY_ROLES: ReadonlyMap<string, HighlightRole> = new Map();
const EMPTY_ALL_COL: { edges: AllColumnEdge[]; total: number; capped: boolean } = {
  edges: [],
  total: 0,
  capped: false,
};
const PALETTE = {
  edge: 'var(--gray-7)',
  edgeDim: 'var(--gray-5)',
  up: 'var(--info-text)',
  down: 'var(--ok)',
  focus: 'var(--pick)',
  miniBg: 'var(--panel)',
  miniMask: 'color-mix(in srgb, var(--bg) 72%, transparent)',
  miniNode: 'var(--gray-7)',
  miniDim: 'var(--gray-4)',
};

interface EdgeHoverInfo {
  label: string;
  kind?: TransformKind;
  expression: string;
}

interface HoveredEdge extends EdgeHoverInfo {
  x: number;
  y: number;
}

function baseColName(handleKey: string): string {
  const hash = handleKey.indexOf('#');
  return hash === -1 ? handleKey : handleKey.slice(0, hash);
}

interface LineageGraphProps {
  data: NeighborhoodResponse | null;
  focusTableId: string | null;
  selectedColumn: SelectedColumn | null;
  traceData: TraceResponse | null;
  up: number;
  down: number;
  loading: boolean;
  error: string | null;
  sizeOptions: string[];
  sizeBy: string;
  onSizeByChange: (next: string) => void;
  connectionCounts: ReadonlyMap<string, number>;
  onSelectTable: (tableId: string) => void;
  onSelectColumn: (tableId: string, column: string) => void;
  onClearColumn: () => void;
}

function LineageGraphInner({
  data,
  focusTableId,
  selectedColumn,
  traceData,
  up,
  down,
  loading,
  error,
  sizeOptions,
  sizeBy,
  onSizeByChange,
  connectionCounts,
  onSelectTable,
  onSelectColumn,
  onClearColumn,
}: LineageGraphProps) {
  const { fitView, setCenter } = useReactFlow();
  const updateNodeInternals = useUpdateNodeInternals();
  const containerRef = useRef<HTMLElement | null>(null);
  const edgeHoverRef = useRef<Map<string, EdgeHoverInfo>>(new Map());
  const [expandedIds, setExpandedIds] = useState<Set<string>>(() => new Set());
  const [allColumns, setAllColumns] = useState(false);
  const [hoveredEdge, setHoveredEdge] = useState<HoveredEdge | null>(null);
  const [mermaidCopied, setMermaidCopied] = useState(false);

  useEffect(() => {
    setExpandedIds(new Set());
  }, [focusTableId]);

  useEffect(() => {
    setHoveredEdge(null);
  }, [data, allColumns, traceData]);

  const handleToggleExpand = useCallback((tableId: string) => {
    setExpandedIds((curr) => {
      const next = new Set(curr);
      if (next.has(tableId)) next.delete(tableId);
      else next.add(tableId);
      return next;
    });
  }, []);

  const resolvedSelected = useMemo(() => {
    if (!data || !selectedColumn) return null;
    return findColumn(data, selectedColumn);
  }, [data, selectedColumn]);

  const trace = useMemo(() => {
    if (!data || !resolvedSelected) return null;
    return traceColumnLineage(data, {
      table: resolvedSelected.table.id,
      column: resolvedSelected.column.name,
    });
  }, [data, resolvedSelected]);

  const traceInfoMap = useMemo(() => {
    const map = new Map<string, { kind: TransformKind; expression: string }>();
    if (!traceData) return map;
    for (const step of traceData.steps) {
      map.set(colKey(step.table, step.column), {
        kind: step.kind,
        expression: step.expression,
      });
    }
    for (const consumer of traceData.consumers) {
      map.set(colKey(consumer.table, consumer.column), {
        kind: consumer.kind,
        expression: consumer.expression,
      });
    }
    return map;
  }, [traceData]);

  const allColResult = useMemo(() => {
    if (!data || !allColumns) return EMPTY_ALL_COL;
    return collectAllColumnEdges(data, MAX_ALL_COLUMN_EDGES);
  }, [data, allColumns]);

  const visibleKeysByTable = useMemo(() => {
    const map = new Map<string, Set<string>>();
    if (!data) return map;
    const hasActiveTrace = trace !== null;
    const totalTables = data.tables.length;
    for (const table of data.tables) {
      const roles = trace?.rolesByTable.get(table.id) ?? EMPTY_ROLES;
      map.set(
        table.id,
        visibleColumnKeys(
          table,
          {
            isFocus: table.id === focusTableId,
            hasActiveTrace,
            tracedCount: roles.size,
            expanded: expandedIds.has(table.id),
            totalTables,
          },
          roles,
        ),
      );
    }
    return map;
  }, [data, trace, focusTableId, expandedIds]);

  const heights = useMemo(() => {
    const map = new Map<string, number>();
    if (!data) return map;
    const hasActiveTrace = trace !== null;
    const totalTables = data.tables.length;
    for (const table of data.tables) {
      const tracedCount = trace?.rolesByTable.get(table.id)?.size ?? 0;
      map.set(
        table.id,
        estimateNodeHeight(table, {
          isFocus: table.id === focusTableId,
          hasActiveTrace,
          tracedCount,
          expanded: expandedIds.has(table.id),
          totalTables,
        }),
      );
    }
    return map;
  }, [data, trace, focusTableId, expandedIds]);

  const positions = useMemo(() => {
    if (!data) return new Map<string, { x: number; y: number }>();
    return layoutTables(data, heights);
  }, [data, heights]);

  const uniqueTableEdges = useMemo(() => {
    if (!data) return [];
    const tableIds = new Set(data.tables.map((t) => t.id));
    const seen = new Set<string>();
    const out: { from: string; to: string }[] = [];
    for (const e of data.edges) {
      if (!tableIds.has(e.from) || !tableIds.has(e.to)) continue;
      const key = `${e.from}\0${e.to}`;
      if (seen.has(key)) continue;
      seen.add(key);
      out.push(e);
    }
    return out;
  }, [data]);

  const accentNorms = useMemo(() => {
    const map = new Map<string, number | null>();
    if (!data) return map;
    const raw = data.tables.map((t) => {
      const conns =
        connectionCounts.get(t.id.toLowerCase()) ??
        uniqueTableEdges.reduce((sum, e) => sum + (e.from === t.id || e.to === t.id ? 1 : 0), 0);
      return sizeMetricValue(sizeBy, conns, t.columns.length, t.meta);
    });
    const norms = computeLogNorm(raw);
    data.tables.forEach((t, i) => {
      map.set(t.id, norms[i] ?? null);
    });
    return map;
  }, [data, sizeBy, connectionCounts, uniqueTableEdges]);

  const nodes = useMemo<TableFlowNode[]>(() => {
    if (!data) return [];
    const hasActiveTrace = trace !== null;
    const totalTables = data.tables.length;

    return data.tables.map((table) => {
      const columnRoles = trace?.rolesByTable.get(table.id) ?? EMPTY_ROLES;
      const pos = positions.get(table.id) ?? { x: 0, y: 0 };

      return {
        id: table.id,
        type: 'table',
        // the minimap skips a node of unknown size, and measured sizes are not fed back
        initialWidth: NODE_WIDTH,
        initialHeight: heights.get(table.id) ?? HEADER_HEIGHT,
        position: pos,
        data: {
          table,
          isFocus: table.id === focusTableId,
          hasActiveTrace,
          allColumns,
          dimmed: hasActiveTrace && !trace.tableIds.has(table.id),
          expanded: expandedIds.has(table.id),
          totalTables,
          columnRoles,
          sizeBy,
          accentNorm: accentNorms.get(table.id) ?? null,
          onSelectTable,
          onSelectColumn,
          onToggleExpand: handleToggleExpand,
        },
      };
    });
  }, [
    data,
    positions,
    trace,
    focusTableId,
    allColumns,
    expandedIds,
    sizeBy,
    accentNorms,
    onSelectTable,
    onSelectColumn,
    handleToggleExpand,
  ]);

  const { edges, edgeHoverMap } = useMemo<{
    edges: Edge[];
    edgeHoverMap: Map<string, EdgeHoverInfo>;
  }>(() => {
    const hoverMap = new Map<string, EdgeHoverInfo>();
    if (!data) return { edges: [], edgeHoverMap: hoverMap };
    const hasTrace = trace !== null;
    const color = hasTrace || allColumns ? PALETTE.edgeDim : PALETTE.edge;
    const out: Edge[] = uniqueTableEdges.map((e) => ({
      id: `tbl:${e.from}->${e.to}`,
      source: e.from,
      target: e.to,
      sourceHandle: TABLE_OUT_HANDLE,
      targetHandle: TABLE_IN_HANDLE,
      type: 'default',
      markerEnd: {
        type: MarkerType.ArrowClosed,
        width: 14,
        height: 14,
        color,
      },
      style: {
        stroke: color,
        strokeWidth: hasTrace || allColumns ? 1 : 1.5,
        opacity: hasTrace || allColumns ? 0.35 : 0.85,
      },
      zIndex: 0,
    }));

    const handleFor = (tableId: string, handleKey: string, isSource: boolean) => {
      const visible = visibleKeysByTable.get(tableId);
      if (visible?.has(handleKey)) {
        return isSource ? colOutHandle(handleKey) : colInHandle(handleKey);
      }
      return isSource ? TABLE_OUT_HANDLE : TABLE_IN_HANDLE;
    };

    const tracedIds = new Set<string>();
    if (trace) {
      for (const ce of trace.edges) {
        const id = `col:${ce.fromTable}.${ce.fromColumn}->${ce.toTable}.${ce.toColumn}`;
        tracedIds.add(id);
        const info = traceInfoMap.get(colKey(ce.toTable, baseColName(ce.toColumn)));
        const kStyle = info ? TRANSFORM_STYLE[info.kind] : null;
        const edgeColor = kStyle
          ? kStyle.color
          : ce.direction === 'upstream'
            ? PALETTE.up
            : PALETTE.down;
        out.push({
          id,
          source: ce.fromTable,
          target: ce.toTable,
          sourceHandle: handleFor(ce.fromTable, ce.fromColumn, true),
          targetHandle: handleFor(ce.toTable, ce.toColumn, false),
          type: 'default',
          interactionWidth: 14,
          markerEnd: {
            type: MarkerType.ArrowClosed,
            width: 13,
            height: 13,
            color: edgeColor,
          },
          style: {
            stroke: edgeColor,
            strokeWidth: kStyle ? kStyle.width : 2,
            strokeDasharray: kStyle?.dash,
          },
          zIndex: 10,
        });
        hoverMap.set(id, {
          label: `${ce.fromTable}.${baseColName(ce.fromColumn)} → ${ce.toTable}.${baseColName(ce.toColumn)}`,
          kind: info?.kind,
          expression: info?.expression ?? '',
        });
      }
    }

    if (allColumns) {
      for (const ce of allColResult.edges) {
        const id = `col:${ce.fromTable}.${ce.fromColumn}->${ce.toTable}.${ce.toColumn}`;
        if (tracedIds.has(id)) continue;
        const info = traceInfoMap.get(colKey(ce.toTable, ce.toName));
        const inferredKind: TransformKind | undefined = info
          ? info.kind
          : ce.unresolved.length > 0
            ? 'unresolved'
            : undefined;
        const kStyle = inferredKind ? TRANSFORM_STYLE[inferredKind] : null;
        const edgeColor = kStyle ? kStyle.color : PALETTE.edge;
        out.push({
          id,
          source: ce.fromTable,
          target: ce.toTable,
          sourceHandle: handleFor(ce.fromTable, ce.fromColumn, true),
          targetHandle: handleFor(ce.toTable, ce.toColumn, false),
          type: 'default',
          interactionWidth: 12,
          markerEnd: {
            type: MarkerType.ArrowClosed,
            width: 11,
            height: 11,
            color: edgeColor,
          },
          style: {
            stroke: edgeColor,
            strokeWidth: hasTrace ? 1 : kStyle ? 1.5 : 1.2,
            strokeDasharray: kStyle?.dash,
            opacity: hasTrace ? 0.25 : 0.65,
          },
          zIndex: 4,
        });
        hoverMap.set(id, {
          label: `${ce.fromTable}.${ce.fromName} → ${ce.toTable}.${ce.toName}`,
          kind: inferredKind,
          expression:
            info?.expression ||
            (ce.unresolved.length > 0
              ? ce.unresolved.join(' · ')
              : 'Click column to trace expression'),
        });
      }
    }

    return { edges: out, edgeHoverMap: hoverMap };
  }, [data, uniqueTableEdges, trace, traceInfoMap, allColumns, allColResult, visibleKeysByTable]);

  edgeHoverRef.current = edgeHoverMap;

  const handleEdgeMouseEnter = useCallback((event: ReactMouseEvent, edge: Edge) => {
    const info = edgeHoverRef.current.get(edge.id);
    if (!info) return;
    const rect = containerRef.current?.getBoundingClientRect();
    setHoveredEdge({
      ...info,
      x: event.clientX - (rect?.left ?? 0),
      y: event.clientY - (rect?.top ?? 0),
    });
  }, []);

  const handleEdgeMouseLeave = useCallback(() => {
    setHoveredEdge(null);
  }, []);

  const handleContainerMouseMove = useCallback((event: ReactMouseEvent<HTMLElement>) => {
    setHoveredEdge((curr) => {
      if (!curr) return null;
      const rect = containerRef.current?.getBoundingClientRect();
      return {
        ...curr,
        x: event.clientX - (rect?.left ?? 0),
        y: event.clientY - (rect?.top ?? 0),
      };
    });
  }, []);

  // Update React Flow handle measurements whenever visible columns/handles change
  const prevHandleSigsRef = useRef<Map<string, string>>(new Map());
  useEffect(() => {
    const nextSigs = new Map<string, string>();
    const changed: string[] = [];
    for (const node of nodes) {
      const roles = Array.from(node.data.columnRoles.keys()).sort().join(',');
      const sig = `${node.data.expanded ? 1 : 0}:${node.data.hasActiveTrace ? 1 : 0}:${node.data.allColumns ? 1 : 0}:${roles}`;
      nextSigs.set(node.id, sig);
      const prev = prevHandleSigsRef.current.get(node.id);
      if (prev !== undefined && prev !== sig) {
        changed.push(node.id);
      }
    }
    prevHandleSigsRef.current = nextSigs;
    if (changed.length === 0) return;
    const raf = requestAnimationFrame(() => {
      for (const id of changed) {
        updateNodeInternals(id);
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [nodes, updateNodeInternals]);

  // Focus-aware camera positioning keyed only on neighborhood changes (never card expand/collapse)
  const layoutRef = useRef({ positions, heights, focusTableId });
  layoutRef.current = { positions, heights, focusTableId };

  const centerOnSelected = useCallback(
    (duration = 200) => {
      const { positions: posMap, heights: hMap, focusTableId: fid } = layoutRef.current;
      if (!fid) return;
      const focusPos = posMap.get(fid);
      if (!focusPos) return;
      const focusHeight = hMap.get(fid) ?? HEADER_HEIGHT;
      void setCenter(
        focusPos.x + NODE_WIDTH / 2,
        focusPos.y + Math.min(focusHeight / 2, 180),
        { zoom: 0.9, duration },
      );
    },
    [setCenter],
  );

  useEffect(() => {
    if (!data || !focusTableId) return;
    const { positions: posMap, heights: hMap } = layoutRef.current;
    if (posMap.size === 0 || !posMap.has(focusTableId)) return;

    const raf = requestAnimationFrame(() => {
      const el = containerRef.current;
      const vw = el?.clientWidth || 900;
      const vh = el?.clientHeight || 600;
      let minX = Infinity;
      let minY = Infinity;
      let maxX = -Infinity;
      let maxY = -Infinity;
      for (const [id, pos] of posMap) {
        const h = hMap.get(id) ?? HEADER_HEIGHT;
        if (pos.x < minX) minX = pos.x;
        if (pos.y < minY) minY = pos.y;
        if (pos.x + NODE_WIDTH > maxX) maxX = pos.x + NODE_WIDTH;
        if (pos.y + h > maxY) maxY = pos.y + h;
      }
      const graphW = Math.max(1, maxX - minX);
      const graphH = Math.max(1, maxY - minY);
      const padFactor = 1 + 0.16 * 2;
      const fitZoom = Math.min(vw / (graphW * padFactor), vh / (graphH * padFactor));

      if (fitZoom >= 0.75) {
        void fitView({ padding: 0.16, maxZoom: 1.1, duration: 200 });
      } else {
        centerOnSelected(200);
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [data, focusTableId, up, down, fitView, centerOnSelected]);

  const handleFitTraced = useCallback(() => {
    if (!trace || trace.tableIds.size === 0) return;
    void fitView({
      nodes: Array.from(trace.tableIds, (id) => ({ id })),
      padding: 0.16,
      minZoom: 0.55,
      maxZoom: 1.1,
      duration: 200,
    });
  }, [trace, fitView]);

  const handleCopyMermaid = useCallback(async () => {
    if (!data) return;
    const nodeIds = new Map<string, string>();
    const safeId = (raw: string) => {
      const existing = nodeIds.get(raw);
      if (existing) return existing;
      const base = raw.replace(/[^a-zA-Z0-9_]/g, '_') || 'node';
      let id = base;
      let n = 1;
      const used = new Set(nodeIds.values());
      while (used.has(id)) id = `${base}_${n++}`;
      nodeIds.set(raw, id);
      return id;
    };
    const esc = (s: string) => s.replace(/"/g, "'");
    const lines: string[] = ['flowchart LR'];
    if (trace && trace.edges.length > 0) {
      const seen = new Set<string>();
      for (const ce of trace.edges) {
        const fromLabel = `${ce.fromTable}.${baseColName(ce.fromColumn)}`;
        const toLabel = `${ce.toTable}.${baseColName(ce.toColumn)}`;
        const key = `${fromLabel}->${toLabel}`;
        if (seen.has(key)) continue;
        seen.add(key);
        lines.push(`  ${safeId(fromLabel)}["${esc(fromLabel)}"] --> ${safeId(toLabel)}["${esc(toLabel)}"]`);
      }
    } else {
      for (const { from, to } of uniqueTableEdges) {
        lines.push(`  ${safeId(from)}["${esc(from)}"] --> ${safeId(to)}["${esc(to)}"]`);
      }
    }
    try {
      await navigator.clipboard.writeText(lines.join('\n'));
      setMermaidCopied(true);
      window.setTimeout(() => setMermaidCopied(false), 1500);
    } catch {
      setMermaidCopied(false);
    }
  }, [data, trace, uniqueTableEdges]);

  const miniMapNodeColor = useCallback((node: TableFlowNode) => {
    if (node.data.isFocus) return PALETTE.focus;
    if (node.data.hasActiveTrace) {
      return node.data.dimmed ? PALETTE.miniDim : PALETTE.down;
    }
    return PALETTE.miniNode;
  }, []);

  const activeColReasons = resolvedSelected?.column.unresolved ?? [];
  const activeColLabel = selectedColumn
    ? selectedColumn.table.toLowerCase() !== (focusTableId ?? '').toLowerCase()
      ? `${selectedColumn.table}.${selectedColumn.column}`
      : selectedColumn.column
    : '';

  const canCenter = Boolean(data && focusTableId && positions.has(focusTableId));

  return (
    <section
      ref={containerRef}
      className="pane pane-center"
      aria-label="Lineage graph"
      onMouseMove={handleContainerMouseMove}
    >
      <StarfieldBackdrop seed={42} density={190} alphaScale={0.55} />
      {!focusTableId && !loading && (
        <div className="graph-overlay">Select a table to inspect its lineage.</div>
      )}
      {error && (
        <div className="graph-overlay is-error">Failed to load neighborhood: {error}</div>
      )}

      <div className="graph-hud">
        {loading && <div className="graph-badge-loading">Loading graph...</div>}
        {data && (
          <div className="graph-toolbar">
            <span className="graph-stats tabular">
              {data.tables.length} table{data.tables.length === 1 ? '' : 's'} ·{' '}
              {uniqueTableEdges.length} edge{uniqueTableEdges.length === 1 ? '' : 's'}
            </span>
            <button
              type="button"
              className={`graph-btn${allColumns ? ' is-on' : ''}`}
              aria-pressed={allColumns}
              onClick={() => setAllColumns((v) => !v)}
            >
              All columns
            </button>
            {allColumns && allColResult.capped && (
              <span className="graph-cap tabular" role="status">
                {allColResult.edges.length}/{allColResult.total} edges (capped)
              </span>
            )}
            {canCenter && (
              <button
                type="button"
                className="graph-btn"
                onClick={() => centerOnSelected(200)}
              >
                Center selected
              </button>
            )}
            {trace && trace.tableIds.size > 0 && (
              <button type="button" className="graph-btn" onClick={handleFitTraced}>
                Fit traced path
              </button>
            )}
            <button
              type="button"
              className="graph-btn"
              onClick={() => void handleCopyMermaid()}
              title="Copy visible graph (or active column trace) as a Mermaid flowchart"
            >
              {mermaidCopied ? 'Copied Mermaid' : 'Copy Mermaid'}
            </button>
          </div>
        )}
        <SizeBySwitch options={sizeOptions} value={sizeBy} onChange={onSizeByChange} />
      </div>

      <ReactFlow<TableFlowNode, Edge>
        nodes={nodes}
        edges={edges}
        nodeTypes={nodeTypes}
        onPaneClick={onClearColumn}
        onEdgeMouseEnter={handleEdgeMouseEnter}
        onEdgeMouseLeave={handleEdgeMouseLeave}
        minZoom={0.12}
        maxZoom={2.5}
        nodesDraggable={false}
        nodesConnectable={false}
        elementsSelectable={false}
        colorMode="dark"
        proOptions={{ hideAttribution: true }}
      >
        <Background
          variant={BackgroundVariant.Dots}
          gap={26}
          size={0.8}
          color="rgba(206, 214, 232, 0.08)"
        />
        <Controls showInteractive={false} position="bottom-left" />
        <MiniMap<TableFlowNode>
          position="bottom-right"
          pannable
          zoomable
          bgColor={PALETTE.miniBg}
          maskColor={PALETTE.miniMask}
          nodeColor={miniMapNodeColor}
          ariaLabel="Graph minimap"
        />
      </ReactFlow>

      {hoveredEdge && (
        <div
          className="edge-tooltip"
          style={{ left: hoveredEdge.x + 14, top: hoveredEdge.y + 14 }}
          role="tooltip"
        >
          <div className="edge-tooltip-head">
            <span className="mono">{hoveredEdge.label}</span>
            {hoveredEdge.kind && (
              <span className={`tkind tkind-${hoveredEdge.kind}`}>{hoveredEdge.kind}</span>
            )}
          </div>
          {hoveredEdge.expression && (
            <code className="edge-tooltip-expr mono">{hoveredEdge.expression}</code>
          )}
        </div>
      )}

      {selectedColumn && activeColReasons.length > 0 && (
        <div className="unresolved-banner" role="status">
          <span className="pill-warn">!</span>
          <span className="mono">{activeColLabel}</span>
          <span className="unresolved-text">{activeColReasons.join(' · ')}</span>
        </div>
      )}

      <details className="legend-fold">
        <summary>Legend</summary>
        <div className="legend-grid">
          <span className="legend-item">
            <i className="leg-swatch leg-selected" />
            Selected column
          </span>
          <span className="legend-item">
            <i className="leg-swatch leg-up" />
            Upstream source
          </span>
          <span className="legend-item">
            <i className="leg-swatch leg-down" />
            Downstream target
          </span>
          <span className="legend-item">
            <i className="leg-swatch leg-copy" />
            Copy
          </span>
          <span className="legend-item">
            <i className="leg-swatch leg-rename" />
            Rename
          </span>
          <span className="legend-item">
            <i className="leg-swatch leg-calc" />
            Calculation
          </span>
          <span className="legend-item">
            <i className="leg-swatch leg-agg" />
            Aggregation
          </span>
          <span className="legend-item">
            <i className="leg-swatch leg-unres" />
            Unresolved edge
          </span>
          <span className="legend-item">
            <i className="leg-warn">!</i>
            Unresolved (hover)
          </span>
          <span className="legend-item">
            <i className="sky-dot is-flag" />
            Flagged table
          </span>
        </div>
      </details>
    </section>
  );
}

export function LineageGraph(props: LineageGraphProps) {
  return (
    <ReactFlowProvider>
      <LineageGraphInner {...props} />
    </ReactFlowProvider>
  );
}
