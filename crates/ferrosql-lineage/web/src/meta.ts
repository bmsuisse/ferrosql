import type { MetaKind, MetaValue, TableMeta } from './types';

export function isMetaNumber(
  v: MetaValue | undefined,
): v is { value: number; unit: MetaKind } {
  return (
    typeof v === 'object' &&
    v !== null &&
    typeof v.value === 'number' &&
    Number.isFinite(v.value)
  );
}

export function isMetaFlag(v: MetaValue | undefined): v is true {
  return v === true;
}

export function numericMetaKeys(metas: (TableMeta | undefined)[]): string[] {
  const keys = new Set<string>();
  for (const meta of metas) {
    if (!meta) continue;
    for (const [k, v] of Object.entries(meta)) {
      if (isMetaNumber(v)) keys.add(k);
    }
  }
  return Array.from(keys).sort();
}

export function tableFlags(meta: TableMeta | undefined): string[] {
  if (!meta) return [];
  return Object.entries(meta)
    .filter(([, v]) => isMetaFlag(v))
    .map(([k]) => k)
    .sort();
}

function fmtNum(n: number): string {
  const abs = Math.abs(n);
  if (abs >= 100) return Math.round(n).toLocaleString();
  if (abs >= 10) return Number(n.toFixed(1)).toString();
  return Number(n.toFixed(2)).toString();
}

export function formatMetaValue(v: MetaValue): string {
  if (isMetaFlag(v)) return 'flag';
  if (typeof v === 'boolean') return String(v);
  if (typeof v === 'string') return v;
  const { value, unit } = v;
  if (unit === 'bytes') {
    const units = ['B', 'KB', 'MB', 'GB', 'TB'] as const;
    let cur = value;
    let i = 0;
    while (Math.abs(cur) >= 1024 && i < units.length - 1) {
      cur /= 1024;
      i++;
    }
    return `${fmtNum(cur)} ${units[i]}`;
  }
  if (unit === 'duration') {
    const abs = Math.abs(value);
    if (abs >= 3_600_000) return `${fmtNum(value / 3_600_000)} h`;
    if (abs >= 60_000) return `${fmtNum(value / 60_000)} m`;
    if (abs >= 1_000) return `${fmtNum(value / 1_000)} s`;
    return `${fmtNum(value)} ms`;
  }
  const abs = Math.abs(value);
  if (abs >= 1_000_000_000) return `${fmtNum(value / 1_000_000_000)}B`;
  if (abs >= 1_000_000) return `${fmtNum(value / 1_000_000)}M`;
  if (abs >= 1_000) return `${fmtNum(value / 1_000)}K`;
  return fmtNum(value);
}

export function sizeByLabel(key: string): string {
  if (key === 'connections') return 'Connections';
  if (key === 'columns') return 'Columns';
  return key;
}

export function sizeMetricValue(
  sizeBy: string,
  connections: number,
  columns: number,
  meta: TableMeta | undefined,
): number | null {
  if (sizeBy === 'connections') return connections;
  if (sizeBy === 'columns') return columns;
  const v = meta?.[sizeBy];
  return isMetaNumber(v) ? Math.max(0, v.value) : null;
}

export function computeLogNorm(values: (number | null)[]): (number | null)[] {
  let minLog = Infinity;
  let maxLog = -Infinity;
  for (const v of values) {
    if (v === null) continue;
    const lv = Math.log1p(Math.max(0, v));
    if (lv < minLog) minLog = lv;
    if (lv > maxLog) maxLog = lv;
  }
  if (!Number.isFinite(minLog)) return values.map(() => null);
  const span = maxLog - minLog;
  return values.map((v) => {
    if (v === null) return null;
    if (span <= 0) return 0.65;
    return (Math.log1p(Math.max(0, v)) - minLog) / span;
  });
}
