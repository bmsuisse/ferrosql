// Sky view layout and interaction adapted from run-sky.js and run-overview.css
// Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

import { Fragment, useEffect, useMemo, useRef, useState } from 'react';
import {
  buildDustField,
  buildSkyScene,
  clamp,
  createSpriteBank,
  drawDustField,
  projectPoint,
  SKY_LIGHT,
  type SkyNodeInput,
  type SpriteBank,
  type SpriteName,
} from '../sky';
import { layerClass, splitTableId } from '../lineage';
import { computeLogNorm, formatMetaValue, isMetaFlag, sizeMetricValue } from '../meta';
import { SizeBySwitch } from './SizeBySwitch';

interface HoverCardState {
  idx: number;
  x: number;
  y: number;
}

interface SkyViewProps {
  nodes: SkyNodeInput[];
  edges: [string, string][];
  edgesAvailable: boolean;
  loading: boolean;
  error: string | null;
  searchQuery: string;
  sizeOptions: string[];
  sizeBy: string;
  onSizeByChange: (next: string) => void;
  onMatchCountChange: (count: number | null) => void;
  onSelectTable: (tableId: string) => void;
  onOpenLineage: () => void;
}

const MIN_ZOOM = 0.45;
const MAX_ZOOM = 12;
const HIT_REACH = 14;

