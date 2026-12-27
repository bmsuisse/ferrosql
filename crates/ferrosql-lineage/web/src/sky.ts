// Adapted from run-sky.js
// Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

import type { TableMeta } from './types';

export const SKY_LIGHT = {
  star: '230,236,255',
  dim: '206,214,232',
  green: '118,185,0',
  t5: '187,220,128',
  t7: '214,234,178',
  t9: '241,248,230',
  warm: '255,176,74',
  fail: '230,54,78',
  ice: '122,182,255',
} as const;

export type SpriteName = 'dim' | 'star' | 'ice' | 'pass' | 'sage' | 'hot' | 'warm' | 'fail';

const SPRITE_SPECS: Record<SpriteName, { rim: string; core?: string }> = {
  dim: { rim: SKY_LIGHT.dim },
  star: { rim: SKY_LIGHT.star },
  ice: { rim: SKY_LIGHT.ice, core: '218,235,255' },
  pass: { rim: SKY_LIGHT.green, core: SKY_LIGHT.t5 },
  sage: { rim: SKY_LIGHT.t5, core: SKY_LIGHT.t7 },
  hot: { rim: SKY_LIGHT.t7, core: SKY_LIGHT.t9 },
  warm: { rim: SKY_LIGHT.warm, core: '255,236,198' },
  fail: { rim: SKY_LIGHT.fail, core: '255,190,194' },
};

const CANONICAL_LAYERS = ['source', 'bronze', 'silver', 'gold'];
const TAU = Math.PI * 2;
const EYE = 3.2;

export function layerSpriteName(layer: string): SpriteName {
  switch (layer.toLowerCase()) {
    case 'source':
      return 'dim';
    case 'bronze':
      return 'star';
    case 'silver':
      return 'ice';
    case 'gold':
      return 'pass';
    default:
      return 'sage';
  }
}

export function layerRgb(layer: string): string {
  switch (layer.toLowerCase()) {
    case 'source':
      return SKY_LIGHT.dim;
    case 'bronze':
      return SKY_LIGHT.star;
    case 'silver':
      return SKY_LIGHT.ice;
    case 'gold':
      return SKY_LIGHT.green;
    default:
      return SKY_LIGHT.t5;
  }
}

export function clamp(v: number, lo: number, hi: number): number {
  return v < lo ? lo : v > hi ? hi : v;
}

export function seedOf(str: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return h >>> 0;
}

