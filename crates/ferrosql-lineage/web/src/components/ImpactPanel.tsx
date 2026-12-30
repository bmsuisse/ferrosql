import { useMemo } from 'react';
import { useQuery } from '@tanstack/react-query';
import { layerClass } from '../lineage';
import { impactQueryOptions } from '../queries';

interface ImpactPanelProps {
  tableId: string | null;
  activeTab: 'sql' | 'impact';
  onTabChange: (tab: 'sql' | 'impact') => void;
  onSelectTable: (tableId: string) => void;
  onPrefetch?: (tableId: string, isSource: boolean) => void;
  onExpandDown: (maxDepth: number) => void;
  onClose: () => void;
}

export function ImpactPanel({
  tableId,
  activeTab,
  onTabChange,
  onSelectTable,
  onPrefetch,
  onExpandDown,
  onClose,
}: ImpactPanelProps) {
  const { data: impact, isLoading, isError, error } = useQuery({
    ...impactQueryOptions(tableId ?? '', null, 16),
    enabled: Boolean(tableId),
  });

  const { groups, maxDepth, layerCounts } = useMemo(() => {
    const byHop = new Map<number, { id: string; layer: string; file?: string | null }[]>();
    const layers = new Map<string, number>();
    let max = 0;
    for (const t of impact?.affected_tables ?? []) {
      if (t.depth > max) max = t.depth;
      const list = byHop.get(t.depth) ?? [];
      list.push(t);
      byHop.set(t.depth, list);
      layers.set(t.layer, (layers.get(t.layer) ?? 0) + 1);
    }
    const sortedGroups = [...byHop.entries()]
      .sort((a, b) => a[0] - b[0])
      .map(([depth, items]) => ({
        depth,
        items: items.sort((a, b) => a.id.localeCompare(b.id)),
      }));
    const sortedLayers = [...layers.entries()].sort((a, b) => b[1] - a[1]);
    return { groups: sortedGroups, maxDepth: max, layerCounts: sortedLayers };
  }, [impact]);

  return (
    <aside className="pane pane-right" aria-label="Downstream impact">
      <div className="pane-head sql-head">
        <div className="pane-title-row">
          <div className="pane-tabs" role="tablist" aria-label="Inspector tab">
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === 'sql'}
              className={`pane-tab${activeTab === 'sql' ? ' is-on' : ''}`}
              onClick={() => onTabChange('sql')}
            >
              SQL
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === 'impact'}
              className={`pane-tab${activeTab === 'impact' ? ' is-on' : ''}`}
              onClick={() => onTabChange('impact')}
            >
              Impact
            </button>
          </div>
          <button type="button" className="btn-quiet" onClick={onClose} title="Hide inspector">
            Hide
          </button>
        </div>
        {tableId && (
          <div className="sql-file mono" title={tableId}>
            {tableId}
          </div>
        )}
      </div>

      <div className="trace-body">
        {!tableId && <div className="pane-state">Select a table to inspect its downstream impact.</div>}
        {tableId && isLoading && <div className="pane-state">Computing downstream impact…</div>}
        {tableId && !isLoading && isError && (
          <div className="pane-state is-error">
            {error instanceof Error ? error.message : 'Failed to load impact'}
          </div>
        )}
        {tableId && !isLoading && !isError && impact && (
          <>
            {impact.used_by_unknown && (
              <>
                <div className="trace-section-label">
                  May also depend on it ({impact.total_used_by_unknown})
                </div>
                <div className="impact-chips">
                  {impact.used_by_unknown.map((use) => (
                    <button
                      key={`${use.table}:${use.file}:${use.cell}:${use.reason}`}
                      type="button"
                      className="impact-chip mono"
                      title={use.reason}
                      disabled={!use.table}
                      onClick={() => onSelectTable(use.table)}
                    >
                      {use.table || `${use.file}${use.cell ? ` cell ${use.cell}` : ''}`}
                    </button>
                  ))}
                </div>
              </>
            )}
            {impact.used_by?.some((use) => use.clause === 'notebook') && (
              <>
                <div className="trace-section-label">Read by notebooks</div>
                <ul className="trace-list">
                  {impact.used_by
                    .filter((use) => use.clause === 'notebook')
                    .map((use, idx) => (
                      <li key={`${use.file}:${use.cell}:${idx}`} className="trace-step">
                        <div className="trace-file mono" title={use.file}>
                          {use.file} cell {use.cell}
                        </div>
                        <code className="trace-expr mono">{use.expression}</code>
                      </li>
                    ))}
                </ul>
              </>
            )}
            {impact.coverage.notebooks_unresolved > 0 && (
              <div className="pane-state">
                SQL is built at runtime, or not followed, in {impact.coverage.notebooks_unresolved}{' '}
                notebook(s).
              </div>
            )}
            {impact.coverage.notebooks_not_read > 0 && (
              <div className="pane-state">
                {impact.coverage.notebooks_not_read} notebook(s) could not be read.
              </div>
            )}
            {impact.total_tables === 0 ? (
              <div className="pane-state">
                {impact.coverage.complete && impact.total_used_by === 0
                  ? 'Leaf table — no downstream dependents.'
                  : impact.total_used_by
                    ? 'No linked downstream tables, but it is read elsewhere.'
                    : 'No linked downstream tables, but the scan is incomplete: something may still read it.'}
              </div>
            ) : (
              <>
                <div className="impact-summary">
                  <div className="impact-stat">
                    <span className="impact-stat-val tabular">
                      {impact.total_tables}
                    </span>
                    <span className="impact-stat-lbl">affected</span>
                  </div>
                  <div className="impact-stat">
                    <span className="impact-stat-val tabular">{maxDepth}</span>
                    <span className="impact-stat-lbl">max hop{maxDepth === 1 ? '' : 's'}</span>
                  </div>
                  <button
                    type="button"
                    className="btn-quiet impact-expand-btn"
                    onClick={() => onExpandDown(maxDepth)}
                    title="Increase graph Down depth to show impacted tables"
                  >
                    Expand graph
                  </button>
                </div>

                {layerCounts.length > 0 && (
                  <div className="impact-layers">
                    {layerCounts.map(([layer, count]) => (
                      <span key={layer} className="impact-layer-item">
                        <span className={`badge ${layerClass(layer)}`}>{layer}</span>
                        <span className="tabular impact-layer-count">{count}</span>
                      </span>
                    ))}
                  </div>
                )}

                {impact.truncated && (
                  <div className="trace-warn" role="status">
                    {impact.affected_tables.length < impact.total_tables
                      ? `Showing the first ${impact.affected_tables.length} of ${impact.total_tables} affected tables.`
                      : impact.next_offset
                        ? 'Not every entry is shown.'
                        : 'Impact list truncated by depth limit.'}
                  </div>
                )}

                {groups.map((group) => (
                  <div key={group.depth} className="impact-group">
                    <div className="trace-section-label">
                      Hop {group.depth} ({group.items.length})
                    </div>
                    <div className="impact-chips">
                      {group.items.map((item) => (
                        <button
                          key={item.id}
                          type="button"
                          className="impact-chip mono"
                          title={item.file ?? item.layer}
                          onMouseEnter={() => onPrefetch?.(item.id, item.layer === 'source')}
                          onClick={() => onSelectTable(item.id)}
                        >
                          <span className={`badge ${layerClass(item.layer)}`}>{item.layer}</span>
                          {item.id}
                        </button>
                      ))}
                    </div>
                  </div>
                ))}
              </>
            )}
          </>
        )}
      </div>
    </aside>
  );
}
