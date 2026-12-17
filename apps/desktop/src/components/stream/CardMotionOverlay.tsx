import { useEffect, useRef, useState } from "react";

export interface RectSnapshot {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface MergeMotionPayload {
  id: string;
  kind: "merge";
  from: RectSnapshot;
  to: RectSnapshot;
}

export interface SplitMotionPayload {
  id: string;
  kind: "split";
  source: RectSnapshot;
}

export type CardMotionEvent = MergeMotionPayload | SplitMotionPayload;

type MotionListener = (ev: CardMotionEvent) => void;

const listeners = new Set<MotionListener>();
let motionSeq = 0;

/** 合并临界点：小人打包(0~300ms) + 沿贝塞尔曲线抱包走向目标卡(300~820ms) */
export const MERGE_DELIVER_MS = 820;
/** 拆分临界点：小人持剪刀沿中线咔嚓裁断(0~480ms) */
export const SPLIT_CUT_MS = 480;

export function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || !window.matchMedia) return false;
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

function clampRectToViewport(rect: RectSnapshot): RectSnapshot {
  const vw = typeof window !== "undefined" ? window.innerWidth : 1024;
  const vh = typeof window !== "undefined" ? window.innerHeight : 768;
  const clampedTop =
    Math.max(56, Math.min(vh - 56, rect.top + rect.height / 2)) - rect.height / 2;
  const clampedLeft = Math.max(20, Math.min(vw - 20 - rect.width, rect.left));
  return {
    left: clampedLeft,
    top: clampedTop,
    width: Math.max(180, Math.min(rect.width, vw - 40)),
    height: Math.max(52, Math.min(rect.height, 260)),
  };
}

export function captureCardRect(noteId: string): RectSnapshot | null {
  if (typeof document === "undefined") return null;
  const el = document.getElementById(`stream-card-${noteId}`);
  if (!el) return null;
  const r = el.getBoundingClientRect();
  if (r.width <= 0 || r.height <= 0) return null;
  return { left: r.left, top: r.top, width: r.width, height: r.height };
}

export function emitMergeMotion(from: RectSnapshot | null, to: RectSnapshot | null): number {
  if (prefersReducedMotion()) return 0;
  const vw = typeof window !== "undefined" ? window.innerWidth : 1024;
  const vh = typeof window !== "undefined" ? window.innerHeight : 768;
  const fallbackFrom: RectSnapshot = {
    left: vw / 2 - 220,
    top: vh * 0.45,
    width: 440,
    height: 96,
  };
  const fallbackTo: RectSnapshot = {
    left: vw / 2 - 220,
    top: vh * 0.28,
    width: 440,
    height: 96,
  };
  const ev: MergeMotionPayload = {
    id: `merge-${++motionSeq}-${Date.now()}`,
    kind: "merge",
    from: clampRectToViewport(from ?? fallbackFrom),
    to: clampRectToViewport(to ?? fallbackTo),
  };
  listeners.forEach((fn) => fn(ev));
  return MERGE_DELIVER_MS;
}

export function emitSplitMotion(source: RectSnapshot | null): number {
  if (prefersReducedMotion()) return 0;
  const vw = typeof window !== "undefined" ? window.innerWidth : 1024;
  const vh = typeof window !== "undefined" ? window.innerHeight : 768;
  const fallbackSource: RectSnapshot = {
    left: vw / 2 - 240,
    top: vh * 0.4,
    width: 480,
    height: 120,
  };
  const ev: SplitMotionPayload = {
    id: `split-${++motionSeq}-${Date.now()}`,
    kind: "split",
    source: clampRectToViewport(source ?? fallbackSource),
  };
  listeners.forEach((fn) => fn(ev));
  return SPLIT_CUT_MS;
}

function easeOutCubic(t: number): number {
  const k = 1 - Math.max(0, Math.min(1, t));
  return 1 - k * k * k;
}

function easeInOutCubic(t: number): number {
  const x = Math.max(0, Math.min(1, t));
  return x < 0.5 ? 4 * x * x * x : 1 - Math.pow(-2 * x + 2, 3) / 2;
}

