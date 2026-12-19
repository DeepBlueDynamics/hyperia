import React, {useEffect, useRef} from 'react';

// Braille water + twinkling stars + floating pixel Ghost — ported directly from
// cli/tui/screen.mjs onto a crisp HiDPI canvas so desktop picker panes share the
// exact same terminal-native aesthetic as `hyperia tui`. Tap F2 to turn off.

const PALETTE: Array<[number, number, number]> = [
  [29, 188, 175],
  [86, 254, 218],
  [38, 178, 241],
  [88, 119, 252],
  [183, 127, 255],
  [235, 142, 239]
];

const RAMP: string[][] = Array.from({length: 48}, (_, i) => {
  const p = (i / 47) * 4.999;
  const a = Math.floor(p);
  const rgb = PALETTE[a].map((v, j) => v + (PALETTE[a + 1][j] - v) * (p - a));
  return Array.from({length: 18}, (_unused, l) => {
    const k = (l + 1) / 15;
    const r = Math.round(Math.min(255, Math.max(0, rgb[0] * k)));
    const g = Math.round(Math.min(255, Math.max(0, rgb[1] * k)));
    const b = Math.round(Math.min(255, Math.max(0, rgb[2] * k)));
    return `rgb(${r},${g},${b})`;
  });
});

const MASKS = [1, 2, 4, 64, 8, 16, 32, 128];

const GHOST_PIX = [
  '   11111   ',
  '  1222221  ',
  ' 122222231 ',
  '12222222231',
  '12200220031',
  '12200220031',
  '12222222231',
  '12422222241',
  '12222223331',
  '12331333131',
  ' 11   11  1'
];

const GHOST_INKS = ['', '#8cffe3', '#5bead4', '#2aafbf', '#ffc292'];
const GHOST_DARK = '#071115';

export interface GhostCanvasProps {
  /** Animate the water & bobbing Ghost (F2 toggles this off). */
  motion: boolean;
  /** Surge the water & show rosy cheeks while Ghost is working. */
  working: boolean;
  /** Dim slightly and hide Ghost when chat transcript fills the space. */
  compact?: boolean;
}

