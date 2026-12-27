import { useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { useQuery } from '@tanstack/react-query';
import { useVirtualizer } from '@tanstack/react-virtual';
import { checkQueryOptions, optimizeQueryOptions, transpileQueryOptions } from '../queries';
import type { SqlResponse } from '../types';

const SQL_KEYWORDS = new Set([
  'ADD', 'ALL', 'ALTER', 'AND', 'AS', 'ASC', 'BETWEEN', 'BY', 'CASE', 'CAST',
  'COALESCE', 'CONCAT', 'COUNT', 'CREATE', 'CROSS', 'CUBE', 'CURRENT_DATE',
  'CURRENT_TIMESTAMP', 'DATE', 'DELETE', 'DESC', 'DISTINCT', 'DROP', 'ELSE',
  'END', 'EXCEPT', 'EXISTS', 'FALSE', 'FILTER', 'FIRST', 'FROM', 'FULL',
  'GROUP', 'HAVING', 'IF', 'ILIKE', 'IN', 'INNER', 'INSERT', 'INTERSECT',
  'INTO', 'IS', 'JOIN', 'LAST', 'LATERAL', 'LEFT', 'LIKE', 'LIMIT', 'MAX',
  'MERGE', 'MIN', 'NATURAL', 'NOT', 'NULL', 'NULLS', 'OFFSET', 'ON', 'OR',
  'ORDER', 'OUTER', 'OVER', 'PARTITION', 'QUALIFY', 'RANGE', 'REPLACE',
  'RIGHT', 'RLIKE', 'ROLLUP', 'ROW', 'ROWS', 'SELECT', 'SEMI', 'SET', 'SHOW',
  'SUM', 'TABLE', 'TABLESAMPLE', 'TEMP', 'TEMPORARY', 'THEN', 'TRUE',
  'UNBOUNDED', 'UNION', 'UPDATE', 'USING', 'VALUES', 'VIEW', 'WHEN', 'WHERE',
  'WINDOW', 'WITH',
]);

const TARGET_DIALECTS = [
  { value: '', label: 'Source' },
  { value: 'duckdb', label: 'DuckDB' },
  { value: 'postgres', label: 'PostgreSQL' },
  { value: 'snowflake', label: 'Snowflake' },
  { value: 'bigquery', label: 'BigQuery' },
  { value: 'tsql', label: 'T-SQL' },
  { value: 'trino', label: 'Trino' },
  { value: 'clickhouse', label: 'ClickHouse' },
];

type TokenKind = 'plain' | 'kw' | 'str' | 'num' | 'cmt';
type Token = { kind: TokenKind; text: string };

function tokenizeSqlLines(sql: string): Token[][] {
  const lines: Token[][] = [[]];
  const push = (kind: TokenKind, text: string) => {
    const parts = text.split('\n');
    for (let p = 0; p < parts.length; p++) {
      if (p > 0) lines.push([]);
      const part = parts[p];
      if (part.length === 0) continue;
      const line = lines[lines.length - 1];
      const last = line[line.length - 1];
      if (kind === 'plain' && last?.kind === 'plain') {
        last.text += part;
      } else {
        line.push({ kind, text: part });
      }
    }
  };

  let i = 0;
  const n = sql.length;
  while (i < n) {
    const ch = sql[i];
    const next = sql[i + 1];

    if (ch === '-' && next === '-') {
      let j = i + 2;
      while (j < n && sql[j] !== '\n') j++;
      push('cmt', sql.slice(i, j));
      i = j;
      continue;
    }

    if (ch === '/' && next === '*') {
      let j = i + 2;
      while (j < n && !(sql[j] === '*' && sql[j + 1] === '/')) j++;
      j = Math.min(n, j + 2);
      push('cmt', sql.slice(i, j));
      i = j;
      continue;
    }

    if (ch === "'" || ch === '`') {
      let j = i + 1;
      while (j < n) {
        if (sql[j] === '\\') {
          j += 2;
          continue;
        }
        if (sql[j] === ch) {
          if (ch === "'" && sql[j + 1] === "'") {
            j += 2;
            continue;
          }
          j++;
          break;
        }
        j++;
      }
      push('str', sql.slice(i, Math.min(n, j)));
      i = Math.min(n, j);
      continue;
    }

    if (ch >= '0' && ch <= '9') {
      let j = i + 1;
      while (j < n && ((sql[j] >= '0' && sql[j] <= '9') || sql[j] === '.')) j++;
      push('num', sql.slice(i, j));
      i = j;
      continue;
    }

    if ((ch >= 'A' && ch <= 'Z') || (ch >= 'a' && ch <= 'z') || ch === '_') {
      let j = i + 1;
      while (
        j < n &&
        ((sql[j] >= 'A' && sql[j] <= 'Z') ||
          (sql[j] >= 'a' && sql[j] <= 'z') ||
          (sql[j] >= '0' && sql[j] <= '9') ||
          sql[j] === '_')
      ) {
        j++;
      }
      const word = sql.slice(i, j);
      push(SQL_KEYWORDS.has(word.toUpperCase()) ? 'kw' : 'plain', word);
      i = j;
      continue;
    }

    let j = i + 1;
    while (j < n) {
      const c = sql[j];
      if (
        (c === '-' && sql[j + 1] === '-') ||
        (c === '/' && sql[j + 1] === '*') ||
        c === "'" ||
        c === '`' ||
        (c >= '0' && c <= '9') ||
        (c >= 'A' && c <= 'Z') ||
        (c >= 'a' && c <= 'z') ||
        c === '_'
      ) {
        break;
      }
      j++;
    }
    push('plain', sql.slice(i, j));
    i = j;
  }

  return lines;
}

const VIRTUAL_THRESHOLD = 250;
const LINE_HEIGHT = 18;
const TEXT_ENCODER = new TextEncoder();

function buildLineByteStarts(sql: string): number[] {
  const starts = [0];
  let byteOffset = 0;
  for (const part of sql.split('\n')) {
    byteOffset += TEXT_ENCODER.encode(part).length + 1;
    starts.push(byteOffset);
  }
  return starts;
}

function byteOffsetToLine(starts: number[], offset: number): number {
  let lo = 0;
  let hi = starts.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (starts[mid] <= offset) lo = mid;
    else hi = mid - 1;
  }
  return lo + 1;
}