function easeInOutQuad(t: number): number {
  const x = Math.max(0, Math.min(1, t));
  return x < 0.5 ? 2 * x * x : 1 - Math.pow(-2 * x + 2, 2) / 2;
}

function clamp01(v: number): number {
  return v < 0 ? 0 : v > 1 ? 1 : v;
}

/**
 * 120Hz 纯 GPU 非阻塞纸艺小人浮层：
 * - 零 Layout 重排（只改 transform / opacity），零动画期间 React 重渲染；
 * - 单一连续小人实体，真二次贝塞尔曲线 + 脚步与速度耦合 + 重力纸屑；
 * - 全程 pointer-events-none，绝不阻挡点击、打字或滚动。
 */
export function CardMotionOverlay() {
  const [events, setEvents] = useState<CardMotionEvent[]>([]);

  useEffect(() => {
    const timers = new Set<ReturnType<typeof setTimeout>>();
    const onMotion: MotionListener = (ev) => {
      setEvents((prev) => [...prev.slice(-3), ev]);
      const ttl = ev.kind === "merge" ? 1080 : 720;
      const timer = setTimeout(() => {
        timers.delete(timer);
        setEvents((prev) => prev.filter((item) => item.id !== ev.id));
      }, ttl);
      timers.add(timer);
    };
    listeners.add(onMotion);
    return () => {
      listeners.delete(onMotion);
      timers.forEach((t) => clearTimeout(t));
      timers.clear();
    };
  }, []);

  if (events.length === 0) return null;

  return (
    <div
      aria-hidden="true"
      className="pointer-events-none fixed inset-0 z-50 overflow-hidden select-none"
    >
      {events.map((ev) =>
        ev.kind === "merge" ? (
          <MergeWorkerScene key={ev.id} ev={ev} />
        ) : (
          <SplitCutterScene key={ev.id} ev={ev} />
        ),
      )}
    </div>
  );
}

/**
 * 合并小剧场（纯 rAF + GPU 合成，0 次中途重排）：
 * - 0 ~ 300ms：源卡纯 scale 折缩为小纸包，同一个小人原地捆扎并亮起星点；
 * - 300 ~ 820ms：同一小人无缝切入抱包态，沿二次贝塞尔曲线快步走向目标卡落位（提前计入源卡塌缩偏移，0 像素跳动）；
 * - 820 ~ 1020ms：抵达合入瞬间泛起涟漪，小人轻盈收尾淡出。
 */
