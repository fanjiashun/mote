import { useEffect, useRef } from "react";
import { createRng } from "./explorerUtils";

export interface WaterfallBackdropProps {
  open: boolean;
  colors: string[];
  isDark: boolean;
  reducedMotion: boolean;
}

/**
 * 右侧分栏「克制版 5 层液态星光瀑布」背景 Canvas：
 * - 顶部瀑口涌流、丝绸光帘、重力加速水丝、飞坠星珠、底部星雾深潭；
 * - 严格响应 `document.hidden` 与 `reducedMotion`，卸载时彻底清理 RAF 与 ResizeObserver。
 */
export function WaterfallBackdropCanvas({
  open,
  colors,
  isDark,
  reducedMotion,
}: WaterfallBackdropProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const colorsRef = useRef(colors);
  colorsRef.current = colors;
  const isDarkRef = useRef(isDark);
  isDarkRef.current = isDark;
  const paintStaticRef = useRef<(() => void) | null>(null);

  const particlesRef = useRef<{
    ribbons: Array<{
      xBase: number;
      width: number;
      phase: number;
      freq: number;
      speed: number;
      alpha: number;
      colorIdx: number;
    }>;
    filaments: Array<{
      xRatio: number;
      y: number;
      len: number;
      baseSpeed: number;
      width: number;
      alpha: number;
      colorIdx: number;
    }>;
    droplets: Array<{
      xRatio: number;
      y: number;
      speed: number;
      size: number;
      alpha: number;
      colorIdx: number;
    }>;
    splashes: Array<{
      xRatio: number;
      age: number;
      vx: number;
      jumpH: number;
      size: number;
      alpha: number;
      colorIdx: number;
    }>;
  } | null>(null);

  if (!particlesRef.current) {
    const r = createRng(4242);
    particlesRef.current = {
      ribbons: Array.from({ length: 8 }, (_, i) => ({
        xBase: 0.08 + (i / 7) * 0.84,
        width: 22 + r() * 38,
        phase: r() * Math.PI * 2,
        freq: 1.3 + r() * 1.3,
        speed: 0.9 + r() * 1.1,
        alpha: 0.036 + r() * 0.054,
        colorIdx: i % 3,
      })),
      filaments: Array.from({ length: 82 }, () => ({
        xRatio: 0.04 + r() * 0.92,
        y: r(),
        len: 0.055 + r() * 0.16,
        baseSpeed: 0.0038 + r() * 0.0072,
        width: 0.65 + r() * 1.4,
        alpha: 0.08 + r() * 0.16,
        colorIdx: Math.floor(r() * 3),
      })),
      droplets: Array.from({ length: 22 }, () => ({
        xRatio: 0.06 + r() * 0.88,
        y: r(),
        speed: 0.006 + r() * 0.01,
        size: 1.1 + r() * 1.5,
        alpha: 0.22 + r() * 0.28,
        colorIdx: Math.floor(r() * 3),
      })),
      splashes: Array.from({ length: 42 }, () => ({
        xRatio: 0.06 + r() * 0.88,
        age: r(),
        vx: (r() - 0.5) * 1.2,
        jumpH: 18 + r() * 52,
        size: 1.0 + r() * 2.4,
        alpha: 0.12 + r() * 0.22,
        colorIdx: Math.floor(r() * 3),
      })),
    };
  }

  useEffect(() => {
    if (!open) return;
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    let rafId: number | null = null;
    let active = true;
    let animTime = 0;

    const renderOnce = (advance: boolean) => {
      const parent = canvas.parentElement;
      if (!parent) return;
      const rect = parent.getBoundingClientRect();
      if (rect.width < 80 || rect.height < 120) return;

      const dpr = window.devicePixelRatio || 1;
      const w = Math.floor(rect.width);
      const h = Math.floor(rect.height);
      const cw = Math.floor(w * dpr);
      const ch = Math.floor(h * dpr);
      if (canvas.width !== cw || canvas.height !== ch) {
        canvas.width = cw;
        canvas.height = ch;
      }

      if (advance) animTime += 0.016;
      const light = !isDarkRef.current;
      const cols =
        colorsRef.current.length > 0
          ? colorsRef.current
          : [
              light ? "#0284c7" : "#7dd3fc",
              light ? "#0ea5e9" : "#38bdf8",
              light ? "#7c3aed" : "#c084fc",
            ];
      const parts = particlesRef.current!;

      // 克制透明度系数：保证卡片文字在亮/暗双主题下都清晰易读
      const restraint = light ? 0.48 : 0.68;

      ctx.save();
      ctx.scale(dpr, dpr);
      ctx.clearRect(0, 0, w, h);

      // 层 1：顶部瀑口涌流弧光 + 波光带
      const crestGrad = ctx.createRadialGradient(w * 0.32, -8, 8, w * 0.46, 20, w * 0.7);
      crestGrad.addColorStop(0, light ? cols[0] : "#ffffff");
      crestGrad.addColorStop(0.28, cols[0]);
      crestGrad.addColorStop(1, "transparent");
      ctx.save();
      ctx.globalAlpha = (light ? 0.16 : 0.28) * restraint;
      ctx.fillStyle = crestGrad;
      ctx.fillRect(0, 0, w, 160);
      ctx.restore();

      ctx.save();
      ctx.strokeStyle = light ? cols[0] : "#e0f2fe";
      ctx.globalAlpha = 0.34 * restraint;
      ctx.lineWidth = 1.8;
      ctx.shadowColor = cols[0];
      ctx.shadowBlur = 10;
      ctx.beginPath();
      for (let x = 0; x <= w; x += 14) {
        const y = 2.5 + Math.sin(x * 0.045 + animTime * 3.4) * 2.0;
        if (x === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.stroke();
      ctx.restore();

      // 层 2：丝绸光帘
      for (const rb of parts.ribbons) {
        const col = cols[rb.colorIdx % cols.length];
        const xCenter = rb.xBase * w;
        const g = ctx.createLinearGradient(xCenter - rb.width, 0, xCenter + rb.width, 0);
        g.addColorStop(0, "transparent");
        g.addColorStop(0.5, col);
        g.addColorStop(1, "transparent");
        ctx.save();
        ctx.globalAlpha = rb.alpha * restraint;
        ctx.fillStyle = g;
        ctx.beginPath();
        const segs = 14;
        for (let i = 0; i <= segs; i++) {
          const t = i / segs;
          const y = t * h;
          const wave = Math.sin(t * Math.PI * rb.freq - animTime * rb.speed + rb.phase) * 8;
          const x = xCenter + wave - rb.width * 0.5;
          if (i === 0) ctx.moveTo(x, y);
          else ctx.lineTo(x, y);
        }
        for (let i = segs; i >= 0; i--) {
          const t = i / segs;
          const y = t * h;
          const wave = Math.sin(t * Math.PI * rb.freq - animTime * rb.speed + rb.phase) * 8;
          ctx.lineTo(xCenter + wave + rb.width * 0.5, y);
        }
        ctx.closePath();
        ctx.fill();
        ctx.restore();
      }

      // 层 3：重力加速水丝
      for (const fl of parts.filaments) {
        const gravityBoost = 0.65 + fl.y * 0.85;
        if (advance) {
          fl.y += fl.baseSpeed * gravityBoost;
          if (fl.y - fl.len > 1.04) fl.y = -0.02;
        }
        const x = fl.xRatio * w + Math.sin(fl.y * 5 + animTime * 1.8) * 2.2;
        const y2 = fl.y * h;
        const y1 = (fl.y - fl.len * gravityBoost) * h;
        const col = cols[fl.colorIdx % cols.length];
        const grad = ctx.createLinearGradient(x, y1, x, y2);
        grad.addColorStop(0, "transparent");
        grad.addColorStop(0.65, col);
        grad.addColorStop(1, light ? col : "#ffffff");
        ctx.save();
        ctx.globalAlpha = fl.alpha * restraint;
        ctx.strokeStyle = grad;
        ctx.lineWidth = fl.width;
        ctx.beginPath();
        ctx.moveTo(x, y1);
        ctx.lineTo(x, y2);
        ctx.stroke();
        ctx.restore();
      }

      // 层 4：飞坠星珠
      for (const dr of parts.droplets) {
        if (advance) {
          dr.y += dr.speed * (0.7 + dr.y * 1.05);
          if (dr.y > 1.02) dr.y = 0;
        }
        const x = dr.xRatio * w;
        const y = dr.y * h;
        const col = cols[dr.colorIdx % cols.length];
        ctx.save();
        ctx.globalAlpha = dr.alpha * restraint;
        ctx.fillStyle = light ? col : "#ffffff";
        ctx.shadowColor = col;
        ctx.shadowBlur = 8;
        ctx.beginPath();
        ctx.ellipse(x, y, dr.size * 0.65, dr.size * 1.8, 0, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }

      // 层 5：底部星雾深潭与溅射水花
      const mistGrad = ctx.createRadialGradient(w * 0.5, h + 10, 10, w * 0.5, h - 10, w * 0.72);
      mistGrad.addColorStop(0, light ? cols[0] : "#ffffff");
      mistGrad.addColorStop(0.26, cols[cols.length - 1]);
      mistGrad.addColorStop(1, "transparent");
      ctx.save();
      ctx.globalAlpha = (light ? 0.16 : 0.28) * restraint;
      ctx.fillStyle = mistGrad;
      ctx.fillRect(0, h - 150, w, 150);
      ctx.restore();

      for (const sp of parts.splashes) {
        if (advance) {
          sp.age += 0.013;
          if (sp.age >= 1) sp.age = 0;
        }
        const prog = sp.age;
        const lift = 4 * prog * (1 - prog) * sp.jumpH;
        const sx = sp.xRatio * w + sp.vx * prog * 22;
        const sy = h - 10 - lift;
        const fade = Math.sin(prog * Math.PI);
        const col = cols[sp.colorIdx % cols.length];
        ctx.save();
        ctx.globalAlpha = sp.alpha * fade * restraint;
        ctx.fillStyle = prog < 0.35 && !light ? "#ffffff" : col;
        ctx.shadowColor = col;
        ctx.shadowBlur = 6;
        ctx.beginPath();
        ctx.arc(sx, sy, sp.size * (0.6 + prog * 0.8), 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }

      ctx.restore();
    };

    paintStaticRef.current = () => {
      if (active && !document.hidden) renderOnce(false);
    };

    const stopLoop = () => {
      if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
      }
    };

    const tick = () => {
      if (!active || document.hidden) {
        rafId = null;
        return;
      }
      renderOnce(true);
      rafId = requestAnimationFrame(tick);
    };

    const startOrPaint = () => {
      if (!active || document.hidden) return;
      if (reducedMotion) {
        stopLoop();
        renderOnce(false);
        return;
      }
      if (rafId === null) {
        rafId = requestAnimationFrame(tick);
      }
    };

    const onVisibility = () => {
      if (document.hidden) stopLoop();
      else startOrPaint();
    };

    startOrPaint();
    document.addEventListener("visibilitychange", onVisibility);

    let observer: ResizeObserver | null = null;
    if (canvas.parentElement) {
      observer = new ResizeObserver(() => {
        if (!document.hidden && reducedMotion) renderOnce(false);
      });
      observer.observe(canvas.parentElement);
    }

    return () => {
      active = false;
      paintStaticRef.current = null;
      stopLoop();
      document.removeEventListener("visibilitychange", onVisibility);
      observer?.disconnect();
    };
  }, [open, reducedMotion]);

  // 静态减动效模式下，主题或色板变更时无闪烁重绘单帧
  useEffect(() => {
    if (open && reducedMotion) {
      paintStaticRef.current?.();
    }
  }, [open, reducedMotion, isDark, colors]);

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      className="pointer-events-none absolute inset-0 block h-full w-full"
    />
  );
}
