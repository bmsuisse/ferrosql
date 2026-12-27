import { memo, useEffect, useMemo, useState, type CSSProperties } from 'react';
import { Handle, Position, type Node, type NodeProps } from '@xyflow/react';
import {
  colInHandle,
  colOutHandle,
  FILTER_COLUMN_THRESHOLD,
  FOCUS_PREVIEW_LIMIT,
  indexTableColumns,
  LARGE_GRAPH_THRESHOLD,
  layerClass,
  NEIGHBOR_PREVIEW_LIMIT,
  splitTableId,
  TABLE_IN_HANDLE,
  TABLE_OUT_HANDLE,
  type IndexedColumn,
} from '../lineage';
import { formatMetaValue, isMetaNumber, tableFlags } from '../meta';
import type { HighlightRole, NeighborhoodTable } from '../types';

export type TableNodeData = {
  table: NeighborhoodTable;
  isFocus: boolean;
  hasActiveTrace: boolean;
  allColumns: boolean;
  dimmed: boolean;
  expanded: boolean;
  totalTables: number;
  columnRoles: ReadonlyMap<string, HighlightRole>;
  sizeBy: string;
  accentNorm: number | null;
  onSelectTable: (tableId: string) => void;
  onSelectColumn: (tableId: string, column: string) => void;
  onToggleExpand: (tableId: string) => void;
};

export type TableFlowNode = Node<TableNodeData, 'table'>;

function ColumnRow({
  entry,
  tableId,
  role,
  hasActiveTrace,
  allColumns,
  onSelectColumn,
}: {
  entry: IndexedColumn;
  tableId: string;
  role: HighlightRole | undefined;
  hasActiveTrace: boolean;
  allColumns: boolean;
  onSelectColumn: (tableId: string, column: string) => void;
}) {
  const { col, handleKey } = entry;
  const isUnresolved = col.unresolved.length > 0;
  const colDimmed = hasActiveTrace && !role;
  const tooltip = isUnresolved
    ? `${col.name}\nUnresolved: ${col.unresolved.join('; ')}`
    : col.name;

  return (
    <div
      className={[
        'tcol',
        role ? `role-${role}` : '',
        colDimmed ? 'is-dimmed' : '',
        isUnresolved ? 'is-unresolved' : '',
      ]
        .filter(Boolean)
        .join(' ')}
    >
      {(role || allColumns) && (
        <Handle
          type="target"
          position={Position.Left}
          id={colInHandle(handleKey)}
          isConnectable={false}
          className={role ? 'handle-col is-lit' : 'handle-col handle-hidden'}
        />
      )}
      <button
        type="button"
        className="tcol-btn nodrag"
        title={tooltip}
        onClick={(e) => {
          e.stopPropagation();
          onSelectColumn(tableId, col.name);
        }}
      >
        <span className="tcol-name mono">{col.name}</span>
        {isUnresolved && (
          <span
            className="tcol-warn"
            aria-label={`Unresolved: ${col.unresolved.join('; ')}`}
          >
            !
          </span>
        )}
      </button>
      {(role || allColumns) && (
        <Handle
          type="source"
          position={Position.Right}
          id={colOutHandle(handleKey)}
          isConnectable={false}
          className={role ? 'handle-col is-lit' : 'handle-col handle-hidden'}
        />
      )}
    </div>
  );
}