function MergeWorkerScene({ ev }: { ev: MergeMotionPayload }) {
  const cardFoldRef = useRef<HTMLDivElement | null>(null);
  const ribbonRef = useRef<HTMLDivElement | null>(null);
  const sparkRef = useRef<HTMLDivElement | null>(null);
  const workerWrapRef = useRef<HTMLDivElement | null>(null);
  const packArmsRef = useRef<SVGGElement | null>(null);
  const carryGroupRef = useRef<SVGGElement | null>(null);
  const legARef = useRef<SVGPathElement | null>(null);
  const legBRef = useRef<SVGPathElement | null>(null);
  const trailPathRef = useRef<SVGPathElement | null>(null);
  const rippleRef = useRef<HTMLDivElement | null>(null);

  const startX = ev.from.left + ev.from.width / 2;
  const startY = ev.from.top + ev.from.height / 2;
  // 若源卡在目标卡上方，源卡平滑塌缩后目标卡会上移 (from.height + 10px)，终点提前对齐避免跳变
  const collapseShiftY = ev.from.top + 8 < ev.to.top ? ev.from.height + 10 : 0;
  const endX = ev.to.left + ev.to.width / 2;
  const endY = Math.max(72, ev.to.top + ev.to.height / 2 - collapseShiftY);

  const dx = endX - startX;
  const dy = endY - startY;
  const arcOffsetX = Math.abs(dx) < 48 ? (dy >= 0 ? 48 : -48) : dx * 0.14;
  const ctrlX = (startX + endX) / 2 + arcOffsetX;
  const ctrlY = (startY + endY) / 2;
  const facingSign = dx < -12 || (Math.abs(dx) <= 12 && arcOffsetX < 0) ? -1 : 1;

  // 小人原地打包时站在包裹稍偏一侧，迈步时直接从该位置无缝起跑
  const workerStartX = startX - facingSign * 14;
  const workerStartY = startY - 2;
  const workerEndX = endX;
  const workerEndY = endY - 2;
  const workerCtrlX = (workerStartX + workerEndX) / 2 + arcOffsetX;
  const workerCtrlY = (workerStartY + workerEndY) / 2;

  useEffect(() => {
    let rafId = 0;
    const t0 = performance.now();
    const PACK_END = 300;
    const WALK_END = MERGE_DELIVER_MS; // 820ms
    const TOTAL = 1020;

    const targetScaleX = 34 / ev.from.width;
    const targetScaleY = 26 / ev.from.height;

    const trailEl = trailPathRef.current;
    const trailLen = trailEl ? trailEl.getTotalLength() : 0;
    if (trailEl && trailLen > 0) {
      trailEl.style.strokeDasharray = `${trailLen}`;
      trailEl.style.strokeDashoffset = `${trailLen}`;
    }

    const tick = (now: number) => {
      const elapsed = now - t0;

      // 1. 源卡片纯 GPU scale 折纸成小纸包（0 ~ 310ms）
      const foldEl = cardFoldRef.current;
      if (foldEl) {
        const p = clamp01(elapsed / PACK_END);
        const e = easeInOutCubic(p);
        const sx = 1 + (targetScaleX - 1) * e;
        const sy = 1 + (targetScaleY - 1) * e;
        // 折成小包后顺手移向小人怀中
        const shiftX = facingSign * 10 * e;
        const opacity =
          elapsed < 260 ? 0.92 : clamp01(1 - (elapsed - 260) / 55) * 0.92;
        foldEl.style.transform = `translate3d(${shiftX.toFixed(2)}px, 0px, 0) scale(${sx.toFixed(4)}, ${sy.toFixed(4)})`;
        foldEl.style.opacity = `${opacity.toFixed(3)}`;
      }

      if (ribbonRef.current) {
        const rp = clamp01((elapsed - 60) / 180);
        ribbonRef.current.style.opacity = `${(rp * 0.92).toFixed(3)}`;
      }

      // 2. 打包完成小星点（210 ~ 400ms）
      if (sparkRef.current) {
        const sp = clamp01((elapsed - 210) / 190);
        const alpha = sp <= 0 || sp >= 1 ? 0 : Math.sin(sp * Math.PI);
        const lift = -12 * easeOutCubic(sp);
        const sc = 0.65 + 0.5 * Math.sin(sp * Math.PI);
        sparkRef.current.style.opacity = `${alpha.toFixed(3)}`;
        sparkRef.current.style.transform = `translate3d(${(startX - 12).toFixed(1)}px, ${(startY - 34 + lift).toFixed(1)}px, 0) scale(${sc.toFixed(3)})`;
      }

      // 3. 单一连续小人：打包 -> 无缝抱包沿真二次贝塞尔走 -> 抵达轻盈淡出
      const workerEl = workerWrapRef.current;
      if (workerEl) {
        let wx = workerStartX;
        let wy = workerStartY;
        let tiltDeg = 0;
        let bobY = 0;
        let opacity = 1;
        let scale = 1;

        if (elapsed < PACK_END) {
          // 打包阶段：入场弹性 + 原地微幅前倾捆扎
          const intro = easeOutCubic(clamp01(elapsed / 95));
          opacity = intro;
          scale = 0.86 + 0.14 * intro;
          const packP = elapsed / PACK_END;
          tiltDeg = facingSign * (5 + Math.sin(packP * Math.PI * 4) * 3.5);
          bobY = Math.abs(Math.sin(packP * Math.PI * 2)) * -1.8;

          if (packArmsRef.current) {
            const armAngle = Math.sin(packP * Math.PI * 4) * 14;
            packArmsRef.current.style.opacity = "1";
            packArmsRef.current.style.transform = `rotate(${armAngle.toFixed(1)}deg)`;
          }
          if (carryGroupRef.current) carryGroupRef.current.style.opacity = "0";
          if (legARef.current) legARef.current.style.transform = "rotate(0deg)";
          if (legBRef.current) legBRef.current.style.transform = "rotate(0deg)";
        } else if (elapsed <= WALK_END) {
          // 行走阶段：真二次贝塞尔参数插值 + 速度耦合步伐摆动与身体惯性前倾
          const u = clamp01((elapsed - PACK_END) / (WALK_END - PACK_END));
          const s = easeInOutCubic(u);
          const inv = 1 - s;
          wx = inv * inv * workerStartX + 2 * inv * s * workerCtrlX + s * s * workerEndX;
          wy = inv * inv * workerStartY + 2 * inv * s * workerCtrlY + s * s * workerEndY;

          // 瞬时速度因子（两头为 0，中段最大 = 1）
          const speedFactor = Math.sin(u * Math.PI);
          // 步频随曲线进度自然推进（共 4.5 步），两头平滑收脚站稳
          const stridePhase = s * Math.PI * 5;
          const legSwing = Math.sin(stridePhase) * 24 * Math.min(1, speedFactor * 1.45);
          bobY = -Math.abs(Math.sin(stridePhase)) * 3.4 * speedFactor;
          tiltDeg = facingSign * (7.5 * speedFactor);

          // 打包双臂平滑淡出，抱包双臂无缝亮起
          const blend = clamp01((elapsed - PACK_END) / 55);
          if (packArmsRef.current) packArmsRef.current.style.opacity = `${(1 - blend).toFixed(2)}`;
          if (carryGroupRef.current) carryGroupRef.current.style.opacity = `${blend.toFixed(2)}`;
          if (legARef.current) legARef.current.style.transform = `rotate(${legSwing.toFixed(1)}deg)`;
          if (legBRef.current) legBRef.current.style.transform = `rotate(${(-legSwing).toFixed(1)}deg)`;
        } else {
          // 抵达收尾（820 ~ 1020ms）：稳稳站住并轻盈淡出
          const out = easeOutCubic(clamp01((elapsed - WALK_END) / (TOTAL - WALK_END)));
          wx = workerEndX;
          wy = workerEndY - out * 6;
          opacity = 1 - out;
          scale = 1 - out * 0.12;
          if (packArmsRef.current) packArmsRef.current.style.opacity = "0";
          if (carryGroupRef.current) carryGroupRef.current.style.opacity = "1";
          if (legARef.current) legARef.current.style.transform = "rotate(0deg)";
          if (legBRef.current) legBRef.current.style.transform = "rotate(0deg)";
        }

        workerEl.style.opacity = `${opacity.toFixed(3)}`;
        workerEl.style.transform = `translate3d(${(wx - 28).toFixed(2)}px, ${(wy - 28 + bobY).toFixed(2)}px, 0) scale(${(scale * facingSign).toFixed(4)}, ${scale.toFixed(4)}) rotate(${(tiltDeg * facingSign).toFixed(2)}deg)`;
      }

      // 4. 轻柔虚线轨迹同步描绘与淡出
      if (trailEl && trailLen > 0) {
        const u = clamp01((elapsed - PACK_END) / (WALK_END - PACK_END));
        const s = easeInOutCubic(u);
        const tailFade =
          elapsed < WALK_END ? Math.min(1, u * 3) * 0.36 : clamp01(1 - (elapsed - WALK_END) / 180) * 0.36;
        trailEl.style.strokeDashoffset = `${(trailLen * (1 - s)).toFixed(2)}`;
        trailEl.style.opacity = `${tailFade.toFixed(3)}`;
      }

      // 5. 抵达目标卡涟漪（790 ~ 1020ms，精准对齐 820ms DOM 合入）
      if (rippleRef.current) {
        const rp = clamp01((elapsed - 790) / 230);
        const alpha = rp <= 0 || rp >= 1 ? 0 : (1 - rp) * 0.58;
        const sc = 0.4 + easeOutCubic(rp) * 1.45;
        rippleRef.current.style.opacity = `${alpha.toFixed(3)}`;
        rippleRef.current.style.transform = `translate3d(${(endX - 22).toFixed(1)}px, ${(endY - 22).toFixed(1)}px, 0) scale(${sc.toFixed(3)})`;
      }

      if (elapsed < TOTAL) {
        rafId = requestAnimationFrame(tick);
      }
    };

    rafId = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(rafId);
  }, [
    ev.from.height,
    ev.from.width,
    facingSign,
    startX,
    startY,
    endX,
    endY,
    workerStartX,
    workerStartY,
    workerCtrlX,
    workerCtrlY,
    workerEndX,
    workerEndY,
  ]);

  return (
    <div className="pointer-events-none fixed inset-0">
      {/* 1. 纯 GPU scale 折纸源卡片（不改变 left/top/width/height，零重排） */}
      <div
        ref={cardFoldRef}
        style={{
          position: "fixed",
          left: ev.from.left,
          top: ev.from.top,
          width: ev.from.width,
          height: ev.from.height,
          transformOrigin: "center center",
          willChange: "transform, opacity",
        }}
        className="rounded-[14px] border border-[var(--mote-accent)]/45 bg-[var(--mote-card-fresh)]"
      >
        <div ref={ribbonRef} style={{ opacity: 0 }} className="relative h-full w-full">
          <span className="absolute inset-y-0 left-1/2 w-[4px] -translate-x-1/2 bg-[var(--mote-accent)]/80" />
          <span className="absolute inset-x-0 top-1/2 h-[4px] -translate-y-1/2 bg-[var(--mote-accent)]/80" />
        </div>
      </div>

      {/* 2. 贝塞尔轨迹线 */}
      <svg className="fixed inset-0 h-full w-full overflow-visible">
        <path
          ref={trailPathRef}
          d={`M ${workerStartX} ${workerStartY} Q ${ctrlX} ${ctrlY} ${workerEndX} ${workerEndY}`}
          fill="none"
          stroke="var(--mote-accent)"
          strokeWidth="1.5"
          strokeLinecap="round"
          style={{ opacity: 0 }}
        />
      </svg>

      {/* 3. 打包完成星芒 */}
      <div
        ref={sparkRef}
        style={{ opacity: 0, willChange: "transform, opacity" }}
        className="fixed left-0 top-0"
      >
        <svg width="24" height="18" viewBox="0 0 24 18" fill="none">
          <path
            d="M12 2V6M6 5L8.5 7.5M18 5L15.5 7.5"
            stroke="var(--mote-accent)"
            strokeWidth="1.8"
            strokeLinecap="round"
          />
        </svg>
      </div>

      {/* 4. 单一连续纸艺小人（打包与抱包行走无缝切换） */}
      <div
        ref={workerWrapRef}
        style={{
          opacity: 0,
          transformOrigin: "28px 28px",
          willChange: "transform, opacity",
        }}
        className="fixed left-0 top-0"
      >
        <svg width="56" height="54" viewBox="0 0 56 54" fill="none">
          {/* 头部 */}
          <circle
            cx="21"
            cy="11.5"
            r="5.2"
            fill="var(--mote-card-fresh)"
            stroke="var(--mote-text)"
            strokeWidth="1.9"
          />
          {/* 围巾 */}
          <path
            d="M17 17C14 17.6 11.4 16.9 9.5 18.6"
            stroke="var(--mote-accent)"
            strokeWidth="2.3"
            strokeLinecap="round"
          />
          {/* 躯干 */}
          <path
            d="M21 17L20.5 32"
            stroke="var(--mote-text)"
            strokeWidth="2"
            strokeLinecap="round"
          />

          {/* 姿态 A：打包捆扎双臂 */}
          <g
            ref={packArmsRef}
            style={{ transformOrigin: "21px 22px" }}
          >
            <path
              d="M21 21.5L31 23.5L37 20.5"
              stroke="var(--mote-text)"
              strokeWidth="1.9"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
            <path
              d="M21 23.5L29.5 28L36 26.5"
              stroke="var(--mote-text)"
              strokeWidth="1.9"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </g>

          {/* 姿态 B：怀抱丝带小纸包 */}
          <g ref={carryGroupRef} style={{ opacity: 0 }}>
            <g transform="translate(27.5 16.5)">
              <rect
                x="0"
                y="0"
                width="20"
                height="16"
                rx="3.5"
                fill="var(--mote-card-fresh)"
                stroke="var(--mote-accent)"
                strokeWidth="1.7"
              />
              <path
                d="M10 0.5V15.5M0.5 8H19.5"
                stroke="var(--mote-accent)"
                strokeWidth="1.4"
              />
              <path
                d="M10 0.5C8.2 -2.2 6 -1.5 7.2 0.4M10 0.5C11.8 -2.2 14 -1.5 12.8 0.4"
                stroke="var(--mote-accent)"
                strokeWidth="1.3"
                strokeLinecap="round"
              />
            </g>
            <path
              d="M21 22L28.5 24.2M21 24.5L28.5 29.2"
              stroke="var(--mote-text)"
              strokeWidth="1.9"
              strokeLinecap="round"
            />
          </g>

          {/* 双腿（以髋关节 20.5, 32 为圆心由 rAF 驱动正弦步伐） */}
          <path
            ref={legARef}
            d="M20.5 32L15 45.5"
            stroke="var(--mote-text)"
            strokeWidth="2"
            strokeLinecap="round"
            style={{ transformOrigin: "20.5px 32px" }}
          />
          <path
            ref={legBRef}
            d="M20.5 32L26 45.5"
            stroke="var(--mote-text)"
            strokeWidth="2"
            strokeLinecap="round"
            style={{ transformOrigin: "20.5px 32px" }}
          />
        </svg>
      </div>

      {/* 5. 抵达融入涟漪 */}
      <div
        ref={rippleRef}
        style={{ opacity: 0, willChange: "transform, opacity" }}
        className="fixed left-0 top-0 h-11 w-11 rounded-full border-2 border-[var(--mote-accent)]/70 bg-[var(--mote-accent-soft)]"
      />
    </div>
  );
}

