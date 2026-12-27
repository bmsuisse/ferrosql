import { useQuery } from '@tanstack/react-query';
import { impactQueryOptions } from '../queries';
import type { TraceResponse, TransformKind } from '../types';

interface TracePanelProps {
  table: string;
  column: string;
  trace: TraceResponse | null;
  loading: boolean;
  error: string | null;
  onSelectTable: (tableId: string) => void;
  onClose: () => void;
}

function KindBadge({ kind }: { kind: TransformKind }) {
  return <span className={`tkind tkind-${kind}`}>{kind}</span>;
}

export function TracePanel({
  table,
  column,
  trace,
  loading,
  error,
  onSelectTable,
  onClose,
}: TracePanelProps) {
  const { data: impact } = useQuery(impactQueryOptions(table, column, 16));

  return (
    <aside className="pane pane-right" aria-label="Column trace">
      <div className="pane-head sql-head">
        <div className="pane-title-row">
          <h2 className="sub">Trace</h2>
          <button
            type="button"
            className="btn-quiet"
            onClick={onClose}
            title="Close column trace"
          >
            Close
          </button>
        </div>
        <div className="sql-file mono" title={`${table}.${column}`}>
          {table}.{column}
        </div>
      </div>

      {trace?.truncated && (
        <div className="trace-warn" role="status">
          Trace capped (expression length, depth, or step limit reached).
        </div>
      )}

      <div className="trace-body">
        {loading && <div className="pane-state">Tracing column...</div>}
        {!loading && error && <div className="pane-state is-error">{error}</div>}

        {!loading && !error && trace && (
          <>
            <div className="trace-section-label">
              Upstream chain ({trace.steps.length})
            </div>
            <ol className="trace-list">
              {trace.steps.map((step, idx) => (
                <li
                  key={`${step.table}.${step.column}.${idx}`}
                  className={`trace-step tkind-border-${step.kind}`}
                >
                  <div className="trace-step-head">
                    <button
                      type="button"
                      className="trace-col-link mono"
                      onClick={() => onSelectTable(step.table)}
                      title={`Focus ${step.table}`}
                    >
                      {step.table}.{step.column}
                    </button>
                    <KindBadge kind={step.kind} />
                  </div>

                  {step.expression ? (
                    <code className="trace-expr mono">
                      {step.expression}
                      {step.truncated ? '…' : ''}
                    </code>
                  ) : (
                    <span className="trace-muted mono">
                      {step.file ? 'no expression' : 'source column'}
                    </span>
                  )}

                  {step.counts_rows_of && (
                    <div className="trace-file mono">
                      counts rows of {step.counts_rows_of.join(', ')}
                    </div>
                  )}

                  {step.clauses?.map((clause) => (
                    <code key={clause} className="trace-expr mono">
                      {clause}
                    </code>
                  ))}

                  {step.branches?.map((branch, branchIdx) => (
                    <div key={branchIdx} className="trace-inner-item">
                      <div className="trace-inner-name mono">
                        branch from {branch.from.join(', ') || 'no table'}
                      </div>
                      {[branch.expression, ...(branch.clauses ?? [])].map((line, lineIdx) => (
                        <code key={lineIdx} className="trace-expr mono">
                          {line}
                        </code>
                      ))}
                    </div>
                  ))}

                  {step.file && (
                    <div className="trace-file mono" title={step.file}>
                      {step.file}
                    </div>
                  )}

                  {step.unresolved && step.unresolved.length > 0 && (
                    <div className="trace-unresolved">
                      {step.unresolved.join(' · ')}
                    </div>
                  )}

                  {step.inner_steps && step.inner_steps.length > 1 && (
                    <details className="trace-inner">
                      <summary>
                        {step.inner_steps.length} steps in file
                      </summary>
                      <ul className="trace-inner-list">
                        {step.inner_steps.map((inner, innerIdx) => (
                          <li key={`${inner.name}.${innerIdx}`} className="trace-inner-item">
                            <div className="trace-step-head">
                              <span className="trace-inner-name mono">{inner.name}</span>
                              <KindBadge kind={inner.kind} />
                            </div>
                            <code className="trace-expr mono">
                              {inner.expression}
                              {inner.truncated ? '…' : ''}
                            </code>
                          </li>
                        ))}
                      </ul>
                    </details>
                  )}
                </li>
              ))}
            </ol>

            {trace.used_by.length > 0 && (
              <>
                <div className="trace-section-label">
                  Used in filters and joins ({trace.used_by.length})
                </div>
                <ul className="trace-list">
                  {trace.used_by.map((use, idx) => (
                    <li key={`${use.table}.${use.clause}.${idx}`} className="trace-step">
                      <div className="trace-step-head">
                        <button
                          type="button"
                          className="trace-col-link mono"
                          onClick={() => onSelectTable(use.table)}
                          title={`Focus ${use.table}`}
                        >
                          {use.table}
                        </button>
                        <span className="trace-muted mono">{use.clause}</span>
                      </div>
                      <code className="trace-expr mono">{use.expression}</code>
                      <div className="trace-file mono" title={use.file}>
                        {use.file}
                      </div>
                    </li>
                  ))}
                </ul>
              </>
            )}

            {trace.used_by_unknown && (
              <>
                <div className="trace-section-label">
                  Cannot be determined ({trace.used_by_unknown.length})
                </div>
                <ul className="trace-list">
                  {trace.used_by_unknown.map((use, idx) => (
                    <li key={`${use.table}.${idx}`} className="trace-step">
                      <div className="trace-file mono" title={use.file}>
                        {use.file}
                      </div>
                      {use.expression && (
                        <code className="trace-expr mono">{use.expression}</code>
                      )}
                      <div className="trace-unresolved">{use.reason}</div>
                    </li>
                  ))}
                </ul>
              </>
            )}

            {impact &&
              (impact.affected_tables.length > 0 ||
                (impact.affected_columns?.length ?? 0) > 0) && (
                <>
                  <div className="trace-section-label">
                    Downstream blast radius ({impact.affected_tables.length} tables
                    {impact.affected_columns && impact.affected_columns.length > 0
                      ? `, ${impact.affected_columns.length} cols`
                      : ''}
                    )
                  </div>
                  <div className="impact-chips">
                    {impact.affected_tables.slice(0, 12).map((t) => (
                      <button
                        key={t.id}
                        type="button"
                        className="impact-chip mono"
                        onClick={() => onSelectTable(t.id)}
                        title={`Hop ${t.depth} · ${t.layer}`}
                      >
                        <span className="impact-hop tabular">{t.depth}</span>
                        {t.id}
                      </button>
                    ))}
                    {impact.affected_tables.length > 12 && (
                      <span className="trace-muted mono">
                        +{impact.affected_tables.length - 12} more
                      </span>
                    )}
                  </div>
                </>
              )}

            {trace.consumers.length > 0 && (
              <>
                <div className="trace-section-label">
                  Direct consumers ({trace.consumers.length})
                </div>
                <ul className="trace-list">
                  {trace.consumers.map((consumer, idx) => (
                    <li
                      key={`${consumer.table}.${consumer.column}.${idx}`}
                      className={`trace-step tkind-border-${consumer.kind}`}
                    >
                      <div className="trace-step-head">
                        <button
                          type="button"
                          className="trace-col-link mono"
                          onClick={() => onSelectTable(consumer.table)}
                          title={`Focus ${consumer.table}`}
                        >
                          {consumer.table}.{consumer.column}
                        </button>
                        <KindBadge kind={consumer.kind} />
                      </div>
                      {consumer.expression && (
                        <code className="trace-expr mono">
                          {consumer.expression}
                          {consumer.truncated ? '…' : ''}
                        </code>
                      )}
                      {consumer.file && (
                        <div className="trace-file mono" title={consumer.file}>
                          {consumer.file}
                        </div>
                      )}
                    </li>
                  ))}
                </ul>
              </>
            )}
          </>
        )}
      </div>
    </aside>
  );
}
