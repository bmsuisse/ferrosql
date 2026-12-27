import dagre from '@dagrejs/dagre';
import type {
  ColumnInfo,
  HighlightRole,
  NeighborhoodResponse,
  NeighborhoodTable,
  SelectedColumn,
  TransformKind,
} from './types';

export const NODE_WIDTH = 264;
export const HEADER_HEIGHT = 48;
export const ERROR_HEIGHT = 28;
export const COLUMN_HEIGHT = 26;
export const EMPTY_HEIGHT = 28;
export const TOGGLE_HEIGHT = 28;
export const FILTER_HEIGHT = 34;
export const MAX_EXPANDED_LIST_HEIGHT = 320;
export const FOOTER_PAD = 4;

export const FOCUS_PREVIEW_LIMIT = 8;
export const NEIGHBOR_PREVIEW_LIMIT = 4;
export const LARGE_GRAPH_THRESHOLD = 20;
export const FILTER_COLUMN_THRESHOLD = 15;
export const MAX_ALL_COLUMN_EDGES = 300;

export const TRANSFORM_STYLE: Record<
  TransformKind,
  { color: string; dash?: string; width: number; label: string }
> = {
  copy: { color: 'var(--gray-9)', width: 1.8, label: 'copy' },
  rename: { color: 'var(--info-text)', dash: '5 3', width: 2, label: 'rename' },
  calculation: { color: 'var(--ok)', width: 2.1, label: 'calculation' },
  aggregation: { color: 'var(--meta-warm)', width: 2.5, label: 'aggregation' },
  unresolved: { color: 'var(--warn-text)', dash: '2 3', width: 2, label: 'unresolved' },
  source: { color: 'var(--gray-9)', dash: undefined, width: 1.8, label: 'source' },
};

export const TABLE_IN_HANDLE = 'table:in';
export const TABLE_OUT_HANDLE = 'table:out';

export function colInHandle(handleKey: string): string {
  return `in:${handleKey}`;
}

export function colOutHandle(handleKey: string): string {
  return `out:${handleKey}`;
}

export function colKey(table: string, column: string): string {
  return `${table.toLowerCase()}\0${column.toLowerCase()}`;
}

export interface IndexedColumn {
  col: ColumnInfo;
  index: number;
  lookupKey: string;
  handleKey: string;
}

export function indexTableColumns(columns: ColumnInfo[]): IndexedColumn[] {
  const counts = new Map<string, number>();
  return columns.map((col, index) => {
    const lower = col.name.toLowerCase();
    const occ = counts.get(lower) ?? 0;
    counts.set(lower, occ + 1);
    return {
      col,
      index,
      lookupKey: lower,
      handleKey: occ === 0 ? lower : `${lower}#${occ}`,
    };
  });
}

export function findColumn(
  data: NeighborhoodResponse,
  selected: SelectedColumn,
): { table: NeighborhoodTable; column: ColumnInfo } | null {
  const tKey = selected.table.toLowerCase();
  const cKey = selected.column.toLowerCase();
  const table = data.tables.find((t) => t.id.toLowerCase() === tKey);
  if (!table) return null;
  const column = table.columns.find((c) => c.name.toLowerCase() === cKey);
  return column ? { table, column } : null;
}

export interface NodeLayoutOptions {
  isFocus: boolean;
  hasActiveTrace: boolean;
  tracedCount: number;
  expanded: boolean;
  totalTables: number;
}

export function estimateNodeHeight(
  table: NeighborhoodTable,
  opts: NodeLayoutOptions,
): number {
  const errHeight = table.error ? ERROR_HEIGHT : 0;
  const colCount = table.columns.length;

  if (colCount === 0) {
    return HEADER_HEIGHT + errHeight + EMPTY_HEIGHT + FOOTER_PAD;
  }

  let bodyHeight = 0;
  let showToggle = false;
  let showFilter = false;

  if (opts.expanded) {
    const pinnedCount = opts.hasActiveTrace ? opts.tracedCount : 0;
    const restCount = colCount - pinnedCount;
    const scrollHeight =
      restCount > 0 ? Math.min(restCount * COLUMN_HEIGHT, MAX_EXPANDED_LIST_HEIGHT) : 0;
    bodyHeight = pinnedCount * COLUMN_HEIGHT + scrollHeight;
    showToggle = true;
    showFilter = colCount > FILTER_COLUMN_THRESHOLD && restCount > 0;
  } else if (opts.hasActiveTrace) {
    bodyHeight = opts.tracedCount * COLUMN_HEIGHT;
    showToggle = colCount > opts.tracedCount;
  } else {
    const limit = opts.isFocus
      ? FOCUS_PREVIEW_LIMIT
      : opts.totalTables > LARGE_GRAPH_THRESHOLD
        ? 0
        : NEIGHBOR_PREVIEW_LIMIT;
    const visible = Math.min(colCount, limit);
    bodyHeight = visible * COLUMN_HEIGHT;
    showToggle = colCount > visible;
  }

  const filterHeight = showFilter ? FILTER_HEIGHT : 0;
  const toggleHeight = showToggle ? TOGGLE_HEIGHT : 0;
  const bottomPad = bodyHeight > 0 && !showToggle ? FOOTER_PAD : 0;
  return HEADER_HEIGHT + errHeight + filterHeight + bodyHeight + toggleHeight + bottomPad;
}