/**
 * 拆分小剧场（纯 rAF + GPU 合成，干脆 0.66s）：
 * - 0 ~ 480ms：小人沿中线疾走，剪刀按行走距离同步咔嚓开合，切口微光紧贴刀尖 scaleX 延伸，纸屑在刀尖划过那一帧按重力抛物线飘落；
 * - 480ms：剪断最后一厘米，Store 同步一分为二；
 * - 480 ~ 660ms：小人与切口轻快淡出。
 */
function SplitCutterScene({ ev }: { ev: SplitMotionPayload }) {
  const guideLineRef = useRef<HTMLDivElement | null>(null);
  const cutGlowRef = useRef<HTMLDivElement | null>(null);
  const cutterWrapRef = useRef<HTMLDivElement | null>(null);
  const bladeTopRef = useRef<SVGPathElement | null>(null);
  const bladeBotRef = useRef<SVGPathElement | null>(null);
  const legARef = useRef<SVGPathElement | null>(null);
  const legBRef = useRef<SVGPathElement | null>(null);
  const scrapRefs = useRef<Array<HTMLSpanElement | null>>([]);

  const cutY = ev.source.top + ev.source.height * 0.52;
  const startX = ev.source.left + 8;
  const cutWidth = Math.max(120, ev.source.width - 20);

  const scraps = [
    { triggerAt: 0.22, vx: -26, vy: -32, rotSpeed: -190 },
    { triggerAt: 0.45, vx: 28, vy: -38, rotSpeed: 220 },
    { triggerAt: 0.68, vx: -22, vy: -34, rotSpeed: -240 },
    { triggerAt: 0.88, vx: 30, vy: -28, rotSpeed: 180 },
  ];

  useEffect(() => {
    let rafId = 0;
    const t0 = performance.now();
    const CUT_END = SPLIT_CUT_MS; // 480ms
    const TOTAL = 660;
    const GRAVITY = 280; // px/s^2

    const tick = (now: number) => {
      const elapsed = now - t0;
      const u = clamp01(elapsed / CUT_END);
      const p = easeInOutQuad(u);
      const bladeTipX = startX + cutWidth * p;

      // 1. 虚线导轨 + 紧贴刀尖的纯 GPU scaleX 微光切口
      const fadeOut = elapsed <= CUT_END ? 1 : clamp01(1 - (elapsed - CUT_END) / (TOTAL - CUT_END));
      if (guideLineRef.current) {
        const intro = clamp01(elapsed / 65);
        guideLineRef.current.style.opacity = `${(intro * fadeOut * 0.52).toFixed(3)}`;
      }
      if (cutGlowRef.current) {
        cutGlowRef.current.style.transform = `scaleX(${Math.max(0.001, p).toFixed(4)})`;
        cutGlowRef.current.style.opacity = `${(0.92 * fadeOut).toFixed(3)}`;
      }

      // 2. 小人持剪刀疾走（刀尖严格落在 bladeTipX）
      if (cutterWrapRef.current) {
        const intro = easeOutCubic(clamp01(elapsed / 70));
        const speed = Math.sin(u * Math.PI);
        const stride = p * Math.PI * 5.5;
        const bobY = -Math.abs(Math.sin(stride)) * 2.8 * speed;
        const extraX = elapsed > CUT_END ? (1 - fadeOut) * 10 : 0;
        const liftY = elapsed > CUT_END ? -(1 - fadeOut) * 5 : 0;
        const sc = (0.9 + 0.1 * intro) * (0.88 + 0.12 * fadeOut);

        // SVG 里剪刀尖在 x=46, y=24 处
        const tx = bladeTipX - 46 + extraX;
        const ty = cutY - 24 + bobY + liftY;
        cutterWrapRef.current.style.opacity = `${(intro * fadeOut).toFixed(3)}`;
        cutterWrapRef.current.style.transform = `translate3d(${tx.toFixed(2)}px, ${ty.toFixed(2)}px, 0) scale(${sc.toFixed(3)})`;

        // 剪刀开合与前进进度精准耦合（约 4 次利落咔嚓）
        const snip = Math.abs(Math.sin(p * Math.PI * 4.5));
        const bladeAngle = (1 - snip) * 14;
        if (bladeTopRef.current) {
          bladeTopRef.current.style.transform = `rotate(${bladeAngle.toFixed(1)}deg)`;
        }
        if (bladeBotRef.current) {
          bladeBotRef.current.style.transform = `rotate(${(-bladeAngle).toFixed(1)}deg)`;
        }
        const legSwing = Math.sin(stride) * 24 * Math.min(1, speed * 1.5);
        if (legARef.current) legARef.current.style.transform = `rotate(${legSwing.toFixed(1)}deg)`;
        if (legBRef.current) legBRef.current.style.transform = `rotate(${(-legSwing).toFixed(1)}deg)`;
      }

      // 3. 刀尖经过时触发真实抛物线重力纸屑
      scraps.forEach((s, idx) => {
        const el = scrapRefs.current[idx];
        if (!el) return;
        const triggerMs = s.triggerAt * CUT_END * 0.92;
        if (elapsed < triggerMs) {
          el.style.opacity = "0";
          return;
        }
        const dt = (elapsed - triggerMs) / 1000;
        const life = clamp01(dt / 0.34);
        const sx = startX + cutWidth * s.triggerAt + s.vx * dt;
        const sy = cutY + s.vy * dt + 0.5 * GRAVITY * dt * dt;
        const rot = s.rotSpeed * dt;
        const alpha = life >= 1 ? 0 : Math.sin((1 - life) * Math.PI * 0.5) * 0.88;
        el.style.opacity = `${alpha.toFixed(3)}`;
        el.style.transform = `translate3d(${sx.toFixed(1)}px, ${sy.toFixed(1)}px, 0) rotate(${rot.toFixed(1)}deg)`;
      });

      if (elapsed < TOTAL) {
        rafId = requestAnimationFrame(tick);
      }
    };

    rafId = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(rafId);
  }, [cutWidth, cutY, startX]);

  return (
    <div className="pointer-events-none fixed inset-0">
      {/* 虚线裁切轨 */}
      <div
        ref={guideLineRef}
        style={{
          position: "fixed",
          left: startX,
          top: cutY,
          width: cutWidth,
          borderTop: "1.5px dashed var(--mote-text-muted)",
          opacity: 0,
          willChange: "opacity",
        }}
      />

      {/* 纯 GPU scaleX 切口微光（紧贴剪刀尖端，120Hz 零锯齿） */}
      <div
        ref={cutGlowRef}
        style={{
          position: "fixed",
          left: startX,
          top: cutY - 0.5,
          width: cutWidth,
          height: 2,
          borderRadius: 999,
          background: "var(--mote-accent)",
          transformOrigin: "left center",
          transform: "scaleX(0.001)",
          opacity: 0,
          willChange: "transform, opacity",
        }}
      />

      {/* 纸艺小人持剪刀 */}
      <div
        ref={cutterWrapRef}
        style={{
          opacity: 0,
          transformOrigin: "46px 24px",
          willChange: "transform, opacity",
        }}
        className="fixed left-0 top-0"
      >
        <svg width="58" height="50" viewBox="0 0 58 50" fill="none">
          <circle
            cx="17"
            cy="10.5"
            r="5"
            fill="var(--mote-card-fresh)"
            stroke="var(--mote-text)"
            strokeWidth="1.9"
          />
          <path
            d="M13 15.8C10 16.4 7.5 15.6 5.8 17.4"
            stroke="var(--mote-accent)"
            strokeWidth="2.2"
            strokeLinecap="round"
          />
          <path
            d="M17 15.8L19.5 29"
            stroke="var(--mote-text)"
            strokeWidth="2"
            strokeLinecap="round"
          />
          <path
            d="M18.2 21L30 24.2"
            stroke="var(--mote-text)"
            strokeWidth="1.9"
            strokeLinecap="round"
          />
          {/* 剪刀（以 33, 24.2 轴心开合） */}
          <circle cx="30" cy="21.8" r="2.2" stroke="var(--mote-accent)" strokeWidth="1.5" />
          <circle cx="30" cy="26.6" r="2.2" stroke="var(--mote-accent)" strokeWidth="1.5" />
          <path
            ref={bladeTopRef}
            d="M33 24.2L46 20.4"
            stroke="var(--mote-accent)"
            strokeWidth="1.9"
            strokeLinecap="round"
            style={{ transformOrigin: "33px 24.2px" }}
          />
          <path
            ref={bladeBotRef}
            d="M33 24.2L46 28"
            stroke="var(--mote-accent)"
            strokeWidth="1.9"
            strokeLinecap="round"
            style={{ transformOrigin: "33px 24.2px" }}
          />
          <path
            ref={legARef}
            d="M19.5 29L14 42"
            stroke="var(--mote-text)"
            strokeWidth="2"
            strokeLinecap="round"
            style={{ transformOrigin: "19.5px 29px" }}
          />
          <path
            ref={legBRef}
            d="M19.5 29L25.5 42"
            stroke="var(--mote-text)"
            strokeWidth="2"
            strokeLinecap="round"
            style={{ transformOrigin: "19.5px 29px" }}
          />
        </svg>
      </div>

      {/* 重力抛物线纸屑 */}
      {scraps.map((_, idx) => (
        <span
          key={idx}
          ref={(el) => {
            scrapRefs.current[idx] = el;
          }}
          style={{ opacity: 0, willChange: "transform, opacity" }}
          className="fixed left-0 top-0 h-1.5 w-2 rounded-[1.5px] border border-[var(--mote-accent)]/55 bg-[var(--mote-card-fresh)]"
        />
      ))}
    </div>
  );
}