type SqlMode = 'source' | 'format' | 'optimize';

interface SqlPanelProps {
  tableId: string | null;
  layer: string | null;
  sqlData: SqlResponse | null;
  tableError: string | null;
  loading: boolean;
  error: string | null;
  highlightLine?: number | null;
  onHighlightLineChange?: (line: number | null) => void;
  activeTab: 'sql' | 'impact';
  onTabChange: (tab: 'sql' | 'impact') => void;
  onClose: () => void;
}

export function SqlPanel({
  tableId,
  layer,
  sqlData,
  tableError,
  loading,
  error,
  highlightLine = null,
  onHighlightLineChange,
  activeTab,
  onTabChange,
  onClose,
}: SqlPanelProps) {
  const [copied, setCopied] = useState(false);
  const [wrap, setWrap] = useState(true);
  const [targetDialect, setTargetDialect] = useState('');
  const [sqlMode, setSqlMode] = useState<SqlMode>('source');
  const [checkEnabled, setCheckEnabled] = useState(false);
  const [findOpen, setFindOpen] = useState(false);
  const [findQuery, setFindQuery] = useState('');
  const [findIdx, setFindIdx] = useState(0);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const findInputRef = useRef<HTMLInputElement | null>(null);
  const lineRefs = useRef<Map<number, HTMLDivElement>>(new Map());

  const rawSql = sqlData?.sql ?? '';

  const lineByteStarts = useMemo(() => buildLineByteStarts(rawSql), [rawSql]);

  const transpileQuery = useQuery({
    ...transpileQueryOptions(rawSql, targetDialect, 'databricks', true),
    enabled: Boolean(rawSql && targetDialect),
  });

  const formatQuery = useQuery({
    ...transpileQueryOptions(rawSql, 'databricks', 'databricks', true),
    enabled: Boolean(rawSql && !targetDialect && sqlMode === 'format'),
  });

  const optimizeQuery = useQuery({
    ...optimizeQueryOptions(rawSql, 'databricks', true),
    enabled: Boolean(rawSql && !targetDialect && sqlMode === 'optimize'),
  });

  const checkQuery = useQuery({
    ...checkQueryOptions(rawSql, 'databricks'),
    enabled: Boolean(rawSql && checkEnabled),
  });

  const displayedSql = useMemo(() => {
    if (!rawSql) return '';
    if (targetDialect && transpileQuery.data) {
      return transpileQuery.data.statements.join(';\n\n');
    }
    if (!targetDialect && sqlMode === 'format' && formatQuery.data) {
      return formatQuery.data.statements.join(';\n\n');
    }
    if (!targetDialect && sqlMode === 'optimize' && optimizeQuery.data) {
      return optimizeQuery.data.sql;
    }
    return rawSql;
  }, [rawSql, targetDialect, sqlMode, transpileQuery.data, formatQuery.data, optimizeQuery.data]);

  const rawLines = useMemo(() => (displayedSql ? displayedSql.split('\n') : []), [displayedSql]);

  const lines = useMemo(
    () => (displayedSql ? tokenizeSqlLines(displayedSql) : []),
    [displayedSql],
  );

  const matchLines = useMemo(() => {
    const q = findQuery.trim().toLowerCase();
    if (!findOpen || !q) return [] as number[];
    const found: number[] = [];
    for (let i = 0; i < rawLines.length; i++) {
      if (rawLines[i].toLowerCase().includes(q)) found.push(i + 1);
    }
    return found;
  }, [findOpen, findQuery, rawLines]);

  const matchSet = useMemo(() => new Set(matchLines), [matchLines]);
  const safeFindIdx = matchLines.length > 0 ? Math.min(findIdx, matchLines.length - 1) : 0;
  const currentMatchLine = matchLines[safeFindIdx] ?? null;

  useEffect(() => {
    setFindIdx(0);
  }, [findQuery, displayedSql]);

  useEffect(() => {
    if (findOpen) {
      const t = window.setTimeout(() => findInputRef.current?.focus(), 0);
      return () => window.clearTimeout(t);
    }
  }, [findOpen]);

  const useVirtual = !wrap && lines.length > VIRTUAL_THRESHOLD;
  const virtualizer = useVirtualizer({
    count: useVirtual ? lines.length : 0,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => LINE_HEIGHT,
    overscan: 30,
  });

  const scrollTargetLine = currentMatchLine ?? highlightLine;

  useEffect(() => {
    if (!scrollTargetLine || lines.length === 0) return;
    const clamped = Math.max(1, Math.min(lines.length, scrollTargetLine));
    if (useVirtual) {
      virtualizer.scrollToIndex(clamped - 1, { align: 'center' });
    } else {
      const el = lineRefs.current.get(clamped);
      if (el) {
        el.scrollIntoView({ block: 'center', behavior: 'smooth' });
      }
    }
  }, [scrollTargetLine, useVirtual, lines.length, virtualizer]);

  const handleCopy = async () => {
    if (!displayedSql) return;
    try {
      await navigator.clipboard.writeText(displayedSql);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1400);
    } catch {
      setCopied(false);
    }
  };

  const handleStepMatch = (delta: number) => {
    if (matchLines.length === 0) return;
    setFindIdx((i) => (i + delta + matchLines.length) % matchLines.length);
  };

  const renderLine = (tokens: Token[], idx: number, style?: CSSProperties) => {
    const lineNum = idx + 1;
    const isHighlighted = highlightLine === lineNum;
    const isMatch = matchSet.has(lineNum);
    const isCurrentMatch = currentMatchLine === lineNum;
    const cls = [
      'sql-line',
      isHighlighted ? 'is-highlighted' : '',
      isMatch ? 'is-match' : '',
      isCurrentMatch ? 'is-match-current' : '',
    ]
      .filter(Boolean)
      .join(' ');
    return (
      <div
        key={idx}
        ref={
          useVirtual
            ? undefined
            : (el) => {
                if (el) lineRefs.current.set(lineNum, el);
                else lineRefs.current.delete(lineNum);
              }
        }
        className={cls}
        style={style}
      >
        <span className="sql-ln tabular">{lineNum}</span>
        <span className="sql-src">
          {tokens.length === 0
            ? ' '
            : tokens.map((tok, ti) =>
                tok.kind === 'plain' ? (
                  tok.text
                ) : (
                  <span key={ti} className={`tok-${tok.kind}`}>
                    {tok.text}
                  </span>
                ),
              )}
        </span>
      </div>
    );
  };

  const activeToolStatus = targetDialect
    ? transpileQuery.isFetching
      ? 'transpiling…'
      : ''
    : sqlMode === 'format' && formatQuery.isFetching
      ? 'formatting…'
      : sqlMode === 'optimize' && optimizeQuery.isFetching
        ? 'optimizing…'
        : '';

  const toolError =
    targetDialect && transpileQuery.isError
      ? `Transpile error: ${transpileQuery.error instanceof Error ? transpileQuery.error.message : 'failed'}`
      : !targetDialect && sqlMode === 'format' && formatQuery.isError
        ? `Format error: ${formatQuery.error instanceof Error ? formatQuery.error.message : 'failed'}`
        : !targetDialect && sqlMode === 'optimize' && optimizeQuery.isError
          ? `Optimize error: ${optimizeQuery.error instanceof Error ? optimizeQuery.error.message : 'failed'}`
          : null;

  return (
    <aside className="pane pane-right" aria-label="SQL definition">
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
          <div className="sql-actions">
            {rawSql && (
              <>
                <button
                  type="button"
                  className={`btn-quiet${findOpen ? ' is-active' : ''}`}
                  aria-pressed={findOpen}
                  onClick={() => setFindOpen((o) => !o)}
                  title="Find in SQL"
                >
                  Find
                </button>
                <button
                  type="button"
                  className={`btn-quiet${wrap ? ' is-active' : ''}`}
                  aria-pressed={wrap}
                  onClick={() => setWrap((w) => !w)}
                >
                  {wrap ? 'Wrap' : 'No wrap'}
                </button>
                <button type="button" className="btn-quiet" onClick={() => void handleCopy()}>
                  {copied ? 'Copied' : 'Copy'}
                </button>
              </>
            )}
            <button type="button" className="btn-quiet" onClick={onClose} title="Hide inspector">
              Hide
            </button>
          </div>
        </div>
        {sqlData?.file && (
          <div className="sql-file mono" title={sqlData.file}>
            {sqlData.file}
          </div>
        )}
        {rawSql && (
          <div className="sql-tools">
            <select
              className="sql-select"
              aria-label="Transpile target dialect"
              value={targetDialect}
              onChange={(e) => {
                setTargetDialect(e.target.value);
                if (e.target.value) setSqlMode('source');
              }}
            >
              {TARGET_DIALECTS.map((d) => (
                <option key={d.value || 'source'} value={d.value}>
                  {d.value ? `→ ${d.label}` : 'Source SQL'}
                </option>
              ))}
            </select>
            <button
              type="button"
              className={`btn-quiet${!targetDialect && sqlMode === 'format' ? ' is-active' : ''}`}
              aria-pressed={!targetDialect && sqlMode === 'format'}
              onClick={() => {
                setTargetDialect('');
                setSqlMode((m) => (m === 'format' ? 'source' : 'format'));
              }}
              title="Pretty-print SQL"
            >
              Format
            </button>
            <button
              type="button"
              className={`btn-quiet${!targetDialect && sqlMode === 'optimize' ? ' is-active' : ''}`}
              aria-pressed={!targetDialect && sqlMode === 'optimize'}
              onClick={() => {
                setTargetDialect('');
                setSqlMode((m) => (m === 'optimize' ? 'source' : 'optimize'));
              }}
              title="Optimize SQL using folder table schemas"
            >
              Optimize
            </button>
            <button
              type="button"
              className={`btn-quiet${checkEnabled ? ' is-active' : ''}`}
              aria-pressed={checkEnabled}
              onClick={() => setCheckEnabled((on) => !on)}
            >
              {checkQuery.isFetching ? 'Checking…' : 'Check'}
            </button>
            {activeToolStatus && <span className="sql-tool-status mono">{activeToolStatus}</span>}
          </div>
        )}
        {findOpen && rawSql && (
          <div className="sql-find-bar">
            <input
              ref={findInputRef}
              type="search"
              className="sql-find-input"
              placeholder="Find in SQL…"
              value={findQuery}
              onChange={(e) => setFindQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Escape') {
                  e.preventDefault();
                  setFindOpen(false);
                } else if (e.key === 'Enter') {
                  e.preventDefault();
                  handleStepMatch(e.shiftKey ? -1 : 1);
                }
              }}
            />
            <span className="sql-find-count tabular mono">
              {matchLines.length === 0 ? '0' : `${safeFindIdx + 1}/${matchLines.length}`}
            </span>
            <button
              type="button"
              className="btn-quiet"
              disabled={matchLines.length === 0}
              onClick={() => handleStepMatch(-1)}
              aria-label="Previous match"
            >
              ↑
            </button>
            <button
              type="button"
              className="btn-quiet"
              disabled={matchLines.length === 0}
              onClick={() => handleStepMatch(1)}
              aria-label="Next match"
            >
              ↓
            </button>
          </div>
        )}
      </div>

      {tableError && (
        <div className="sql-error-banner" role="alert">
          {tableError}
        </div>
      )}

      {toolError && (
        <div className="sql-error-banner" role="alert">
          {toolError}
        </div>
      )}

      {checkEnabled && checkQuery.data && (
        <div
          className={`sql-check-banner${checkQuery.data.ok ? ' is-ok' : ' is-warn'}`}
          role="status"
        >
          {checkQuery.data.diagnostics.length === 0 ? (
            <span>No schema issues found.</span>
          ) : (
            <ul className="sql-diag-list">
              {checkQuery.data.diagnostics.slice(0, 6).map((d, idx) => {
                const line = byteOffsetToLine(lineByteStarts, d.start);
                return (
                  <li key={idx} className="sql-diag-item">
                    <button
                      type="button"
                      className="sql-diag-btn"
                      onClick={() => {
                        setTargetDialect('');
                        setSqlMode('source');
                        onHighlightLineChange?.(line);
                      }}
                      title={`Jump to line ${line}`}
                    >
                      <span className="mono sql-diag-line tabular">L{line}</span>{' '}
                      <span className="mono sql-diag-kind">{d.kind}</span> {d.message}
                      {d.snippet && <code className="mono sql-diag-snip"> ({d.snippet})</code>}
                      {d.suggestions && d.suggestions.length > 0 && (
                        <span className="sql-diag-sug"> — did you mean {d.suggestions.join(', ')}?</span>
                      )}
                    </button>
                  </li>
                );
              })}
              {checkQuery.data.diagnostics.length > 6 && (
                <li className="sql-diag-more">
                  +{checkQuery.data.diagnostics.length - 6} more diagnostics
                </li>
              )}
            </ul>
          )}
        </div>
      )}

      <div ref={scrollRef} className="sql-body">
        {!tableId && <div className="pane-state">Select a table to inspect its SQL.</div>}
        {tableId && loading && <div className="pane-state">Loading SQL...</div>}
        {tableId && !loading && layer === 'source' && !rawSql && !error && (
          <div className="pane-state">Source table — no SQL file in this folder.</div>
        )}
        {tableId && !loading && error && (
          <div className="pane-state is-error">{error}</div>
        )}
        {tableId && !loading && !error && displayedSql && (
          <pre className={`sql-code mono${wrap ? '' : ' is-nowrap'}`}>
            {useVirtual ? (
              <code
                style={{
                  display: 'block',
                  position: 'relative',
                  height: virtualizer.getTotalSize(),
                }}
              >
                {virtualizer.getVirtualItems().map((vItem) =>
                  renderLine(lines[vItem.index], vItem.index, {
                    position: 'absolute',
                    top: 0,
                    left: 0,
                    width: '100%',
                    height: `${vItem.size}px`,
                    transform: `translateY(${vItem.start}px)`,
                  }),
                )}
              </code>
            ) : (
              <code>{lines.map((tokens, idx) => renderLine(tokens, idx))}</code>
            )}
          </pre>
        )}
      </div>
    </aside>
  );
}
