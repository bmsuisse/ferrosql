import { useEffect, useRef } from 'react';
import { buildDustField, clamp, drawDustField } from '../sky';

export function StarfieldBackdrop({
  seed = 19,
  density = 180,
  alphaScale = 0.65,
}: {
  seed?: number;
  density?: number;
  alphaScale?: number;
}) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const dust = buildDustField(density, seed);
    const reduced =
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;

    let w = 0;
    let h = 0;
    let dpr = 1;
    let raf = 0;
    let dead = false;
    let start = performance.now();

    const resize = () => {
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

    const draw = (now: number) => {
      if (dead || w < 2 || h < 2) return;
      const t = reduced ? 0 : (now - start) * 0.001;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, w, h);
      drawDustField(ctx, dust, w, h, t * 4, Math.sin(t * 0.25) * 6, t, alphaScale);
      if (!reduced && !document.hidden) {
        raf = window.requestAnimationFrame(draw);
      } else {
        raf = 0;
      }
    };

    const onVisibility = () => {
      if (document.hidden) {
        if (raf) {
          window.cancelAnimationFrame(raf);
          raf = 0;
        }
      } else if (!reduced && !raf && !dead) {
        start = performance.now();
        raf = window.requestAnimationFrame(draw);
      }
    };

    resize();
    draw(performance.now());

    const observer = new ResizeObserver(() => {
      resize();
      if (!raf) draw(performance.now());
    });
    observer.observe(canvas);
    document.addEventListener('visibilitychange', onVisibility);

    return () => {
      dead = true;
      if (raf) window.cancelAnimationFrame(raf);
      observer.disconnect();
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [seed, density, alphaScale]);

  return <canvas ref={canvasRef} className="starfield-backdrop" aria-hidden="true" />;
}