export function layoutTables(
  data: NeighborhoodResponse,
  heights: Map<string, number>,
): Map<string, { x: number; y: number }> {
  const g = new dagre.graphlib.Graph();
  g.setDefaultEdgeLabel(() => ({}));
  g.setGraph({ rankdir: 'LR', nodesep: 30, ranksep: 88, edgesep: 14 });

  const tableIds = new Set<string>();
  const sizes = new Map<string, { width: number; height: number }>();

  for (const table of data.tables) {
    const size = { width: NODE_WIDTH, height: heights.get(table.id) ?? HEADER_HEIGHT + EMPTY_HEIGHT };
    tableIds.add(table.id);
    sizes.set(table.id, size);
    g.setNode(table.id, size);
  }

  const seenEdges = new Set<string>();
  for (const edge of data.edges) {
    if (!tableIds.has(edge.from) || !tableIds.has(edge.to) || edge.from === edge.to) {
      continue;
    }
    const key = `${edge.from}\0${edge.to}`;
    if (seenEdges.has(key)) continue;
    seenEdges.add(key);
    g.setEdge(edge.from, edge.to);
  }

  dagre.layout(g);

  const positions = new Map<string, { x: number; y: number }>();
  for (const table of data.tables) {
    const node = g.node(table.id);
    const size = sizes.get(table.id)!;
    positions.set(table.id, {
      x: node ? node.x - size.width / 2 : 0,
      y: node ? node.y - size.height / 2 : 0,
    });
  }
  return positions;
}

export interface ColumnEdge {
  fromTable: string;
  fromColumn: string;
  toTable: string;
  toColumn: string;
  direction: 'upstream' | 'downstream';
}

export interface ColumnTrace {
  selectedKey: string;
  upstreamKeys: Set<string>;
  downstreamKeys: Set<string>;
  allKeys: Set<string>;
  tableIds: Set<string>;
  rolesByTable: Map<string, Map<string, HighlightRole>>;
  edges: ColumnEdge[];
}

interface TraceNode {
  table: string;
  column: string;
  handleKey: string;
  sources: { table: string; column: string }[];
}

export function traceColumnLineage(
  data: NeighborhoodResponse,
  selected: SelectedColumn,
): ColumnTrace {
  const tableMap = new Map<string, NeighborhoodTable>();
  const colMap = new Map<string, TraceNode>();
  const consumers = new Map<string, TraceNode[]>();

  for (const table of data.tables) {
    tableMap.set(table.id.toLowerCase(), table);
    for (const entry of indexTableColumns(table.columns)) {
      const node: TraceNode = {
        table: table.id,
        column: entry.col.name,
        handleKey: entry.handleKey,
        sources: entry.col.sources,
      };
      const k = colKey(table.id, entry.col.name);
      if (!colMap.has(k)) {
        colMap.set(k, node);
      }
      for (const src of entry.col.sources) {
        const sk = colKey(src.table, src.column);
        let list = consumers.get(sk);
        if (!list) {
          list = [];
          consumers.set(sk, list);
        }
        list.push(node);
      }
    }
  }

  const selectedKey = colKey(selected.table, selected.column);
  const selectedNode = colMap.get(selectedKey);
  const upstreamKeys = new Set<string>();
  const downstreamKeys = new Set<string>();
  const tableIds = new Set<string>();
  const rolesByTable = new Map<string, Map<string, HighlightRole>>();

  const setRole = (tableId: string, handleKey: string, role: HighlightRole) => {
    let roles = rolesByTable.get(tableId);
    if (!roles) {
      roles = new Map<string, HighlightRole>();
      rolesByTable.set(tableId, roles);
    }
    if (roles.get(handleKey) !== 'selected') {
      roles.set(handleKey, role);
    }
  };

  if (selectedNode) {
    tableIds.add(selectedNode.table);
    setRole(selectedNode.table, selectedNode.handleKey, 'selected');
  } else {
    const t = tableMap.get(selected.table.toLowerCase());
    if (t) tableIds.add(t.id);
  }

  const edges: ColumnEdge[] = [];
  const seenEdges = new Set<string>();
  const pushEdge = (
    from: TraceNode,
    to: TraceNode,
    direction: 'upstream' | 'downstream',
  ) => {
    const k = `${from.table.toLowerCase()}\0${from.handleKey}\0${to.table.toLowerCase()}\0${to.handleKey}`;
    if (seenEdges.has(k)) return;
    seenEdges.add(k);
    edges.push({
      fromTable: from.table,
      fromColumn: from.handleKey,
      toTable: to.table,
      toColumn: to.handleKey,
      direction,
    });
  };

  const nodeKey = (n: TraceNode) => `${n.table.toLowerCase()}\0${n.handleKey}`;

  if (selectedNode) {
    const upVisited = new Set<string>([nodeKey(selectedNode)]);
    const upQueue: TraceNode[] = [selectedNode];
    while (upQueue.length > 0) {
      const curr = upQueue.shift()!;
      for (const src of curr.sources) {
        if (!tableMap.has(src.table.toLowerCase())) continue;
        const srcNode = colMap.get(colKey(src.table, src.column));
        if (!srcNode) continue;
        pushEdge(srcNode, curr, 'upstream');
        tableIds.add(srcNode.table);
        const nk = nodeKey(srcNode);
        if (!upVisited.has(nk)) {
          upVisited.add(nk);
          upstreamKeys.add(colKey(srcNode.table, srcNode.column));
          setRole(srcNode.table, srcNode.handleKey, 'upstream');
          upQueue.push(srcNode);
        }
      }
    }

    const downVisited = new Set<string>([nodeKey(selectedNode)]);
    const downQueue: TraceNode[] = [selectedNode];
    while (downQueue.length > 0) {
      const curr = downQueue.shift()!;
      const list = consumers.get(colKey(curr.table, curr.column));
      if (!list) continue;
      for (const dstNode of list) {
        pushEdge(curr, dstNode, 'downstream');
        tableIds.add(dstNode.table);
        const nk = nodeKey(dstNode);
        if (!downVisited.has(nk)) {
          downVisited.add(nk);
          downstreamKeys.add(colKey(dstNode.table, dstNode.column));
          setRole(dstNode.table, dstNode.handleKey, 'downstream');
          downQueue.push(dstNode);
        }
      }
    }
  }

  const allKeys = new Set<string>([selectedKey, ...upstreamKeys, ...downstreamKeys]);
  return { selectedKey, upstreamKeys, downstreamKeys, allKeys, tableIds, rolesByTable, edges };
}