export function SkyView({
  nodes,
  edges,
  edgesAvailable,
  loading,
  error,
  searchQuery,
  sizeOptions,
  sizeBy,
  onSizeByChange,
  onMatchCountChange,
  onSelectTable,
  onOpenLineage,
}: SkyViewProps) {
  const stageRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  const [isStatic, setIsStatic] = useState(false);
  const [isTransformed, setIsTransformed] = useState(false);
  const [lockedLayer, setLockedLayer] = useState<string | null>(null);
  const [previewLayer, setPreviewLayer] = useState<string | null>(null);
  const [hoverCard, setHoverCard] = useState<HoverCardState | null>(null);

  const activeLayer = previewLayer ?? lockedLayer;
  const trimmedQuery = searchQuery.trim().toLowerCase();

  const scene = useMemo(() => buildSkyScene(nodes, edges), [nodes, edges]);

  const sizeInfo = useMemo(() => {
    const n = scene.count;
    const raw: (number | null)[] = new Array(n);
    for (let i = 0; i < n; i++) {
      const conns = (scene.inDeg[i] ?? 0) + (scene.outDeg[i] ?? 0);
      raw[i] = sizeMetricValue(sizeBy, conns, scene.columns[i] ?? 0, scene.meta[i]);
    }
    const strong = sizeBy !== 'connections';
    const norms = computeLogNorm(raw);
    const weights = new Float32Array(n);
    const missing = new Uint8Array(n);
    for (let i = 0; i < n; i++) {
      const norm = norms[i] ?? null;
      if (norm === null) {
        weights[i] = strong ? 0.32 : 0.42;
        missing[i] = 1;
      } else if (strong) {
        weights[i] = 0.38 + Math.pow(norm, 1.35) * 4.42;
      } else {
        weights[i] = 0.55 + norm * 2.15;
      }
    }
    const order = Array.from({ length: n }, (_, i) => i).sort(
      (a, b) => (weights[b] ?? 0) - (weights[a] ?? 0),
    );
    return { weights, missing, order, strong };
  }, [scene, sizeBy]);

  const sizeRef = useRef(sizeInfo);
  sizeRef.current = sizeInfo;

  const unresolvedTotal = useMemo(
    () => nodes.reduce((sum, n) => sum + n.unresolved, 0),
    [nodes],
  );

  // Filter mask recomputed only when scene, search, or highlighted layer changes
  const filterInfo = useMemo(() => {
    const n = scene.count;
    const hasSearch = trimmedQuery.length > 0;
    const hasLayer = activeLayer !== null;
    if (!hasSearch && !hasLayer) {
      return { active: false, mask: null as Uint8Array | null, matches: n };
    }
    const mask = new Uint8Array(n);
    let matches = 0;
    for (let i = 0; i < n; i++) {
      const idOk = !hasSearch || (scene.idLowers[i] ?? '').includes(trimmedQuery);
      const layerOk = !hasLayer || scene.layerLowers[i] === activeLayer;
      if (idOk && layerOk) {
        mask[i] = 1;
        matches++;
      }
    }
    return { active: true, mask, matches };
  }, [scene, trimmedQuery, activeLayer]);

  useEffect(() => {
    if (trimmedQuery.length > 0) {
      onMatchCountChange(filterInfo.matches);
    } else {
      onMatchCountChange(null);
    }
  }, [trimmedQuery, filterInfo.matches, onMatchCountChange]);

  const filterRef = useRef(filterInfo);
  filterRef.current = filterInfo;
  const hasSearchRef = useRef(false);
  hasSearchRef.current = trimmedQuery.length > 0;
  const staticRef = useRef(isStatic);
  staticRef.current = isStatic;
  const onSelectRef = useRef(onSelectTable);
  onSelectRef.current = onSelectTable;

  const camRef = useRef({
    panX: 0,
    panY: 0,
    zoom: 1,
    targetPanX: 0,
    targetPanY: 0,
    targetZoom: 1,
  });

  const kickRef = useRef<(() => void) | null>(null);

  const handleResetView = () => {
    const c = camRef.current;
    c.targetPanX = 0;
    c.targetPanY = 0;
    c.targetZoom = 1;
    setIsTransformed(false);
    kickRef.current?.();
  };

  useEffect(() => {
    const canvas = canvasRef.current;
    const stage = stageRef.current;
    if (!canvas || !stage) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const sprites: SpriteBank = createSpriteBank(document);
    const dust = buildDustField(280, 31337);
    const n = scene.count;
    const m = scene.edgeCount;

    const sx = new Float32Array(n);
    const sy = new Float32Array(n);
    const sz = new Float32Array(n);
    const sr = new Float32Array(n);
    const neighborKind = new Uint8Array(n); // 0 none, 1 up, 2 down, 3 both

    const reduced =
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;

    let w = 0;
    let h = 0;
    let dpr = 1;
    let raf = 0;
    let dead = false;
    let lastMs = 0;
    let driftTime = 0;
    let driftSpeed = 1;
    let transformedFlag = false;
    let hoverIdx = -1;
    let pointer: { x: number; y: number } | null = null;
    let drag: {
      x: number;
      y: number;
      panX: number;
      panY: number;
      moved: boolean;
    } | null = null;

    let monoFont = '11px "Geist Mono", ui-monospace, monospace';
    try {
      const prop = window.getComputedStyle(canvas).getPropertyValue('--mono').trim();
      if (prop) monoFont = `11px ${prop}`;
    } catch {
      // keep fallback mono font
    }

    const rebuildNeighbors = (idx: number) => {
      neighborKind.fill(0);
      if (idx < 0 || m === 0) return;
      for (let e = 0; e < m; e++) {
        const u = scene.edgeFrom[e] ?? -1;
        const v = scene.edgeTo[e] ?? -1;
        if (u === idx && v >= 0) {
          neighborKind[v] = (neighborKind[v] ?? 0) | 2;
        } else if (v === idx && u >= 0) {
          neighborKind[u] = (neighborKind[u] ?? 0) | 1;
        }
      }
    };

    const setHover = (idx: number, px: number, py: number) => {
      if (idx !== hoverIdx) {
        hoverIdx = idx;
        rebuildNeighbors(idx);
        canvas.style.cursor = idx >= 0 ? 'pointer' : drag ? 'grabbing' : 'grab';
      }
      if (idx >= 0) {
        setHoverCard({ idx, x: px, y: py });
      } else {
        setHoverCard(null);
      }
    };

    const measure = () => {
      const rect = canvas.getBoundingClientRect();
      const nw = Math.max(1, Math.round(rect.width));
      const nh = Math.max(1, Math.round(rect.height));
      const ndpr = clamp(window.devicePixelRatio || 1, 1, 2);
      if (nw === w && nh === h && ndpr === dpr) return;
      w = nw;
      h = nh;
      dpr = ndpr;
      canvas.width = Math.max(1, Math.round(w * dpr));
      canvas.height = Math.max(1, Math.round(h * dpr));
    };

    const pickAt = (mx: number, my: number): number => {
      let best = -1;
      let bestScore = Infinity;
      const filt = filterRef.current;
      for (let i = 0; i < n; i++) {
        const px = sx[i] ?? 0;
        const py = sy[i] ?? 0;
        const dx = mx - px;
        const dy = my - py;
        const reach = Math.max(HIT_REACH, (sr[i] ?? 2) + 6);
        const d2 = dx * dx + dy * dy;
        if (d2 > reach * reach) continue;
        // Slightly prefer matched stars when overlapping
        const penalty = filt.active && filt.mask && !filt.mask[i] ? 80 : 0;
        const score = Math.sqrt(d2) + penalty;
        if (score < bestScore - 0.05 || (score < bestScore + 0.05 && best >= 0 && (sz[i] ?? 0) > (sz[best] ?? 0))) {
          best = i;
          bestScore = score;
        }
      }
      return best;
    };

    const stamp = (
      name: SpriteName,
      x: number,
      y: number,
      half: number,
      alpha: number,
    ) => {
      if (alpha < 0.008 || half < 0.35) return;
      const img = sprites[name];
      ctx.globalAlpha = Math.min(1, alpha);
      if (img) {
        ctx.drawImage(img, x - half, y - half, half * 2, half * 2);
      } else {
        ctx.fillStyle = `rgb(${SKY_LIGHT.star})`;
        ctx.fillRect(x - 1.5, y - 1.5, 3, 3);
      }
    };

    const draw = (ms: number) => {
      if (dead || w < 2 || h < 2) return;
      const dt = lastMs > 0 ? clamp((ms - lastMs) * 0.001, 0, 0.08) : 0;
      lastMs = ms;

      const cam = camRef.current;
      const easeK = dt > 0 ? 1 - Math.exp(-dt * 12) : 1;
      cam.panX += (cam.targetPanX - cam.panX) * easeK;
      cam.panY += (cam.targetPanY - cam.panY) * easeK;
      cam.zoom += (cam.targetZoom - cam.zoom) * easeK;

      const nowTransformed =
        Math.abs(cam.targetZoom - 1) > 0.02 ||
        Math.abs(cam.targetPanX) > 6 ||
        Math.abs(cam.targetPanY) > 6;
      if (nowTransformed !== transformedFlag) {
        transformedFlag = nowTransformed;
        setIsTransformed(nowTransformed);
      }

      const movingCam =
        Math.abs(cam.targetPanX - cam.panX) > 0.2 ||
        Math.abs(cam.targetPanY - cam.panY) > 0.2 ||
        Math.abs(cam.targetZoom - cam.zoom) > 0.002;

      const wantDrift = !reduced && !staticRef.current && hoverIdx < 0 && !drag;
      driftSpeed += ((wantDrift ? 1 : 0) - driftSpeed) * (dt > 0 ? 1 - Math.exp(-dt / 0.35) : 1);
      driftTime += dt * driftSpeed;

      const yaw = Math.sin(driftTime * 0.085) * 0.16;
      const pitch = 0.18 + Math.cos(driftTime * 0.055) * 0.045;
      const cosY = Math.cos(yaw);
      const sinY = Math.sin(yaw);
      const cosP = Math.cos(pitch);
      const sinP = Math.sin(pitch);

      // Fit constellation gracefully below the hero headline
      // width sets the scale; height is filled by stretching y between header and legend
      const top = 190;
      const bottom = 130;
      const scale = ((w * 0.93) / (scene.clusters.length <= 1 ? 1.7 : 2.25)) * cam.zoom;
      const stretch = clamp(((h - top - bottom) * 0.5 * cam.zoom) / (scale * 0.72), 0.25, 2.5);
      const cx = w * 0.5 + cam.panX;
      const cy = (top + h - bottom) * 0.5 + cam.panY;

      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.globalCompositeOperation = 'source-over';
      ctx.globalAlpha = 1;
      ctx.clearRect(0, 0, w, h);

      drawDustField(
        ctx,
        dust,
        w,
        h,
        driftTime * 6 + cam.panX * 0.45,
        driftTime * 2 + cam.panY * 0.45,
        reduced ? 0 : driftTime,
        0.92,
      );

      // Project all nodes into flat typed arrays
      const sizes = sizeRef.current;
      const starBaseUnit = clamp(2.1 * Math.pow(320 / Math.max(120, n), 0.2), 1.25, 2.55) * Math.pow(cam.zoom, 0.28);
      for (let i = 0; i < n; i++) {
        const [px, py, pz, pk] = projectPoint(
          scene.bx[i] ?? 0,
          (scene.by[i] ?? 0) * stretch,
          scene.bz[i] ?? 0,
          cosY,
          sinY,
          cosP,
          sinP,
          scale,
          cx,
          cy,
        );
        sx[i] = px;
        sy[i] = py;
        sz[i] = pz;
        sr[i] = (sizes.weights[i] ?? 1) * starBaseUnit * (0.78 + 0.26 * pk);
      }

      if (pointer && !drag) {
        const hit = pickAt(pointer.x, pointer.y);
        if (hit !== hoverIdx) {
          setHover(hit, pointer.x, pointer.y);
        } else if (hit >= 0) {
          setHoverCard({ idx: hit, x: pointer.x, y: pointer.y });
        }
      }

      const filt = filterRef.current;
      const mask = filt.mask;
      const hasFilter = filt.active && mask !== null;
      const hasHover = hoverIdx >= 0;

      // Batched edge rendering: at most 4 strokes even for 6,000+ edges
      if (m > 0) {
        const ambientAlpha = clamp(0.14 * Math.pow(520 / Math.max(180, m), 0.9), 0.014, 0.14);
        const hair = dpr < 1.5 ? 1 : 0.78;
        // additive blending turns a dense graph into a white blob
        ctx.globalCompositeOperation = m > 1500 ? 'source-over' : 'lighter';

        const basePath = new Path2D();
        const dimPath = hasFilter || hasHover ? new Path2D() : null;
        const upPath = hasHover ? new Path2D() : null;
        const downPath = hasHover ? new Path2D() : null;
        const matchEdgePath = hasFilter && !hasHover ? new Path2D() : null;

        let baseHas = false;
        let dimHas = false;
        let upHas = false;
        let downHas = false;
        let matchEdgeHas = false;

        for (let e = 0; e < m; e++) {
          const u = scene.edgeFrom[e] ?? 0;
          const v = scene.edgeTo[e] ?? 0;
          const x1 = sx[u] ?? 0;
          const y1 = sy[u] ?? 0;
          const x2 = sx[v] ?? 0;
          const y2 = sy[v] ?? 0;
          if (
            (x1 < -40 && x2 < -40) ||
            (x1 > w + 40 && x2 > w + 40) ||
            (y1 < -40 && y2 < -40) ||
            (y1 > h + 40 && y2 > h + 40)
          ) {
            continue;
          }

          if (hasHover) {
            if (v === hoverIdx && upPath) {
              upPath.moveTo(x1, y1);
              upPath.lineTo(x2, y2);
              upHas = true;
              continue;
            }
            if (u === hoverIdx && downPath) {
              downPath.moveTo(x1, y1);
              downPath.lineTo(x2, y2);
              downHas = true;
              continue;
            }
            if (dimPath) {
              dimPath.moveTo(x1, y1);
              dimPath.lineTo(x2, y2);
              dimHas = true;
            }
            continue;
          }

          if (hasFilter && mask) {
            const um = mask[u] === 1;
            const vm = mask[v] === 1;
            if ((um || vm) && matchEdgePath) {
              matchEdgePath.moveTo(x1, y1);
              matchEdgePath.lineTo(x2, y2);
              matchEdgeHas = true;
            } else if (dimPath) {
              dimPath.moveTo(x1, y1);
              dimPath.lineTo(x2, y2);
              dimHas = true;
            }
            continue;
          }

          basePath.moveTo(x1, y1);
          basePath.lineTo(x2, y2);
          baseHas = true;
        }

        if (dimHas && dimPath) {
          ctx.lineWidth = hair * 0.85;
          ctx.strokeStyle = `rgba(${SKY_LIGHT.dim},${Math.max(0.014, ambientAlpha * 0.22).toFixed(4)})`;
          ctx.stroke(dimPath);
        }
        if (baseHas) {
          ctx.lineWidth = hair;
          ctx.strokeStyle = `rgba(${SKY_LIGHT.dim},${ambientAlpha.toFixed(4)})`;
          ctx.stroke(basePath);
        }
        if (matchEdgeHas && matchEdgePath) {
          ctx.lineWidth = Math.max(0.85, hair * 1.15);
          ctx.strokeStyle = `rgba(${SKY_LIGHT.t5},${clamp(ambientAlpha * 2.1, 0.14, 0.34).toFixed(4)})`;
          ctx.stroke(matchEdgePath);
        }
        if (upHas && upPath) {
          ctx.lineWidth = 1.2;
          ctx.strokeStyle = `rgba(${SKY_LIGHT.ice},0.58)`;
          ctx.stroke(upPath);
        }
        if (downHas && downPath) {
          ctx.lineWidth = 1.25;
          ctx.strokeStyle = `rgba(${SKY_LIGHT.t5},0.68)`;
          ctx.stroke(downPath);
        }
      }

      // Layer cluster captions subtly below each constellation band
      if (scene.clusters.length > 0 && cam.zoom < 3.6) {
        ctx.globalCompositeOperation = 'source-over';
        ctx.font = monoFont;
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
        const capFade = clamp(1 - (cam.zoom - 2.1) / 1.5, 0, 1);
        for (const [ci, cl] of scene.clusters.entries()) {
          const [lx, ly] = projectPoint(cl.cx, -0.74 * stretch, 0, cosY, sinY, cosP, sinP, scale, cx, cy);
          if (lx < -60 || lx > w + 60 || ly < 80 || ly > h - 54) continue;
          const isLit = !activeLayer || activeLayer === cl.name;
          ctx.globalAlpha = (isLit ? 0.52 : 0.16) * capFade;
          ctx.fillStyle = `rgb(${cl.rgb})`;
          ctx.fillText(cl.name.toUpperCase(), lx, ly + 14 + (ci % 3) * 13);
        }
      }

      // Stars: dim specks batched as rects, bright glowing stars stamped with pre-baked sprites
      ctx.globalCompositeOperation = n > 1000 ? 'source-over' : 'lighter';
      const glowScale = clamp(Math.pow(240 / Math.max(80, n), 0.25), 0.58, 1.05);
      const dimRects = new Path2D();
      let hasDimRects = false;
      const searchActive = hasSearchRef.current;

      for (let i = 0; i < n; i++) {
        const px = sx[i] ?? 0;
        const py = sy[i] ?? 0;
        if (px < -40 || px > w + 40 || py < -40 || py > h + 40) continue;

        const r = sr[i] ?? 2;
        const depth = clamp(0.5 + (sz[i] ?? 0) * 0.55, 0, 1);
        const tw = reduced ? 1 : 0.9 + 0.1 * Math.sin(driftTime * 1.15 + (scene.phase[i] ?? 0));
        const isMatched = !hasFilter || (mask !== null && mask[i] === 1);
        const nk = neighborKind[i] ?? 0;
        const isSelf = i === hoverIdx;
        const isRel = hasHover && (isSelf || nk > 0);

        if ((hasHover && !isRel) || (!hasHover && hasFilter && !isMatched)) {
          const szDot = Math.max(1.2, r * 0.55);
          dimRects.rect(px - szDot * 0.5, py - szDot * 0.5, szDot, szDot);
          hasDimRects = true;
          continue;
        }

        const hasErr = Boolean(scene.errors[i]);
        const isFlagged = scene.hasFlag[i] === 1;
        const isMissing = sizes.missing[i] === 1;
        const cl = scene.clusters[scene.layerIdx[i] ?? 0];
        const missAlpha = isFlagged ? (sizes.strong ? 0.34 : 0.4) : sizes.strong ? 0.18 : 0.24;
        const sizeBoost = sizes.strong
          ? 0.6 + 0.52 * clamp(((sizes.weights[i] ?? 0.38) - 0.38) / 4.42, 0, 1)
          : 1;
        let spriteName: SpriteName = hasErr ? 'fail' : isFlagged ? 'warm' : cl ? cl.sprite : 'star';
        let alpha = (isMissing ? missAlpha : (0.48 + 0.42 * depth) * sizeBoost) * tw;
        let half = r * (isMissing ? (sizes.strong ? 2.6 : 3.1) : 4.9) * glowScale;

        if (isSelf) {
          spriteName = 'hot';
          alpha = 1;
          half = Math.max(16, r * 7.5);
        } else if (hasHover && nk > 0) {
          spriteName = nk & 2 ? 'pass' : 'ice';
          alpha = 0.96;
          half = Math.max(10, r * 5.6);
        } else if (searchActive && hasFilter && isMatched) {
          spriteName = hasErr ? 'fail' : isFlagged ? 'warm' : 'hot';
          alpha = Math.min(1, 0.9 + 0.1 * tw);
          half = Math.max(9.5, r * 5.8 * glowScale);
        }

        stamp(spriteName, px, py, half, alpha);
      }

      if (hasDimRects) {
        ctx.globalAlpha = 1;
        ctx.fillStyle = `rgba(${SKY_LIGHT.dim},0.16)`;
        ctx.fill(dimRects);
      }

      // Crisp focus ring around hovered star
      if (hoverIdx >= 0) {
        const hx = sx[hoverIdx] ?? 0;
        const hy = sy[hoverIdx] ?? 0;
        const hr = sr[hoverIdx] ?? 2;
        ctx.globalCompositeOperation = 'source-over';
        ctx.globalAlpha = 0.65;
        ctx.strokeStyle = `rgb(${SKY_LIGHT.star})`;
        ctx.lineWidth = 1.2;
        ctx.beginPath();
        ctx.arc(hx, hy, hr + 7, 0, Math.PI * 2);
        ctx.stroke();
      }

      // Selective non-overlapping labels (search hits, hovered neighbors, or zoomed in)
      const showLabels = (searchActive && filt.matches > 0) || cam.zoom >= 1.8;
      if (showLabels) {
        ctx.globalCompositeOperation = 'source-over';
        ctx.font = monoFont;
        ctx.textAlign = 'left';
        ctx.textBaseline = 'middle';
        const maxLabels = searchActive ? 16 : 90;
        const boxes: [number, number, number, number][] = [];
        let drawn = 0;

        for (let k = 0; k < sizes.order.length && drawn < maxLabels; k++) {
          const idx = sizes.order[k];
          if (idx === undefined || idx === hoverIdx) continue;
          if (hasFilter && mask && mask[idx] !== 1) continue;
          if (hasHover && (neighborKind[idx] ?? 0) === 0) continue;

          const px = sx[idx] ?? 0;
          const py = sy[idx] ?? 0;
          if (px < 24 || px > w - 120 || py < 76 || py > h - 76) continue;

          const id = scene.ids[idx] ?? '';
          const { name } = splitTableId(id);
          const label = name.length > 26 ? `${name.slice(0, 25)}…` : name;
          const tw = ctx.measureText(label).width;
          const lx = px + (sr[idx] ?? 2) + 7;
          const ly = py;
          const x0 = lx - 3;
          const y0 = ly - 8;
          const x1 = lx + tw + 4;
          const y1 = ly + 8;

          let overlaps = false;
          for (const b of boxes) {
            if (x0 < b[2] && x1 > b[0] && y0 < b[3] && y1 > b[1]) {
              overlaps = true;
              break;
            }
          }
          if (overlaps) continue;
          boxes.push([x0, y0, x1, y1]);

          ctx.globalAlpha = 0.92;
          ctx.lineWidth = 3;
          ctx.lineJoin = 'round';
          ctx.strokeStyle = 'rgba(5, 6, 7, 0.85)';
          ctx.strokeText(label, lx, ly);
          ctx.fillStyle = searchActive ? `rgb(${SKY_LIGHT.t7})` : `rgb(${SKY_LIGHT.dim})`;
          ctx.fillText(label, lx, ly);
          drawn++;
        }
      }

      ctx.globalAlpha = 1;
      ctx.globalCompositeOperation = 'source-over';

      const keepRunning =
        !document.hidden &&
        (movingCam ||
          Math.abs(driftSpeed) > 0.01 ||
          (!reduced && !staticRef.current && hoverIdx < 0 && !drag));
      if (keepRunning) {
        raf = window.requestAnimationFrame(draw);
      } else {
        raf = 0;
        lastMs = 0;
      }
    };

    const kick = () => {
      if (!raf && !dead && !document.hidden) {
        raf = window.requestAnimationFrame(draw);
      }
    };
    kickRef.current = kick;

    const spot = (e: { clientX: number; clientY: number }): [number, number] => {
      const rect = canvas.getBoundingClientRect();
      return [e.clientX - rect.left, e.clientY - rect.top];
    };

    const onPointerDown = (e: PointerEvent) => {
      if (e.button !== 0) return;
      const [x, y] = spot(e);
      const cam = camRef.current;
      drag = { x, y, panX: cam.targetPanX, panY: cam.targetPanY, moved: false };
      canvas.style.cursor = 'grabbing';
      try {
        canvas.setPointerCapture(e.pointerId);
      } catch {
        // ignore capture failure
      }
      kick();
    };

    const onPointerMove = (e: PointerEvent) => {
      const [x, y] = spot(e);
      if (drag) {
        const dx = x - drag.x;
        const dy = y - drag.y;
        if (!drag.moved && Math.hypot(dx, dy) > 5) {
          drag.moved = true;
          setHover(-1, x, y);
        }
        if (drag.moved) {
          camRef.current.targetPanX = drag.panX + dx;
          camRef.current.targetPanY = drag.panY + dy;
          kick();
        }
        return;
      }
      pointer = { x, y };
      const hit = pickAt(x, y);
      if (hit !== hoverIdx || hit >= 0) {
        setHover(hit, x, y);
      }
      kick();
    };

    const onPointerUp = (e: PointerEvent) => {
      if (!drag) return;
      const was = drag;
      drag = null;
      try {
        canvas.releasePointerCapture(e.pointerId);
      } catch {
        // ignore release failure
      }
      const [x, y] = spot(e);
      canvas.style.cursor = hoverIdx >= 0 ? 'pointer' : 'grab';
      if (!was.moved && e.type === 'pointerup') {
        const hit = pickAt(x, y);
        if (hit >= 0) {
          const id = scene.ids[hit];
          if (id) onSelectRef.current(id);
        }
      }
      kick();
    };

    const onPointerLeave = () => {
      pointer = null;
      if (!drag) setHover(-1, 0, 0);
      kick();
    };

    const onDblClick = (e: MouseEvent) => {
      const [x, y] = spot(e);
      if (pickAt(x, y) < 0) {
        camRef.current.targetPanX = 0;
        camRef.current.targetPanY = 0;
        camRef.current.targetZoom = 1;
        kick();
      }
    };

    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const [mx, my] = spot(e);
      const cam = camRef.current;
      const by = clamp(
        e.deltaY * (e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? 400 : 1),
        -240,
        240,
      );
      const nextZoom = clamp(
        cam.targetZoom * Math.exp(-by * (e.ctrlKey ? 0.009 : 0.0016)),
        MIN_ZOOM,
        MAX_ZOOM,
      );
      const ratio = nextZoom / cam.targetZoom;
      const cx0 = w * 0.5;
      const cy0 = (190 + h - 130) * 0.5;
      cam.targetPanX = (mx - cx0) * (1 - ratio) + cam.targetPanX * ratio;
      cam.targetPanY = (my - cy0) * (1 - ratio) + cam.targetPanY * ratio;
      cam.targetZoom = nextZoom;
      kick();
    };

    const onVisibility = () => {
      if (document.hidden) {
        if (raf) {
          window.cancelAnimationFrame(raf);
          raf = 0;
          lastMs = 0;
        }
      } else {
        kick();
      }
    };

    measure();
    draw(performance.now());
    canvas.style.cursor = 'grab';

    const observer = new ResizeObserver(() => {
      measure();
      kick();
    });
    observer.observe(stage);

    canvas.addEventListener('pointerdown', onPointerDown);
    canvas.addEventListener('pointermove', onPointerMove);
    canvas.addEventListener('pointerup', onPointerUp);
    canvas.addEventListener('pointercancel', onPointerUp);
    canvas.addEventListener('pointerleave', onPointerLeave);
    canvas.addEventListener('dblclick', onDblClick);
    canvas.addEventListener('wheel', onWheel, { passive: false });
    document.addEventListener('visibilitychange', onVisibility);

    return () => {
      dead = true;
      kickRef.current = null;
      if (raf) window.cancelAnimationFrame(raf);
      observer.disconnect();
      canvas.removeEventListener('pointerdown', onPointerDown);
      canvas.removeEventListener('pointermove', onPointerMove);
      canvas.removeEventListener('pointerup', onPointerUp);
      canvas.removeEventListener('pointercancel', onPointerUp);
      canvas.removeEventListener('pointerleave', onPointerLeave);
      canvas.removeEventListener('dblclick', onDblClick);
      canvas.removeEventListener('wheel', onWheel);
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [scene]);

  useEffect(() => {
    kickRef.current?.();
  }, [filterInfo, sizeInfo, isStatic]);

  const hoverNode = hoverCard && hoverCard.idx >= 0 ? hoverCard.idx : -1;
  const hoverId = hoverNode >= 0 ? (scene.ids[hoverNode] ?? '') : '';
  const hoverLayer = hoverNode >= 0 ? (scene.layers[hoverNode] ?? '') : '';
  const hoverCols = hoverNode >= 0 ? (scene.columns[hoverNode] ?? 0) : 0;
  const hoverIn = hoverNode >= 0 ? (scene.inDeg[hoverNode] ?? 0) : 0;
  const hoverOut = hoverNode >= 0 ? (scene.outDeg[hoverNode] ?? 0) : 0;
  const hoverUnres = hoverNode >= 0 ? (scene.unresolved[hoverNode] ?? 0) : 0;
  const hoverErr = hoverNode >= 0 ? (scene.errors[hoverNode] ?? null) : null;
  const hoverMeta = hoverNode >= 0 ? scene.meta[hoverNode] : undefined;
  const hoverMetaEntries = useMemo(
    () => (hoverMeta ? Object.entries(hoverMeta).sort(([a], [b]) => a.localeCompare(b)) : []),
    [hoverMeta],
  );
  const hoverSplit = hoverId ? splitTableId(hoverId) : { schema: '', name: '' };

  const cardStyle = useMemo(() => {
    if (!hoverCard || !stageRef.current) return undefined;
    const rect = stageRef.current.getBoundingClientRect();
    const cardW = 286;
    const cardH = (hoverErr ? 156 : 126) + hoverMetaEntries.length * 18;
    const left =
      hoverCard.x + 18 + cardW > rect.width - 12
        ? Math.max(12, hoverCard.x - cardW - 18)
        : hoverCard.x + 18;
    const top = clamp(hoverCard.y - 16, 12, Math.max(12, rect.height - cardH - 12));
    return { left, top };
  }, [hoverCard, hoverErr, hoverMetaEntries.length]);

  const totalTables = scene.count;
  const headlineText =
    loading && totalTables === 0
      ? 'Mapping codebase…'
      : `${totalTables.toLocaleString()} table${totalTables === 1 ? '' : 's'} · ${scene.totalColumns.toLocaleString()} column${scene.totalColumns === 1 ? '' : 's'}`;

  const sublineText = error
    ? error
    : edgesAvailable
      ? `${scene.edgeCount.toLocaleString()} lineage edge${scene.edgeCount === 1 ? '' : 's'} across ${scene.clusters.length} layer${scene.clusters.length === 1 ? '' : 's'}${unresolvedTotal > 0 ? ` · ${unresolvedTotal.toLocaleString()} unresolved` : ''}`
      : loading
        ? 'Loading lineage graph…'
        : totalTables > 0
          ? 'Showing table stars · edges require GET /api/graph'
          : 'No tables found in this folder.';

  return (
    <main ref={stageRef} className="sky-stage" aria-label="Codebase lineage sky">
      <canvas ref={canvasRef} className="sky-canvas" />

      <div className={`sky-hero${isTransformed ? ' is-away' : ''}`}>
        <div className="sky-eyebrow">
          <span className="sky-eyebrow-dot" aria-hidden="true" />
          Codebase lineage
        </div>
        <h1 className="sky-headline tabular">{headlineText}</h1>
        <p className={`sky-sub${error ? ' is-error' : ''}`}>{sublineText}</p>
        <div className="sky-cta">
          <button
            type="button"
            className="btn-primary"
            disabled={totalTables === 0}
            onClick={onOpenLineage}
          >
            Open lineage view
          </button>
          <button
            type="button"
            className={`btn-outline${isStatic ? ' is-pressed' : ''}`}
            aria-pressed={isStatic}
            onClick={() => setIsStatic((s) => !s)}
          >
            {isStatic ? 'Resume drift' : 'Pause drift'}
          </button>
        </div>
      </div>

      {isTransformed && (
        <div className="sky-tools">
          <button type="button" className="btn-outline" onClick={handleResetView}>
            Reset view
          </button>
        </div>
      )}

      {hoverNode >= 0 && cardStyle && (
        <div className="sky-card" role="tooltip" style={cardStyle}>
          <div className="sky-card-layer">
            <i className={`sky-dot ${layerClass(hoverLayer)}`} />
            <span>{hoverLayer}</span>
          </div>
          <div className="sky-card-title mono">
            {hoverSplit.schema && <span className="tbl-schema">{hoverSplit.schema}.</span>}
            <span>{hoverSplit.name}</span>
          </div>
          <dl className="sky-card-rows tabular">
            <dt>Columns</dt>
            <dd>{hoverCols.toLocaleString()}</dd>
            {edgesAvailable && (
              <>
                <dt>Upstream</dt>
                <dd>{hoverIn.toLocaleString()}</dd>
                <dt>Downstream</dt>
                <dd>{hoverOut.toLocaleString()}</dd>
              </>
            )}
            {hoverUnres > 0 && (
              <>
                <dt>Unresolved</dt>
                <dd className="c-warn">{hoverUnres.toLocaleString()}</dd>
              </>
            )}
            {hoverMetaEntries.map(([k, v]) => (
              <Fragment key={k}>
                <dt>{k}</dt>
                <dd className={isMetaFlag(v) ? 'c-flag' : undefined}>{formatMetaValue(v)}</dd>
              </Fragment>
            ))}
          </dl>
          {hoverErr && <p className="sky-card-err">{hoverErr}</p>}
          <p className="sky-card-hint">Click to trace column lineage</p>
        </div>
      )}

      <footer className="sky-foot">
        <div className="sky-foot-row">
          <div className="sky-foot-left">
            <span className="sky-foot-hint">
              Drag to pan · Scroll to zoom · Click a star
            </span>
            <SizeBySwitch options={sizeOptions} value={sizeBy} onChange={onSizeByChange} />
          </div>
          <div className="sky-counts" role="group" aria-label="Filter stars by layer">
            {scene.hasAnyFlag && (
              <span className="sky-flag-legend">
                <i className="sky-dot is-flag" aria-hidden="true" />
                <span>flagged</span>
              </span>
            )}
            {scene.clusters.map((cl) => {
              const pressed = lockedLayer === cl.name;
              return (
                <button
                  key={cl.name}
                  type="button"
                  className={`sky-layer-chip${pressed ? ' is-pressed' : ''}${activeLayer && activeLayer !== cl.name ? ' is-dim' : ''}`}
                  aria-pressed={pressed}
                  onMouseEnter={() => setPreviewLayer(cl.name)}
                  onMouseLeave={() => setPreviewLayer(null)}
                  onClick={() => setLockedLayer((curr) => (curr === cl.name ? null : cl.name))}
                >
                  <i className={`sky-dot ${layerClass(cl.name)}`} />
                  <span>{cl.name}</span>
                  <b className="tabular">{cl.count.toLocaleString()}</b>
                </button>
              );
            })}
          </div>
        </div>
        {totalTables > 0 && (
          <div className="sky-proportion-bar" aria-hidden="true">
            {scene.clusters.map((cl) => {
              const pct = (cl.count / totalTables) * 100;
              return (
                <span
                  key={cl.name}
                  className={`sky-bar-seg ${layerClass(cl.name)}${activeLayer && activeLayer !== cl.name ? ' is-dim' : ''}`}
                  style={{ width: `${pct}%` }}
                />
              );
            })}
          </div>
        )}
      </footer>
    </main>
  );
}