function TableNodeComponent({ data }: NodeProps<TableFlowNode>) {
  const {
    table,
    isFocus,
    hasActiveTrace,
    allColumns,
    dimmed,
    expanded,
    totalTables,
    columnRoles,
    sizeBy,
    accentNorm,
    onSelectTable,
    onSelectColumn,
    onToggleExpand,
  } = data;

  const [filter, setFilter] = useState('');

  useEffect(() => {
    if (!expanded) setFilter('');
  }, [expanded]);

  const { schema, name } = splitTableId(table.id);
  const indexedCols = useMemo(() => indexTableColumns(table.columns), [table.columns]);
  const unresolvedCount = useMemo(
    () => table.columns.reduce((sum, col) => sum + (col.unresolved.length > 0 ? 1 : 0), 0),
    [table.columns],
  );
  const flags = useMemo(() => tableFlags(table.meta), [table.meta]);
  const hasFlag = flags.length > 0;
  const metaPills = useMemo(() => {
    const out: { label: string; isFlag: boolean; title: string }[] = [];
    for (const f of flags.slice(0, 1)) {
      out.push({ label: f, isFlag: true, title: `Flag: ${f}` });
    }
    const meta = table.meta;
    if (meta) {
      const preferred = meta[sizeBy];
      if (isMetaNumber(preferred)) {
        const label = formatMetaValue(preferred);
        out.push({ label, isFlag: false, title: `${sizeBy}: ${label}` });
      } else if (out.length === 0) {
        const firstNum = Object.entries(meta)
          .filter(([, v]) => isMetaNumber(v))
          .sort(([a], [b]) => a.localeCompare(b))[0];
        if (firstNum) {
          const label = formatMetaValue(firstNum[1]);
          out.push({ label, isFlag: false, title: `${firstNum[0]}: ${label}` });
        }
      }
    }
    return out;
  }, [table.meta, flags, sizeBy]);
  const headTitle = useMemo(() => {
    const lines = [table.id];
    if (table.file) lines.push(table.file);
    if (table.meta) {
      for (const [k, v] of Object.entries(table.meta).sort(([a], [b]) => a.localeCompare(b))) {
        lines.push(`${k}: ${formatMetaValue(v)}`);
      }
    }
    return lines.join('\n');
  }, [table.id, table.file, table.meta]);
  const accentStyle = useMemo<
    (CSSProperties & Record<'--accent-w' | '--accent-alpha', string>) | undefined
  >(() => {
    if (accentNorm === null) return undefined;
    const width = Math.round(20 + accentNorm * 212);
    const opacity = Number((0.4 + accentNorm * 0.6).toFixed(2));
    return {
      '--accent-w': `${width}px`,
      '--accent-alpha': String(opacity),
    };
  }, [accentNorm]);

  const colCount = indexedCols.length;
  let pinnedCols: IndexedColumn[];
  let restCols: IndexedColumn[];
  let showToggle: boolean;

  if (hasActiveTrace) {
    pinnedCols = indexedCols.filter((c) => columnRoles.has(c.handleKey));
    restCols = expanded ? indexedCols.filter((c) => !columnRoles.has(c.handleKey)) : [];
    showToggle = expanded || colCount > pinnedCols.length;
  } else {
    const limit = isFocus
      ? FOCUS_PREVIEW_LIMIT
      : totalTables > LARGE_GRAPH_THRESHOLD
        ? 0
        : NEIGHBOR_PREVIEW_LIMIT;
    pinnedCols = expanded ? [] : indexedCols.slice(0, limit);
    restCols = expanded ? indexedCols : [];
    showToggle = expanded || colCount > pinnedCols.length;
  }

  const showFilter = expanded && colCount > FILTER_COLUMN_THRESHOLD && restCols.length > 0;
  const trimmedFilter = showFilter ? filter.trim().toLowerCase() : '';
  const visibleRestCols = trimmedFilter
    ? restCols.filter((c) => c.lookupKey.includes(trimmedFilter))
    : restCols;

  const toggleLabel = expanded
    ? 'Show fewer'
    : hasActiveTrace && pinnedCols.length > 0
      ? `Show all ${colCount}`
      : `Show all ${colCount} column${colCount === 1 ? '' : 's'}`;

  const hasBody = colCount === 0 || pinnedCols.length > 0 || restCols.length > 0;

  return (
    <div
      className={[
        'tcard',
        isFocus ? 'is-focus' : '',
        dimmed ? 'is-dimmed' : '',
        table.error ? 'has-error' : '',
        hasFlag ? 'has-flag' : '',
        accentNorm !== null ? 'has-accent' : 'is-meta-missing',
      ]
        .filter(Boolean)
        .join(' ')}
      style={accentStyle}
    >
      <Handle
        type="target"
        position={Position.Left}
        id={TABLE_IN_HANDLE}
        isConnectable={false}
        className="handle-hidden handle-table"
      />
      <Handle
        type="source"
        position={Position.Right}
        id={TABLE_OUT_HANDLE}
        isConnectable={false}
        className="handle-hidden handle-table"
      />

      <button
        type="button"
        className="tcard-head nodrag"
        onClick={(e) => {
          e.stopPropagation();
          onSelectTable(table.id);
        }}
        title={headTitle}
      >
        <div className="tcard-head-top">
          <span className={`badge ${layerClass(table.layer)}`}>{table.layer}</span>
          {metaPills.length > 0 && (
            <span className="tcard-meta">
              {metaPills.map((p) => (
                <span
                  key={`${p.isFlag ? 'f' : 'n'}:${p.label}`}
                  className={`tcard-meta-pill tabular${p.isFlag ? ' is-flag' : ''}`}
                  title={p.title}
                >
                  {p.label}
                </span>
              ))}
            </span>
          )}
          <span className="tcard-counts tabular">
            {unresolvedCount > 0 && (
              <span
                className="pill-warn"
                title={`${unresolvedCount} unresolved column${unresolvedCount === 1 ? '' : 's'}`}
              >
                !{unresolvedCount}
              </span>
            )}
            <span>{colCount}</span>
          </span>
        </div>
        <div className="tcard-title mono">
          {schema && <span className="tbl-schema">{schema}.</span>}
          <span className="tbl-name">{name}</span>
        </div>
      </button>

      {table.error && (
        <div className="tcard-err" title={table.error}>
          {table.error}
        </div>
      )}

      {hasBody && (
        <div className={`tcard-cols${showToggle ? ' has-toggle' : ''}`}>
          {colCount === 0 ? (
            <div className="tcard-empty">No columns</div>
          ) : (
            <>
              {pinnedCols.map((entry) => (
                <ColumnRow
                  key={entry.index}
                  entry={entry}
                  tableId={table.id}
                  role={columnRoles.get(entry.handleKey)}
                  hasActiveTrace={hasActiveTrace}
                  allColumns={allColumns}
                  onSelectColumn={onSelectColumn}
                />
              ))}

              {showFilter && (
                <div className="tcard-filter nodrag nowheel">
                  <input
                    type="search"
                    className="tcard-filter-input nodrag nowheel"
                    placeholder="Filter columns…"
                    value={filter}
                    onChange={(e) => setFilter(e.target.value)}
                    onClick={(e) => e.stopPropagation()}
                    aria-label={`Filter columns in ${table.id}`}
                  />
                </div>
              )}

              {restCols.length > 0 && (
                <div className="tcard-scroll nodrag nowheel">
                  {visibleRestCols.length === 0 ? (
                    <div className="tcard-empty">No matching columns</div>
                  ) : (
                    visibleRestCols.map((entry) => (
                      <ColumnRow
                        key={entry.index}
                        entry={entry}
                        tableId={table.id}
                        role={columnRoles.get(entry.handleKey)}
                        hasActiveTrace={hasActiveTrace}
                        allColumns={allColumns}
                        onSelectColumn={onSelectColumn}
                      />
                    ))
                  )}
                </div>
              )}
            </>
          )}
        </div>
      )}

      {showToggle && (
        <button
          type="button"
          className="tcard-toggle nodrag"
          onClick={(e) => {
            e.stopPropagation();
            onToggleExpand(table.id);
          }}
        >
          {toggleLabel}
        </button>
      )}
    </div>
  );
}

export const TableNode = memo(TableNodeComponent);