export function layerClass(layer: string): string {
  switch (layer.toLowerCase()) {
    case 'source':
      return 'layer-source';
    case 'bronze':
      return 'layer-bronze';
    case 'silver':
      return 'layer-silver';
    case 'gold':
      return 'layer-gold';
    default:
      return 'layer-other';
  }
}

export function splitTableId(id: string): { schema: string; name: string } {
  const dot = id.lastIndexOf('.');
  if (dot <= 0) return { schema: '', name: id };
  return { schema: id.slice(0, dot), name: id.slice(dot + 1) };
}

export function visibleColumnKeys(
  table: NeighborhoodTable,
  opts: NodeLayoutOptions,
  columnRoles: ReadonlyMap<string, HighlightRole>,
): Set<string> {
  const indexed = indexTableColumns(table.columns);
  const out = new Set<string>();
  if (opts.expanded) {
    for (const c of indexed) out.add(c.handleKey);
    return out;
  }
  if (opts.hasActiveTrace) {
    for (const c of indexed) {
      if (columnRoles.has(c.handleKey)) out.add(c.handleKey);
    }
    return out;
  }
  const limit = opts.isFocus
    ? FOCUS_PREVIEW_LIMIT
    : opts.totalTables > LARGE_GRAPH_THRESHOLD
      ? 0
      : NEIGHBOR_PREVIEW_LIMIT;
  for (const c of indexed.slice(0, limit)) out.add(c.handleKey);
  return out;
}

export interface AllColumnEdge extends ColumnEdge {
  fromName: string;
  toName: string;
  unresolved: string[];
}

export function collectAllColumnEdges(
  data: NeighborhoodResponse,
  cap = MAX_ALL_COLUMN_EDGES,
): { edges: AllColumnEdge[]; total: number; capped: boolean } {
  const colMap = new Map<string, { table: string; column: string; handleKey: string }>();
  for (const table of data.tables) {
    for (const entry of indexTableColumns(table.columns)) {
      const k = colKey(table.id, entry.col.name);
      if (!colMap.has(k)) {
        colMap.set(k, {
          table: table.id,
          column: entry.col.name,
          handleKey: entry.handleKey,
        });
      }
    }
  }

  const edges: AllColumnEdge[] = [];
  const seen = new Set<string>();
  let total = 0;

  for (const table of data.tables) {
    for (const entry of indexTableColumns(table.columns)) {
      for (const src of entry.col.sources) {
        const from = colMap.get(colKey(src.table, src.column));
        if (!from) continue;
        const k = `${from.table.toLowerCase()}\0${from.handleKey}\0${table.id.toLowerCase()}\0${entry.handleKey}`;
        if (seen.has(k)) continue;
        seen.add(k);
        total += 1;
        if (edges.length < cap) {
          edges.push({
            fromTable: from.table,
            fromColumn: from.handleKey,
            toTable: table.id,
            toColumn: entry.handleKey,
            fromName: from.column,
            toName: entry.col.name,
            unresolved: entry.col.unresolved,
            direction: 'upstream',
          });
        }
      }
    }
  }

  return { edges, total, capped: total > cap };
}