export const GhostCanvas: React.FC<GhostCanvasProps> = ({motion, working, compact = false}) => {
  const wrapRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const wrap = wrapRef.current;
    const canvas = canvasRef.current;
    if (!wrap || !canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    if (!motion) {
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      return;
    }

    let raf = 0;
    let width = 0;
    let height = 0;
    let dpr = window.devicePixelRatio || 1;
    let lastDraw = 0;
    const startMs = performance.now();

    const resize = () => {
      const rect = wrap.getBoundingClientRect();
      width = Math.max(0, Math.floor(rect.width));
      height = Math.max(0, Math.floor(rect.height));
      dpr = window.devicePixelRatio || 1;
      canvas.width = Math.floor(width * dpr);
      canvas.height = Math.floor(height * dpr);
      canvas.style.width = `${width}px`;
      canvas.style.height = `${height}px`;
    };

    resize();
    const ro = new ResizeObserver(resize);
    ro.observe(wrap);

    const draw = (now: number) => {
      raf = requestAnimationFrame(draw);
      // ~18 fps matches screen.mjs's 55ms tick — smooth, ultra-low CPU.
      if (now - lastDraw < 55) return;
      lastDraw = now;
      if (width < 120 || height < 56) {
        ctx.clearRect(0, 0, canvas.width, canvas.height);
        return;
      }

      const t = (now - startMs) / 1000;
      const cellW = 8.4;
      const cellH = 16;
      const w = Math.min(180, Math.max(24, Math.floor(width / cellW)));
      const h = Math.min(50, Math.max(4, Math.floor(height / cellH)));
      const offX = Math.floor((width - w * cellW) / 2);
      const offY = Math.floor((height - h * cellH) / 2);

      ctx.save();
      ctx.scale(dpr, dpr);
      ctx.clearRect(0, 0, width, height);
      ctx.font = '13px ui-monospace, "Cascadia Mono", Consolas, monospace';
      ctx.textBaseline = 'top';

      const waveHeight = Math.min(14, h * 0.65);
      const span = w * 2;
      const depth = Math.round(waveHeight * 2.45);
      const center = h * 0.67;
      const dots = new Uint8Array(w * h);
      const levels = new Uint8Array(w * h);
      const hues = new Uint8Array(w * h);
      const k = t * 0.54 + (working ? 0.22 * Math.sin(5 * t) : 0);

      for (let ix = 0; ix < span; ix++) {
        const u = ix / span;
        for (let j = 0; j < depth; j++) {
          const z = j / depth;
          const a = u * 7.7 + k * 0.51 + z * 3.5;
          const rise =
            Math.sin(a) * 0.12 +
            Math.sin(u * 10.2 - k * 0.62 - z * 2.2) * 0.085 +
            Math.cos(u * 4.3 - z * 5 + k * 0.92) * 0.064;
          const curl = 0.05 * Math.sin(u * 13 + k * 1.4 + z * 5.1);
          const yp = center + waveHeight * ((z - 0.5) * 0.48 + (rise + curl) * (0.68 + 0.65 * Math.abs(u - 0.5)));
          const iy = Math.floor(yp * 4);
          if (iy < 0 || iy >= h * 4) continue;
          const idx = (iy >> 2) * w + (ix >> 1);
          const bloom = 0.6 + 0.4 * Math.cos(z * 6.1 - u * 4 + k * 0.6);
          const level = (1 - Math.abs(z * 2 - 1) ** 2) * (0.53 + 0.41 * bloom) * (0.86 + 0.14 * Math.sin(a + z * 10));
          const skip = (ix + j * 3) % 4;
          if (skip === 0 || (level < 0.28 && (ix + j) % 2)) continue;
          dots[idx] |= MASKS[(ix % 2) * 4 + (iy % 4)];
          const v = Math.round(level * 14 + (0.6 + Math.sin(j + ix * 0.28)) * 0.9);
          if (v >= levels[idx]) {
            levels[idx] = v;
            hues[idx] = Math.max(
              0,
              Math.min(47, Math.round(2 + u * 42 + 4 * Math.sin(k * 0.45 + z * 4) + 1.8 * Math.cos(a)))
            );
          }
        }
      }

      const scaleLevel = compact ? 0.52 : working ? 1.12 : 1;
      for (let i = 0; i < dots.length; i++) {
        if (!dots[i]) continue;
        const col = RAMP[hues[i]][Math.min(17, Math.round(levels[i] * scaleLevel))];
        const gx = i % w;
        const gy = Math.floor(i / w);
        ctx.fillStyle = col;
        ctx.fillText(String.fromCharCode(0x2800 + dots[i]), offX + gx * cellW, offY + gy * cellH);
      }

      // Asynchronous twinkling stars
      const starCount = Math.floor((w * h) / 34);
      for (let n = 1; n < starCount; n++) {
        const sx = Math.floor((Math.sin(n * 483.72) * 0.5 + 0.5) * (w - 1));
        const sy = Math.floor((Math.cos(n * 39.11) * 0.5 + 0.5) * (h - 1));
        if (dots[sy * w + sx]) continue;
        const f = (1 + Math.sin(n * 313 + t * 0.93)) * 0.5;
        ctx.fillStyle = RAMP[Math.floor((sx * 47) / w)][Math.round(f * 7) + 1];
        const ch = n % 13 === 0 ? '✦' : n % 5 === 0 ? '⋆' : '·';
        ctx.fillText(ch, offX + sx * cellW, offY + sy * cellH);
      }

      // Floating pixel Ghost (half-block grid scaled cleanly to cellW x cellH/2)
      if (!compact && h >= 9 && w >= 30) {
        const x0 = Math.round((w - 11) / 2 + 1.65 * Math.sin(0.75 * t));
        const top = Math.round(Math.max(0, center * 2 - waveHeight * 0.35 - 11 + 1.25 * Math.sin(t * 1.85)));
        const blink = t % 5.5 > 3.82 && t % 5.5 < 4.06;
        const ping = (t * 1.6) % 6;
        const halfH = cellH / 2;

        for (let py = 0; py < 11; py++) {
          for (let px = 0; px < 11; px++) {
            let a = GHOST_PIX[py]?.[px];
            if (a === '4' && !working) a = '2';
            if (a === '0' && blink && py === 4) a = '2';
            if (py === 10 && Math.round(ping) % 2 === 1) a = GHOST_PIX[py]?.[10 - px];
            if (!a || a === ' ') continue;
            ctx.fillStyle = a === '0' ? GHOST_DARK : GHOST_INKS[Number(a)];
            ctx.fillRect(
              Math.round(offX + (x0 + px) * cellW),
              Math.round(offY + (top + py) * halfH),
              Math.ceil(cellW),
              Math.ceil(halfH)
            );
          }
        }

        // Flanking sparkles around the Ghost
        const sparkles: Array<[number, number]> = [
          [x0 - 4, Math.floor(top / 2) + 2],
          [x0 + 13, Math.floor(top / 2)],
          [x0 + 15, Math.floor(top / 2) + 3]
        ];
        for (const [sx, sy] of sparkles) {
          if (sx >= 0 && sx < w && sy >= 0 && sy < h) {
            ctx.fillStyle = sx < x0 ? '#6cf8d4' : '#be9bff';
            ctx.fillText(Math.sin(t * 1.3 + sx) > 0.25 ? '✦' : '·', offX + sx * cellW, offY + sy * cellH);
          }
        }
      }

      ctx.restore();
    };

    raf = requestAnimationFrame(draw);
    return () => {
      cancelAnimationFrame(raf);
      ro.disconnect();
    };
  }, [motion, working, compact]);

  return (
    <div ref={wrapRef} className="hy-ghost-canvasWrap" aria-hidden="true">
      <canvas ref={canvasRef} className="hy-ghost-canvas" />
    </div>
  );
};

export default GhostCanvas;