export function dice(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export type SpriteBank = Record<SpriteName, HTMLCanvasElement | null>;

export function createSpriteBank(doc: Document): SpriteBank {
  const bank = {} as SpriteBank;
  for (const name of Object.keys(SPRITE_SPECS) as SpriteName[]) {
    const spec = SPRITE_SPECS[name];
    const rim = spec.rim.split(',').map(Number);
    const core = (spec.core ?? spec.rim).split(',').map(Number);
    try {
      const c = doc.createElement('canvas');
      c.width = 64;
      c.height = 64;
      const g = c.getContext('2d');
      if (!g) {
        bank[name] = null;
        continue;
      }
      const grad = g.createRadialGradient(32, 32, 0, 32, 32, 32);
      const stops: [number, number][] = [
        [0, 1],
        [0.11, 0.74],
        [0.26, 0.27],
        [0.5, 0.07],
        [1, 0],
      ];
      for (const [at, alpha] of stops) {
        const t = Math.min(1, at / 0.3);
        const r = Math.round((core[0] ?? 255) + ((rim[0] ?? 255) - (core[0] ?? 255)) * t);
        const gr = Math.round((core[1] ?? 255) + ((rim[1] ?? 255) - (core[1] ?? 255)) * t);
        const b = Math.round((core[2] ?? 255) + ((rim[2] ?? 255) - (core[2] ?? 255)) * t);
        grad.addColorStop(at, `rgba(${r},${gr},${b},${alpha.toFixed(4)})`);
      }
      g.fillStyle = grad;
      g.fillRect(0, 0, 64, 64);
      bank[name] = c;
    } catch {
      bank[name] = null;
    }
  }
  return bank;
}

export function buildDustField(count: number, seed: number): Float32Array {
  const out = new Float32Array(count * 4);
  const r = dice(seed);
  for (let i = 0; i < out.length; i += 4) {
    out[i] = r() * 2 - 1;
    out[i + 1] = r() * 2 - 1;
    out[i + 2] = 0.25 + r() * 0.95;
    out[i + 3] = r() * r();
  }
  return out;
}

export function drawDustField(
  ctx: CanvasRenderingContext2D,
  dust: Float32Array,
  w: number,
  h: number,
  offsetX: number,
  offsetY: number,
  time: number,
  alphaScale: number,
): void {
  const prev = ctx.globalCompositeOperation;
  ctx.globalCompositeOperation = 'lighter';
  for (let lot = 0; lot < 3; lot++) {
    const baseAlpha = (0.08 + 0.08 * lot) * alphaScale;
    if (baseAlpha < 0.005) continue;
    ctx.fillStyle = `rgba(${SKY_LIGHT.dim},${baseAlpha.toFixed(4)})`;
    ctx.beginPath();
    for (let i = lot * 4; i < dust.length; i += 12) {
      const nx = dust[i] ?? 0;
      const ny = dust[i + 1] ?? 0;
      const depth = dust[i + 2] ?? 0.5;
      const bright = dust[i + 3] ?? 0.3;
      const sx = (((nx * 0.5 + 0.5) * w + offsetX * depth * 0.14) % w + w) % w;
      const sy = (((ny * 0.5 + 0.5) * h + offsetY * depth * 0.14) % h + h) % h;
      const twinkle = time > 0 ? 0.8 + 0.2 * Math.sin(time * (0.4 + bright * 0.8) + i) : 1;
      const size = (0.85 + 0.95 * bright) * twinkle;
      ctx.rect(sx - size * 0.5, sy - size * 0.5, size, size);
    }
    ctx.fill();
  }
  ctx.globalCompositeOperation = prev;
}

export interface SkyNodeInput {
  id: string;
  layer: string;
  columns: number;
  unresolved: number;
  error: string | null;
  meta?: TableMeta;
}

export interface LayerClusterInfo {
  name: string;
  count: number;
  columns: number;
  sprite: SpriteName;
  rgb: string;
  cx: number;
  cy: number;
}

export interface SkyScene {
  count: number;
  edgeCount: number;
  totalColumns: number;
  ids: string[];
  idLowers: string[];
  layers: string[];
  layerLowers: string[];
  layerIdx: Uint8Array;
  columns: Int32Array;
  unresolved: Int32Array;
  errors: (string | null)[];
  meta: (TableMeta | undefined)[];
  hasFlag: Uint8Array;
  hasAnyFlag: boolean;
  inDeg: Int32Array;
  outDeg: Int32Array;
  bx: Float32Array;
  by: Float32Array;
  bz: Float32Array;
  weight: Float32Array;
  phase: Float32Array;
  edgeFrom: Int32Array;
  edgeTo: Int32Array;
  clusters: LayerClusterInfo[];
  topOrder: number[];
}

export function buildSkyScene(
  nodes: SkyNodeInput[],
  rawEdges: [string, string][],
): SkyScene {
  const n = nodes.length;
  const ids = new Array<string>(n);
  const idLowers = new Array<string>(n);
  const layers = new Array<string>(n);
  const layerLowers = new Array<string>(n);
  const columns = new Int32Array(n);
  const unresolved = new Int32Array(n);
  const errors = new Array<string | null>(n);
  const meta = new Array<TableMeta | undefined>(n);
  const hasFlag = new Uint8Array(n);
  let hasAnyFlag = false;
  const idToIdx = new Map<string, number>();

  let totalColumns = 0;
  const layerSet = new Set<string>();
  for (let i = 0; i < n; i++) {
    const node = nodes[i];
    if (!node) continue;
    const lower = node.id.toLowerCase();
    ids[i] = node.id;
    idLowers[i] = lower;
    const layer = node.layer || 'other';
    layers[i] = layer;
    const lLower = layer.toLowerCase();
    layerLowers[i] = lLower;
    layerSet.add(lLower);
    const cols = Math.max(0, node.columns | 0);
    columns[i] = cols;
    totalColumns += cols;
    unresolved[i] = Math.max(0, node.unresolved | 0);
    errors[i] = node.error;
    meta[i] = node.meta;
    if (node.meta && Object.values(node.meta).some((v) => v === true)) {
      hasFlag[i] = 1;
      hasAnyFlag = true;
    }
    idToIdx.set(node.id, i);
    if (!idToIdx.has(lower)) idToIdx.set(lower, i);
  }

  const orderedLayers: string[] = [];
  for (const l of CANONICAL_LAYERS) {
    if (layerSet.has(l)) orderedLayers.push(l);
  }
  const extraLayers = Array.from(layerSet)
    .filter((l) => !CANONICAL_LAYERS.includes(l))
    .sort();
  for (const l of extraLayers) orderedLayers.push(l);

  const layerMap = new Map<string, number>();
  orderedLayers.forEach((name, idx) => layerMap.set(name, idx));

  const layerIdx = new Uint8Array(n);
  const layerCounts = new Int32Array(orderedLayers.length);
  const layerCols = new Int32Array(orderedLayers.length);
  for (let i = 0; i < n; i++) {
    const li = layerMap.get(layerLowers[i] ?? 'other') ?? 0;
    layerIdx[i] = li;
    layerCounts[li] = (layerCounts[li] ?? 0) + 1;
    layerCols[li] = (layerCols[li] ?? 0) + (columns[i] ?? 0);
  }

  const inDeg = new Int32Array(n);
  const outDeg = new Int32Array(n);
  const edgeFromArr: number[] = [];
  const edgeToArr: number[] = [];
  const seenEdges = new Set<number>();

  for (let i = 0; i < rawEdges.length; i++) {
    const pair = rawEdges[i];
    if (!pair) continue;
    const fromKey = pair[0];
    const toKey = pair[1];
    const u = idToIdx.get(fromKey) ?? idToIdx.get(fromKey.toLowerCase());
    const v = idToIdx.get(toKey) ?? idToIdx.get(toKey.toLowerCase());
    if (u === undefined || v === undefined || u === v) continue;
    const hash = u * 131072 + v;
    if (n <= 65536) {
      if (seenEdges.has(hash)) continue;
      seenEdges.add(hash);
    }
    edgeFromArr.push(u);
    edgeToArr.push(v);
    outDeg[u] = (outDeg[u] ?? 0) + 1;
    inDeg[v] = (inDeg[v] ?? 0) + 1;
  }

  const edgeFrom = Int32Array.from(edgeFromArr);
  const edgeTo = Int32Array.from(edgeToArr);
  const edgeCount = edgeFrom.length;

  // left to right follows the data: order layers by the share of cross-layer edges that point into them
  const ins = orderedLayers.map(() => 0);
  const all = orderedLayers.map(() => 0);
  for (let e = 0; e < edgeCount; e++) {
    const a = layerIdx[edgeFrom[e] ?? 0] ?? 0;
    const b = layerIdx[edgeTo[e] ?? 0] ?? 0;
    if (a === b) continue;
    all[a] = (all[a] ?? 0) + 1;
    all[b] = (all[b] ?? 0) + 1;
    ins[b] = (ins[b] ?? 0) + 1;
  }
  const flow = (i: number) => (all[i] ? (ins[i] ?? 0) / (all[i] ?? 1) : 0.5);
  const order = orderedLayers.map((_, i) => i).sort((a, b) => flow(a) - flow(b) || a - b);
  const newIdx = new Map(order.map((old, i) => [old, i]));
  for (let i = 0; i < n; i++) layerIdx[i] = newIdx.get(layerIdx[i] ?? 0) ?? 0;
  const names = [...orderedLayers];
  const counts = layerCounts.slice();
  const colCounts = layerCols.slice();
  order.forEach((old, i) => {
    orderedLayers[i] = names[old] ?? 'other';
    layerCounts[i] = counts[old] ?? 0;
    layerCols[i] = colCounts[old] ?? 0;
  });

  const numLayers = orderedLayers.length;
  const weight = new Float32Array(n);
  let maxScore = 1;
  for (let i = 0; i < n; i++) {
    const score = (columns[i] ?? 0) * 0.35 + ((inDeg[i] ?? 0) + (outDeg[i] ?? 0)) * 1.8 + 1;
    if (score > maxScore) maxScore = score;
  }
  const logMax = Math.log1p(maxScore);

  // Horizontal band layout across [-0.95, 0.95] proportional to sqrt(count)
  const spans = new Float32Array(numLayers);
  let spanSum = 0;
  for (let l = 0; l < numLayers; l++) {
    const s = Math.max(6, Math.sqrt(layerCounts[l] ?? 1));
    spans[l] = s;
    spanSum += s;
  }
  const bandMinX = new Float32Array(numLayers);
  const bandMaxX = new Float32Array(numLayers);
  const bandCx = new Float32Array(numLayers);
  const totalWidth = numLayers === 1 ? 1.55 : 2.15;
  const gap = numLayers <= 1 ? 0 : Math.min(0.11, 0.32 / numLayers);
  const usable = totalWidth - gap * Math.max(0, numLayers - 1);
  let cursor = -totalWidth * 0.5;
  for (let l = 0; l < numLayers; l++) {
    const wSpan = ((spans[l] ?? 1) / (spanSum || 1)) * usable;
    bandMinX[l] = cursor;
    bandMaxX[l] = cursor + wSpan;
    bandCx[l] = cursor + wSpan * 0.5;
    cursor += wSpan + gap;
  }

  const bx = new Float32Array(n);
  const by = new Float32Array(n);
  const bz = new Float32Array(n);
  const phase = new Float32Array(n);

  for (let i = 0; i < n; i++) {
    const li = layerIdx[i] ?? 0;
    const id = ids[i] ?? '';
    const r = dice(seedOf(id));
    const score = (columns[i] ?? 0) * 0.35 + ((inDeg[i] ?? 0) + (outDeg[i] ?? 0)) * 1.8 + 1;
    const normW = Math.log1p(score) / (logMax || 1);
    weight[i] = 0.65 + normW * 1.85;
    phase[i] = r() * TAU;

    const minX = bandMinX[li] ?? -0.5;
    const maxX = bandMaxX[li] ?? 0.5;
    const midX = bandCx[li] ?? 0;
    const halfX = Math.max(0.08, (maxX - minX) * 0.5);

    // Taper outer ends of the constellation into an organic spindle/nebula silhouette
    const radialPull = 1 - normW * 0.35;
    const u = r() * 2 - 1;
    const tx = midX + u * halfX * 0.92 * radialPull;
    const envelope = Math.sqrt(Math.max(0.18, 1 - (tx / (totalWidth * 0.58)) ** 2));
    const spreadY = (numLayers === 1 ? 0.56 : 0.46) * envelope;
    const angle = r() * TAU;
    const dist = Math.sqrt(r()) * radialPull;

    bx[i] = tx;
    by[i] = Math.sin(angle) * dist * spreadY + (r() - 0.5) * 0.1;
    bz[i] = Math.cos(angle) * dist * 0.48 * envelope;
  }

  // Fast O(N + M) vertical/depth relaxation so connected tables form gossamer filaments
  if (edgeCount > 0 && n > 0) {
    const sumY = new Float32Array(n);
    const sumZ = new Float32Array(n);
    const cnt = new Int32Array(n);
    const passes = n > 1800 ? 3 : 5;
    for (let pass = 0; pass < passes; pass++) {
      sumY.fill(0);
      sumZ.fill(0);
      cnt.fill(0);
      for (let e = 0; e < edgeCount; e++) {
        const u = edgeFrom[e] ?? 0;
        const v = edgeTo[e] ?? 0;
        sumY[u] = (sumY[u] ?? 0) + (by[v] ?? 0);
        sumZ[u] = (sumZ[u] ?? 0) + (bz[v] ?? 0);
        cnt[u] = (cnt[u] ?? 0) + 1;
        sumY[v] = (sumY[v] ?? 0) + (by[u] ?? 0);
        sumZ[v] = (sumZ[v] ?? 0) + (bz[u] ?? 0);
        cnt[v] = (cnt[v] ?? 0) + 1;
      }
      for (let i = 0; i < n; i++) {
        const c = cnt[i] ?? 0;
        if (c === 0) continue;
        const ty = (sumY[i] ?? 0) / c;
        const tz = (sumZ[i] ?? 0) / c;
        by[i] = clamp((by[i] ?? 0) * 0.72 + ty * 0.28, -0.68, 0.68);
        bz[i] = clamp((bz[i] ?? 0) * 0.75 + tz * 0.25, -0.58, 0.58);
      }
    }
  }

  // spread each layer over the full height, keeping the order that relaxation found
  for (let l = 0; l < numLayers; l++) {
    const members: number[] = [];
    for (let i = 0; i < n; i++) if (layerIdx[i] === l) members.push(i);
    members.sort((a, b) => (by[a] ?? 0) - (by[b] ?? 0));
    const reach = 0.68 * Math.min(1, Math.sqrt(members.length / 60) + 0.25);
    members.forEach((i, rank) => {
      const jitter = ((phase[i] ?? 0) / TAU - 0.5) * 0.04;
      by[i] = members.length === 1 ? 0 : ((rank / (members.length - 1)) * 2 - 1) * reach + jitter;
    });
  }

  const clusters: LayerClusterInfo[] = orderedLayers.map((name, idx) => ({
    name,
    count: layerCounts[idx] ?? 0,
    columns: layerCols[idx] ?? 0,
    sprite: layerSpriteName(name),
    rgb: layerRgb(name),
    cx: bandCx[idx] ?? 0,
    cy: 0,
  }));

  const topOrder = Array.from({ length: n }, (_, i) => i).sort(
    (a, b) => (weight[b] ?? 0) - (weight[a] ?? 0),
  );

  return {
    count: n,
    edgeCount,
    totalColumns,
    ids,
    idLowers,
    layers,
    layerLowers,
    layerIdx,
    columns,
    unresolved,
    errors,
    meta,
    hasFlag,
    hasAnyFlag,
    inDeg,
    outDeg,
    bx,
    by,
    bz,
    weight,
    phase,
    edgeFrom,
    edgeTo,
    clusters,
    topOrder,
  };
}

export function projectPoint(
  x: number,
  y: number,
  z: number,
  cosY: number,
  sinY: number,
  cosP: number,
  sinP: number,
  scale: number,
  cx: number,
  cy: number,
): [number, number, number, number] {
  const xr = x * cosY + z * sinY;
  const zr = -x * sinY + z * cosY;
  const yt = y * cosP - zr * sinP;
  const zt = y * sinP + zr * cosP;
  const k = EYE / (EYE - Math.min(2.2, zt));
  return [cx + xr * scale * k, cy - yt * scale * k, zt, k];
}
