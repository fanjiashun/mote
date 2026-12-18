import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Minus, Plus, RotateCcw, Sparkles } from "lucide-react";
import type { Locale } from "@/i18n";
import type { StreamExplorerNode } from "@/types/explorer";
import {
  createRng,
  formatMonthShort,
  getExplorerCopy,
  getStreamSpectrumColor,
  hashString,
  isStreamLitAtDate,
} from "./explorerUtils";

export interface StarTransferEffect {
  id: number;
  fromTopic: string | null;
  toTopic: string;
}

export interface StreamConstellationGraphProps {
  streams: StreamExplorerNode[];
  totalStreamCount: number;
  isTruncated: boolean;
  selectedTopics: string[];
  query: string;
  isFiltering: boolean;
  waterfallOpen: boolean;
  locale: Locale;
  isDark: boolean;
  reducedMotion: boolean;
  climbCutoffDate?: string | null;
  climbPlaying?: boolean;
  transferEffect?: StarTransferEffect | null;
  resetSignal?: number;
  onToggleTopic: (topic: string) => void;
  onTogglePin?: (topic: string) => void;
  onRequestMerge?: (fromTopic: string, targetTopic: string) => void;
}

interface SatelliteSpec {
  orbitR: number;
  tilt: number;
  cosR: number;
  sinR: number;
  angle: number;
  speed: number;
  size: number;
}

interface StarBody {
  name: string;
  baseNx: number;
  baseNy: number;
  nx: number;
  ny: number;
  x: number;
  y: number;
  r: number;
  phase: number;
  satellites: SatelliteSpec[];
  initialized: boolean;
}

interface BgStar {
  x: number;
  y: number;
  size: number;
  alpha: number;
  speed: number;
  phase: number;
  depth: number;
}

interface RippleEffect {
  x: number;
  y: number;
  color: string;
  bornAt: number;
  big: boolean;
}

interface MeteorEffect {
  x: number;
  y: number;
  vx: number;
  vy: number;
  life: number;
  maxLife: number;
}

interface ActiveTransfer {
  fromX: number;
  fromY: number;
  toX: number;
  toY: number;
  color: string;
  bornAt: number;
}

interface HoverInfo {
  x: number;
  y: number;
  node: StreamExplorerNode;
}

const MIN_SCALE = 0.55;
const MAX_SCALE = 2.4;
const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));

function clamp(val: number, min: number, max: number): number {
  return val < min ? min : val > max ? max : val;
}

function truncateLabel(name: string, maxLen = 11): string {
  if (name.length <= maxLen) return name;
  return `${name.slice(0, maxLen - 1)}…`;
}

/**
 * 确定性轻量力导向归一化布局（30 节点 < 1.5ms，零抖动，输出归一化到 [-0.46, 0.46]）。
 */
function computeNormalizedLayout(
  nodes: StreamExplorerNode[],
  maxNoteCount: number,
): Map<string, { nx: number; ny: number; r: number }> {
  const count = nodes.length;
  const out = new Map<string, { nx: number; ny: number; r: number }>();
  if (count === 0) return out;

  const logMax = Math.log1p(Math.max(1, maxNoteCount));
  const radii = nodes.map((n) => {
    const norm = Math.log1p(Math.max(0, n.note_count)) / logMax;
    return 6.5 + norm * 12.5; // 6.5px ~ 19px
  });

  if (count === 1) {
    out.set(nodes[0].name, { nx: 0, ny: 0, r: radii[0] });
    return out;
  }

  const rankByIdx = new Array<number>(count);
  const order = nodes
    .map((n, idx) => ({ idx, score: n.note_count, h: hashString(n.name) }))
    .sort((a, b) => b.score - a.score || a.h - b.h);
  order.forEach((item, rank) => {
    rankByIdx[item.idx] = rank;
  });

  const spread = Math.max(150, Math.sqrt(count) * 62);
  const xs = new Float64Array(count);
  const ys = new Float64Array(count);
  const vxs = new Float64Array(count);
  const vys = new Float64Array(count);

  for (let i = 0; i < count; i++) {
    const name = nodes[i].name;
    const rank = rankByIdx[i];
    const h = hashString(name);
    const jitter = ((h % 360) / 360) * 0.42;
    const angle = rank * GOLDEN_ANGLE + jitter;
    const dist = spread * Math.sqrt((rank + 0.55) / (count + 0.55));
    xs[i] = Math.cos(angle) * dist;
    ys[i] = Math.sin(angle) * dist * 0.78;
  }

  const iterations = count <= 20 ? 115 : 135;
  const repulsionK = Math.max(2500, 1500 + count * 46);

  for (let step = 0; step < iterations; step++) {
    const cooling = 1 - step / iterations;
    const stepScale = 0.14 + 0.52 * cooling;

    for (let i = 0; i < count; i++) {
      for (let j = i + 1; j < count; j++) {
        let dx = xs[j] - xs[i];
        let dy = ys[j] - ys[i];
        let distSq = dx * dx + dy * dy;
        if (distSq < 1) {
          const ang = ((i * 73 + j * 137) % 360) * (Math.PI / 180);
          dx = Math.cos(ang);
          dy = Math.sin(ang);
          distSq = 1;
        }
        const dist = Math.sqrt(distSq);
        const minDist = radii[i] + radii[j] + 46;
        let force = repulsionK / (distSq + 180);
        if (dist < minDist) {
          force += (minDist - dist) * 0.46;
        }
        const fx = (dx / dist) * force;
        const fy = (dy / dist) * force;
        vxs[i] -= fx;
        vys[i] -= fy;
        vxs[j] += fx;
        vys[j] += fy;
      }
    }

    for (let i = 0; i < count; i++) {
      const gravity = 0.024 + (radii[i] / 22) * 0.012;
      vxs[i] -= xs[i] * gravity;
      vys[i] -= ys[i] * gravity;
    }

    const maxDisp = 28 * stepScale;
    for (let i = 0; i < count; i++) {
      const vLen = Math.hypot(vxs[i], vys[i]);
      if (vLen > 0) {
        const move = Math.min(vLen * stepScale, maxDisp);
        xs[i] += (vxs[i] / vLen) * move;
        ys[i] += (vys[i] / vLen) * move;
      }
      vxs[i] *= 0.35;
      vys[i] *= 0.35;
    }
  }

  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  for (let i = 0; i < count; i++) {
    if (xs[i] < minX) minX = xs[i];
    if (xs[i] > maxX) maxX = xs[i];
    if (ys[i] < minY) minY = ys[i];
    if (ys[i] > maxY) maxY = ys[i];
  }
  const midX = (minX + maxX) / 2;
  const midY = (minY + maxY) / 2;
  const spanX = Math.max(120, maxX - minX);
  const spanY = Math.max(100, maxY - minY);

  for (let i = 0; i < count; i++) {
    out.set(nodes[i].name, {
      nx: clamp(((xs[i] - midX) / spanX) * 0.88, -0.46, 0.46),
      ny: clamp(((ys[i] - midY) / spanY) * 0.84, -0.44, 0.44),
      r: radii[i],
    });
  }
  return out;
}

function createSatellites(name: string): SatelliteSpec[] {
  const rng = createRng(7129 + hashString(name));
  return Array.from({ length: 24 }, () => {
    const rot = rng() * Math.PI;
    return {
      orbitR: 16 + rng() * 28,
      tilt: 0.42 + rng() * 0.32,
      cosR: Math.cos(rot),
      sinR: Math.sin(rot),
      angle: rng() * Math.PI * 2,
      speed: (0.2 + rng() * 0.5) * (rng() > 0.5 ? 1 : -1),
      size: 0.85 + rng() * 1.05,
    };
  });
}

function createBgLayers(): BgStar[][] {
  const rng = createRng(5311);
  return [0.35, 0.7, 1.15].map((depth, li) =>
    Array.from({ length: li === 0 ? 110 : li === 1 ? 60 : 26 }, () => ({
      x: rng(),
      y: rng(),
      size: li === 2 ? 1.5 : li === 1 ? 1.05 : 0.75,
      alpha: 0.08 + rng() * (li === 2 ? 0.34 : 0.2),
      speed: 0.5 + rng() * 1.6,
      phase: rng() * Math.PI * 2,
      depth,
    })),
  );
}

export function StreamConstellationGraph({
  streams,
  totalStreamCount,
  isTruncated,
  selectedTopics,
  query,
  isFiltering,
  waterfallOpen,
  locale,
  isDark,
  reducedMotion,
  climbCutoffDate = null,
  climbPlaying = false,
  transferEffect = null,
  resetSignal = 0,
  onToggleTopic,
  onTogglePin,
  onRequestMerge,
}: StreamConstellationGraphProps) {
  const copy = getExplorerCopy(locale);
  const containerRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  const [hoverInfo, setHoverInfo] = useState<HoverInfo | null>(null);
  const [mergeTargetName, setMergeTargetName] = useState<string | null>(null);
  const [draggingName, setDraggingName] = useState<string | null>(null);

  const selectedSet = useMemo(() => new Set(selectedTopics), [selectedTopics]);

  const maxNoteCount = useMemo(
    () => Math.max(1, ...streams.map((s) => s.note_count)),
    [streams],
  );

  // 拓扑签名缓存：仅当节点集合或体量变动时重算力导向
  const layoutTopologyKey = useMemo(
    () => streams.map((n) => `${n.name}:${n.note_count}`).join("|"),
    [streams],
  );

  const layoutInputsRef = useRef({ streams, maxNoteCount });
  layoutInputsRef.current = { streams, maxNoteCount };

  const normalizedLayout = useMemo(() => {
    void layoutTopologyKey;
    const { streams: ns, maxNoteCount: maxC } = layoutInputsRef.current;
    return computeNormalizedLayout(ns, maxC);
  }, [layoutTopologyKey]);

  // Canvas 内部可变渲染态（避免触发 React 60fps 重渲染）
  const bgLayersRef = useRef<BgStar[][] | null>(null);
  if (!bgLayersRef.current) {
    bgLayersRef.current = createBgLayers();
  }

  const bodiesMapRef = useRef<Map<string, StarBody>>(new Map());
  const panRef = useRef({ x: 0, y: 0, scale: 1 });
  const mouseNormRef = useRef({ x: 0, y: 0 });
  const smoothMouseRef = useRef({ x: 0, y: 0 });
  const hoveredNodeRef = useRef<string | null>(null);
  const dragNodeRef = useRef<StarBody | null>(null);
  const dragMergeTargetRef = useRef<string | null>(null);
  const panningRef = useRef(false);
  const panStartRef = useRef({ x: 0, y: 0 });
  const downPosRef = useRef<{ sx: number; sy: number } | null>(null);

  const animTimeRef = useRef(0);
  const ripplesRef = useRef<RippleEffect[]>([]);
  const meteorsRef = useRef<MeteorEffect[]>([]);
  const transfersRef = useRef<ActiveTransfer[]>([]);
  const litCacheRef = useRef<Set<string>>(new Set());
  const lastTransferIdRef = useRef<number>(0);

  // 最新 React props 镜像给 Canvas 循环直接读取
  const propsRef = useRef({
    streams,
    selectedTopics,
    selectedSet,
    query,
    isFiltering,
    waterfallOpen,
    isDark,
    reducedMotion,
    climbCutoffDate,
    climbPlaying,
    onToggleTopic,
    onTogglePin,
    onRequestMerge,
  });
  propsRef.current = {
    streams,
    selectedTopics,
    selectedSet,
    query,
    isFiltering,
    waterfallOpen,
    isDark,
    reducedMotion,
    climbCutoffDate,
    climbPlaying,
    onToggleTopic,
    onTogglePin,
    onRequestMerge,
  };

  // 同步 StarBody 集合（保留用户已微调的 nx/ny 以及平滑过渡前的 x/y）
  useEffect(() => {
    const prevMap = bodiesMapRef.current;
    const nextMap = new Map<string, StarBody>();
    streams.forEach((node, idx) => {
      const target = normalizedLayout.get(node.name) ?? { nx: 0, ny: 0, r: 10 };
      const existing = prevMap.get(node.name);
      if (existing) {
        const userShifted =
          Math.abs(existing.nx - existing.baseNx) > 0.002 ||
          Math.abs(existing.ny - existing.baseNy) > 0.002;
        existing.baseNx = target.nx;
        existing.baseNy = target.ny;
        if (!userShifted) {
          existing.nx = target.nx;
          existing.ny = target.ny;
        }
        existing.r = target.r;
        nextMap.set(node.name, existing);
      } else {
        nextMap.set(node.name, {
          name: node.name,
          baseNx: target.nx,
          baseNy: target.ny,
          nx: target.nx,
          ny: target.ny,
          x: 0,
          y: 0,
          r: target.r,
          phase: (hashString(node.name) % 628) / 100 + idx * 0.17,
          satellites: createSatellites(node.name),
          initialized: false,
        });
      }
    });
    bodiesMapRef.current = nextMap;
  }, [streams, normalizedLayout]);

  // 攀登回放：新星首次点亮时绽放超新星涟漪
  useEffect(() => {
    if (!climbCutoffDate) {
      litCacheRef.current = new Set(streams.map((s) => s.name));
      return;
    }
    const litNow = new Set<string>();
    for (const s of streams) {
      if (isStreamLitAtDate(s, climbCutoffDate)) {
        litNow.add(s.name);
        if (climbPlaying && !litCacheRef.current.has(s.name)) {
          const body = bodiesMapRef.current.get(s.name);
          if (body && body.initialized) {
            const col = getStreamSpectrumColor(s.name, isDark);
            ripplesRef.current.push({
              x: body.x,
              y: body.y,
              color: col,
              bornAt: animTimeRef.current,
              big: true,
            });
            ripplesRef.current.push({
              x: body.x,
              y: body.y,
              color: isDark ? "#ffffff" : col,
              bornAt: animTimeRef.current + 0.1,
              big: false,
            });
          }
        }
      }
    }
    litCacheRef.current = litNow;
  }, [climbCutoffDate, climbPlaying, streams, isDark]);

  // 跨星迁移流光（卡片添加标签后触发）
  useEffect(() => {
    if (!transferEffect || transferEffect.id === lastTransferIdRef.current) return;
    lastTransferIdRef.current = transferEffect.id;
    const toBody = bodiesMapRef.current.get(transferEffect.toTopic);
    const fromBody = transferEffect.fromTopic
      ? bodiesMapRef.current.get(transferEffect.fromTopic)
      : undefined;
    const col = getStreamSpectrumColor(transferEffect.toTopic, isDark);
    if (fromBody && toBody && fromBody !== toBody && fromBody.initialized && toBody.initialized) {
      transfersRef.current.push({
        fromX: fromBody.x,
        fromY: fromBody.y,
        toX: toBody.x,
        toY: toBody.y,
        color: col,
        bornAt: animTimeRef.current,
      });
      ripplesRef.current.push({
        x: toBody.x,
        y: toBody.y,
        color: col,
        bornAt: animTimeRef.current + 0.68,
        big: true,
      });
    } else if (toBody && toBody.initialized) {
      ripplesRef.current.push({
        x: toBody.x,
        y: toBody.y,
        color: col,
        bornAt: animTimeRef.current,
        big: true,
      });
    }
  }, [transferEffect, isDark]);

  // 外部复位视角信号
  const resetCamera = useCallback(() => {
    panRef.current = { x: 0, y: 0, scale: 1 };
    for (const body of bodiesMapRef.current.values()) {
      body.nx = body.baseNx;
      body.ny = body.baseNy;
    }
  }, []);

  useEffect(() => {
    if (resetSignal > 0) {
      resetCamera();
    }
  }, [resetSignal, resetCamera]);

  // 核心单帧绘制函数
  const drawFrame = useCallback((advanceTime: boolean) => {
    const canvas = canvasRef.current;
    const container = containerRef.current;
    if (!canvas || !container) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const rect = container.getBoundingClientRect();
    if (rect.width < 20 || rect.height < 20) return;

    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(1, Math.floor(rect.width));
    const h = Math.max(1, Math.floor(rect.height));
    const cw = Math.floor(w * dpr);
    const ch = Math.floor(h * dpr);
    if (canvas.width !== cw || canvas.height !== ch) {
      canvas.width = cw;
      canvas.height = ch;
    }

    const p = propsRef.current;
    const light = !p.isDark;
    const staticMode = p.reducedMotion;

    if (advanceTime && !staticMode) {
      animTimeRef.current += 0.016;
      smoothMouseRef.current.x += (mouseNormRef.current.x - smoothMouseRef.current.x) * 0.06;
      smoothMouseRef.current.y += (mouseNormRef.current.y - smoothMouseRef.current.y) * 0.06;
    } else if (staticMode) {
      smoothMouseRef.current.x = 0;
      smoothMouseRef.current.y = 0;
    }

    const animTime = animTimeRef.current;
    const sm = smoothMouseRef.current;
    const pan = panRef.current;

    // 1. 自适应分栏平滑居中：当右侧星瀑展开导致左侧宽度变窄时，恒星平滑重新居中，永不裁切
    const cx = w * 0.5;
    const cy = h * 0.5;
    const rx = Math.min(w * 0.84, 820);
    const ry = Math.min(h * 0.74, 480);

    const bodiesMap = bodiesMapRef.current;
    for (const st of p.streams) {
      const body = bodiesMap.get(st.name);
      if (!body) continue;
      if (dragNodeRef.current === body) continue;
      const tx = cx + body.nx * rx;
      const ty = cy + body.ny * ry;
      if (!body.initialized || staticMode) {
        body.x = tx;
        body.y = ty;
        body.initialized = true;
      } else {
        body.x += (tx - body.x) * 0.16;
        body.y += (ty - body.y) * 0.16;
      }
    }

    const worldToScreen = (wx: number, wy: number) => ({
      x: wx * pan.scale + (pan.x - sm.x * 8),
      y: wy * pan.scale + (pan.y - sm.y * 5),
    });

    ctx.save();
    ctx.scale(dpr, dpr);

    // 2. 深空宇宙底（严格适配亮/暗双主题）
    const bgGrad = ctx.createRadialGradient(
      w * 0.5,
      h * 0.46,
      18,
      w * 0.5,
      h * 0.5,
      Math.max(w, h) * 0.88,
    );
    if (light) {
      bgGrad.addColorStop(0, "#ffffff");
      bgGrad.addColorStop(0.55, "#f5f7fb");
      bgGrad.addColorStop(1, "#e6edf6");
    } else {
      bgGrad.addColorStop(0, "#0e172c");
      bgGrad.addColorStop(0.4, "#070c17");
      bgGrad.addColorStop(0.78, "#04060d");
      bgGrad.addColorStop(1, "#020307");
    }
    ctx.fillStyle = bgGrad;
    ctx.fillRect(0, 0, w, h);

    // 3. 斜向银河星云带
    ctx.save();
    ctx.translate(w * 0.5 - sm.x * 12, h * 0.5 - sm.y * 8);
    ctx.rotate(-0.26);
    const mw = ctx.createRadialGradient(0, 0, 10, 0, 0, w * 0.58);
    mw.addColorStop(0, light ? "rgba(2,132,199,0.065)" : "rgba(56,189,248,0.11)");
    mw.addColorStop(0.45, light ? "rgba(124,58,237,0.04)" : "rgba(139,92,246,0.07)");
    mw.addColorStop(1, "transparent");
    ctx.scale(1.4, 0.42);
    ctx.fillStyle = mw;
    ctx.beginPath();
    ctx.arc(0, 0, w * 0.58, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();

    // 4. 3 层视差星尘
    const bgLayers = bgLayersRef.current ?? [];
    for (const layer of bgLayers) {
      for (const s of layer) {
        const px = (s.x * w - sm.x * 18 * s.depth + w) % w;
        const py = (s.y * h - sm.y * 10 * s.depth + h) % h;
        const twinkle = staticMode ? 0.8 : 0.62 + 0.38 * Math.sin(animTime * s.speed + s.phase);
        const a = s.alpha * twinkle;
        ctx.fillStyle = light
          ? `rgba(15,23,42,${(a * 0.42).toFixed(3)})`
          : `rgba(226,232,240,${a.toFixed(3)})`;
        ctx.beginPath();
        ctx.arc(px, py, s.size, 0, Math.PI * 2);
        ctx.fill();
      }
    }

    // 5. 暗色偶发远空流星
    if (!light && !staticMode) {
      if (Math.random() < 0.0025 && meteorsRef.current.length < 1) {
        meteorsRef.current.push({
          x: w * (0.2 + Math.random() * 0.65),
          y: h * (0.06 + Math.random() * 0.22),
          vx: -5.5 - Math.random() * 3.5,
          vy: 2.2 + Math.random() * 1.8,
          life: 0,
          maxLife: 38,
        });
      }
      meteorsRef.current = meteorsRef.current.filter((m) => m.life < m.maxLife);
      for (const m of meteorsRef.current) {
        m.x += m.vx;
        m.y += m.vy;
        m.life += 1;
        const alpha = Math.sin((m.life / m.maxLife) * Math.PI) * 0.5;
        const g = ctx.createLinearGradient(m.x, m.y, m.x - m.vx * 8, m.y - m.vy * 8);
        g.addColorStop(0, `rgba(224,242,254,${alpha.toFixed(3)})`);
        g.addColorStop(1, "transparent");
        ctx.strokeStyle = g;
        ctx.lineWidth = 1.2;
        ctx.beginPath();
        ctx.moveTo(m.x, m.y);
        ctx.lineTo(m.x - m.vx * 8, m.y - m.vy * 8);
        ctx.stroke();
      }
    }

    // 6. 2.5D 倾角三环星盘
    const ocx = w * 0.5 - sm.x * 6;
    const ocy = h * 0.5 - sm.y * 4;
    ctx.save();
    ctx.translate(ocx, ocy);
    const rings = [
      { rx: Math.min(w * 0.44, 420), ry: Math.min(h * 0.37, 245), dash: [2, 7], rotSpeed: 0.016, alpha: light ? 0.08 : 0.1 },
      { rx: Math.min(w * 0.29, 285), ry: Math.min(h * 0.24, 162), dash: [], rotSpeed: -0.022, alpha: light ? 0.06 : 0.075 },
      { rx: Math.min(w * 0.16, 156), ry: Math.min(h * 0.13, 90), dash: [4, 6], rotSpeed: 0.036, alpha: light ? 0.07 : 0.085 },
    ];
    for (const ring of rings) {
      ctx.save();
      ctx.strokeStyle = light
        ? `rgba(15,23,42,${ring.alpha})`
        : `rgba(148,163,184,${ring.alpha})`;
      ctx.lineWidth = 1;
      ctx.setLineDash(ring.dash);
      ctx.beginPath();
      ctx.ellipse(0, 0, ring.rx, ring.ry, -0.06, 0, Math.PI * 2);
      ctx.stroke();
      ctx.setLineDash([]);
      ctx.strokeStyle = light ? "rgba(2,132,199,0.20)" : "rgba(125,211,252,0.25)";
      for (let t = 0; t < 4; t++) {
        const ang = (staticMode ? 0 : animTime * ring.rotSpeed) + (t * Math.PI) / 2;
        ctx.beginPath();
        ctx.moveTo(Math.cos(ang) * (ring.rx - 4), Math.sin(ang) * (ring.ry - 3.5));
        ctx.lineTo(Math.cos(ang) * (ring.rx + 4), Math.sin(ang) * (ring.ry + 3.5));
        ctx.stroke();
      }
      ctx.restore();
    }
    ctx.restore();

    // === 世界坐标变换 ===
    ctx.save();
    ctx.translate(pan.x - sm.x * 8, pan.y - sm.y * 5);
    ctx.scale(pan.scale, pan.scale);

    const picked = p.selectedTopics;
    const focusNode = hoveredNodeRef.current;

    // 7. 超新星涟漪
    if (!staticMode) {
      ripplesRef.current = ripplesRef.current.filter((rp) => animTime - rp.bornAt < 1.45);
      for (const rp of ripplesRef.current) {
        const dt = animTime - rp.bornAt;
        if (dt < 0) continue;
        const prog = dt / 1.45;
        ctx.save();
        ctx.globalAlpha = (1 - prog) * (1 - prog) * 0.68;
        ctx.strokeStyle = rp.color;
        ctx.lineWidth = (rp.big ? 2.1 : 1.2) * (1 - prog);
        ctx.beginPath();
        ctx.arc(rp.x, rp.y, 8 + prog * (rp.big ? 80 : 48), 0, Math.PI * 2);
        ctx.stroke();
        ctx.restore();
      }
    }

    // 8. 跨星迁移流光（卡片点 + 添加标签后触发）
    if (!staticMode) {
      transfersRef.current = transfersRef.current.filter((tr) => animTime - tr.bornAt < 0.92);
      for (const tr of transfersRef.current) {
        const prog = Math.min(1, (animTime - tr.bornAt) / 0.82);
        const mx = (tr.fromX + tr.toX) / 2;
        const my = Math.min(tr.fromY, tr.toY) - 56;
        const u = 1 - prog;
        const tx = u * u * tr.fromX + 2 * u * prog * mx + prog * prog * tr.toX;
        const ty = u * u * tr.fromY + 2 * u * prog * my + prog * prog * tr.toY;
        ctx.save();
        ctx.strokeStyle = tr.color;
        ctx.globalAlpha = (1 - prog) * 0.78;
        ctx.lineWidth = 2;
        ctx.beginPath();
        ctx.moveTo(tr.fromX, tr.fromY);
        ctx.quadraticCurveTo(mx, my, tx, ty);
        ctx.stroke();
        ctx.globalAlpha = 1;
        ctx.fillStyle = light ? tr.color : "#ffffff";
        ctx.shadowColor = tr.color;
        ctx.shadowBlur = 14;
        ctx.beginPath();
        ctx.arc(tx, ty, 3.6, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }
    }

    // 9. 单星焦点或筛选命中星群导流源点
    let conduitOriginWorld: { x: number; y: number; color: string } | null = null;
    const pickedBody = picked[0] ? bodiesMap.get(picked[0]) : undefined;

    if (pickedBody && pickedBody.initialized) {
      conduitOriginWorld = {
        x: pickedBody.x,
        y: pickedBody.y,
        color: getStreamSpectrumColor(pickedBody.name, p.isDark),
      };
    } else if (p.waterfallOpen) {
      // 仅按关键词或时间切片筛选时，从当前命中的星体群质心射出导流光河
      const matchedBodies = p.streams
        .filter((s) => s.matched_count > 0)
        .slice(0, 6)
        .map((s) => bodiesMap.get(s.name))
        .filter((b): b is StarBody => Boolean(b && b.initialized));
      if (matchedBodies.length > 0) {
        const fx = matchedBodies.reduce((acc, b) => acc + b.x, 0) / matchedBodies.length;
        const fy = matchedBodies.reduce((acc, b) => acc + b.y, 0) / matchedBodies.length;
        conduitOriginWorld = {
          x: fx,
          y: fy,
          color: light ? "#0284c7" : "#7dd3fc",
        };
      }
    }

    // 10. 恒星系统 + 笔记微粒轨道 + 筛选命中篇数
    for (const st of p.streams) {
      const body = bodiesMap.get(st.name);
      if (!body || !body.initialized) continue;
      const col = getStreamSpectrumColor(st.name, p.isDark);
      const lit = isStreamLitAtDate(st, p.climbCutoffDate);

      if (!lit) {
        // 攀登回放中尚未诞生的恒星：极淡虚线星核
        ctx.save();
        ctx.globalAlpha = light ? 0.16 : 0.13;
        ctx.strokeStyle = light ? "#64748b" : "#94a3b8";
        ctx.lineWidth = 1;
        ctx.setLineDash([2, 3]);
        ctx.beginPath();
        ctx.arc(body.x, body.y, 4.5, 0, Math.PI * 2);
        ctx.stroke();
        ctx.setLineDash([]);
        ctx.fillStyle = light ? "#64748b" : "#94a3b8";
        ctx.font = "11px system-ui, -apple-system, sans-serif";
        ctx.textAlign = "center";
        ctx.fillText(truncateLabel(st.name), body.x, body.y + 16);
        ctx.restore();
        continue;
      }

      const isPicked = p.selectedSet.has(st.name);
      const isHover = focusNode === st.name;
      const isMergeTarget = dragMergeTargetRef.current === st.name;
      const hasMatch = st.matched_count > 0;
      const isFilterDim = p.isFiltering && !isPicked && !hasMatch && !isHover;
      const isHoverDim =
        !p.isFiltering &&
        focusNode !== null &&
        !isHover &&
        !isPicked;
      const isArchivedDim = st.archived && !isPicked && !isHover;
      const dim = isFilterDim || isHoverDim;

      const baseAlpha = dim ? 0.22 : isArchivedDim ? 0.52 : 1;
      const breathe = staticMode ? 1 : 1 + Math.sin(animTime * 1.7 + body.phase) * 0.045;
      const r = body.r * (isPicked || isHover || isMergeTarget ? 1.18 : 1) * breathe;

      ctx.save();
      ctx.globalAlpha = baseAlpha;

      // 笔记卫星微粒团
      const satCount = Math.min(
        body.satellites.length,
        Math.max(2, Math.round(Math.sqrt(Math.max(1, p.isFiltering ? st.matched_count : st.note_count)) * 2.6)),
      );
      if (!dim) {
        ctx.save();
        for (let k = 0; k < satCount; k++) {
          const sat = body.satellites[k];
          const ang = sat.angle + (staticMode ? 0 : animTime * sat.speed);
          const rxSat = (sat.orbitR + r * 0.45) * (isPicked || isHover ? 1.12 : 1);
          const rySat = rxSat * sat.tilt;
          const lx = Math.cos(ang) * rxSat;
          const ly = Math.sin(ang) * rySat;
          const sx = body.x + lx * sat.cosR - ly * sat.sinR;
          const sy = body.y + lx * sat.sinR + ly * sat.cosR;
          ctx.globalAlpha =
            baseAlpha *
            (0.3 + 0.5 * ((Math.sin(ang) + 1) / 2)) *
            (isPicked || isHover ? 0.92 : 0.6);
          ctx.fillStyle = k % 4 === 0 && !light ? "#ffffff" : col;
          ctx.beginPath();
          ctx.arc(sx, sy, sat.size, 0, Math.PI * 2);
          ctx.fill();
        }
        ctx.restore();
      }

      // 径向星晕
      const haloR = r * (isPicked || isHover ? 4.4 : 3.2);
      const halo = ctx.createRadialGradient(body.x, body.y, 0, body.x, body.y, haloR);
      halo.addColorStop(0, col);
      halo.addColorStop(
        0.26,
        light ? "rgba(2,132,199,0.12)" : "rgba(125,211,252,0.16)",
      );
      halo.addColorStop(1, "transparent");
      ctx.save();
      ctx.globalAlpha = baseAlpha * (isPicked || isHover ? 0.56 : 0.32);
      ctx.fillStyle = halo;
      ctx.beginPath();
      ctx.arc(body.x, body.y, haloR, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();

      // 十字星芒
      const spike = r * (isPicked || isHover ? 3.0 : 2.0);
      ctx.save();
      ctx.strokeStyle = col;
      ctx.globalAlpha = baseAlpha * 0.68;
      ctx.lineWidth = 0.95;
      ctx.beginPath();
      ctx.moveTo(body.x - spike, body.y);
      ctx.lineTo(body.x + spike, body.y);
      ctx.moveTo(body.x, body.y - spike);
      ctx.lineTo(body.x, body.y + spike);
      ctx.stroke();
      const s2 = spike * 0.42;
      ctx.globalAlpha = baseAlpha * 0.34;
      ctx.beginPath();
      ctx.moveTo(body.x - s2, body.y - s2);
      ctx.lineTo(body.x + s2, body.y + s2);
      ctx.moveTo(body.x + s2, body.y - s2);
      ctx.lineTo(body.x - s2, body.y + s2);
      ctx.stroke();
      ctx.restore();

      // 倾角轨道虚线环（高体量 / 已选 / 悬停）
      if (st.note_count >= 12 || isPicked || isHover) {
        ctx.save();
        ctx.translate(body.x, body.y);
        ctx.rotate(-0.3 + (staticMode ? 0 : animTime * 0.08));
        ctx.strokeStyle = col;
        ctx.globalAlpha = baseAlpha * (isPicked ? 0.72 : 0.32);
        ctx.lineWidth = 1;
        ctx.setLineDash(isPicked ? [6, 4] : [2, 6]);
        ctx.beginPath();
        ctx.ellipse(0, 0, r + 14, (r + 14) * 0.55, 0, 0, Math.PI * 2);
        ctx.stroke();
        ctx.restore();
      }

      // 选中 / 拖拽合并目标四向精密角标
      if (isPicked || isMergeTarget) {
        const box = r + 14;
        const arm = 5.5;
        ctx.save();
        ctx.strokeStyle = isMergeTarget
          ? "#f59e0b"
          : light
            ? "#0284c7"
            : "#fde68a";
        ctx.lineWidth = 1.6;
        ctx.beginPath();
        ctx.moveTo(body.x - box, body.y - box + arm);
        ctx.lineTo(body.x - box, body.y - box);
        ctx.lineTo(body.x - box + arm, body.y - box);
        ctx.moveTo(body.x + box - arm, body.y - box);
        ctx.lineTo(body.x + box, body.y - box);
        ctx.lineTo(body.x + box, body.y - box + arm);
        ctx.moveTo(body.x - box, body.y + box - arm);
        ctx.lineTo(body.x - box, body.y + box);
        ctx.lineTo(body.x - box + arm, body.y + box);
        ctx.moveTo(body.x + box - arm, body.y + box);
        ctx.lineTo(body.x + box, body.y + box);
        ctx.lineTo(body.x + box, body.y + box - arm);
        ctx.stroke();
        ctx.restore();
      }

      // 恒星炽白核心
      const coreGrad = ctx.createRadialGradient(body.x, body.y, 0, body.x, body.y, r);
      coreGrad.addColorStop(0, light ? "#ffffff" : "#ffffff");
      coreGrad.addColorStop(0.45, col);
      coreGrad.addColorStop(1, "transparent");
      ctx.save();
      ctx.shadowColor = col;
      ctx.shadowBlur = isPicked || isHover ? 22 : 12;
      ctx.fillStyle = coreGrad;
      ctx.beginPath();
      ctx.arc(body.x, body.y, r * 1.15, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();

      // 标签名 + 篇数（筛选态直接显示 matched_count 交集剩余篇数！）
      const label = truncateLabel(st.name);
      const displayLabel = st.pinned ? `★ ${label}` : label;
      const countText = p.isFiltering ? `${st.matched_count}` : `${st.note_count}`;

      ctx.fillStyle = light ? "#0f172a" : "#f8fafc";
      ctx.font = `${isPicked || isHover ? "600" : "500"} 12px -apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", sans-serif`;
      ctx.textAlign = "center";
      ctx.fillText(displayLabel, body.x, body.y + r + 21);

      ctx.fillStyle = p.isFiltering && hasMatch
        ? light
          ? "#0284c7"
          : "#7dd3fc"
        : light
          ? "#64748b"
          : "#94a3b8";
      ctx.font =
        '600 11px "SF Mono", ui-monospace, Menlo, monospace';
      ctx.fillText(countText, body.x, body.y + r + 35);

      ctx.restore();
    }

    ctx.restore(); // 退出世界坐标

    // 12. 星光导流河：从左侧选中星点/组合质心射向右侧边界瀑口，无缝注入星光瀑布
    if (p.waterfallOpen && conduitOriginWorld) {
      const startPt = worldToScreen(conduitOriginWorld.x, conduitOriginWorld.y);
      const endPt = { x: w - 2, y: 28 };
      const cp1 = {
        x: startPt.x + (endPt.x - startPt.x) * 0.45,
        y: Math.min(startPt.y, 92) - 60,
      };
      const cp2 = { x: endPt.x - 56, y: 20 };

      ctx.save();
      const g = ctx.createLinearGradient(startPt.x, startPt.y, endPt.x, endPt.y);
      g.addColorStop(0, conduitOriginWorld.color);
      g.addColorStop(0.6, light ? "#0284c7" : "#7dd3fc");
      g.addColorStop(1, light ? "#38bdf8" : "#ffffff");
      ctx.strokeStyle = g;
      ctx.globalAlpha = light ? 0.2 : 0.24;
      ctx.lineWidth = 8.5;
      ctx.beginPath();
      ctx.moveTo(startPt.x, startPt.y);
      ctx.bezierCurveTo(cp1.x, cp1.y, cp2.x, cp2.y, endPt.x, endPt.y);
      ctx.stroke();

      ctx.globalAlpha = light ? 0.78 : 0.9;
      ctx.lineWidth = 1.9;
      ctx.shadowColor = conduitOriginWorld.color;
      ctx.shadowBlur = 12;
      ctx.beginPath();
      ctx.moveTo(startPt.x, startPt.y);
      ctx.bezierCurveTo(cp1.x, cp1.y, cp2.x, cp2.y, endPt.x, endPt.y);
      ctx.stroke();

      if (!staticMode) {
        for (let k = 0; k < 7; k++) {
          const t = (animTime * 0.7 + k / 7) % 1;
          const u = 1 - t;
          const bx =
            u * u * u * startPt.x +
            3 * u * u * t * cp1.x +
            3 * u * t * t * cp2.x +
            t * t * t * endPt.x;
          const by =
            u * u * u * startPt.y +
            3 * u * u * t * cp1.y +
            3 * u * t * t * cp2.y +
            t * t * t * endPt.y;
          ctx.beginPath();
          ctx.arc(bx, by, 2.0 + (1 - Math.abs(t - 0.5) * 2) * 0.9, 0, Math.PI * 2);
          ctx.fillStyle = light ? "#0284c7" : "#ffffff";
          ctx.fill();
        }
      }
      ctx.restore();
    }

    ctx.restore();
  }, []);

  // 主渲染循环（严格响应 document.hidden 与 reducedMotion，杜绝内存与 CPU 泄漏）
  useEffect(() => {
    let rafId: number | null = null;
    let active = true;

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
      drawFrame(true);
      rafId = requestAnimationFrame(tick);
    };

    const startOrPaint = () => {
      if (!active || document.hidden) return;
      if (reducedMotion) {
        stopLoop();
        drawFrame(false);
        return;
      }
      if (rafId === null) {
        rafId = requestAnimationFrame(tick);
      }
    };

    const onVisibility = () => {
      if (document.hidden) {
        stopLoop();
      } else {
        startOrPaint();
      }
    };

    startOrPaint();
    document.addEventListener("visibilitychange", onVisibility);

    const container = containerRef.current;
    let observer: ResizeObserver | null = null;
    if (container) {
      observer = new ResizeObserver(() => {
        if (!document.hidden && reducedMotion) {
          drawFrame(false);
        }
      });
      observer.observe(container);
    }

    return () => {
      active = false;
      stopLoop();
      document.removeEventListener("visibilitychange", onVisibility);
      observer?.disconnect();
    };
  }, [drawFrame, reducedMotion]);

  // reducedMotion 静态模式下，数据/筛选/主题变化时立即重绘单帧
  useEffect(() => {
    if (reducedMotion && !document.hidden) {
      drawFrame(false);
    }
  }, [
    reducedMotion,
    drawFrame,
    streams,
    selectedTopics,
    query,
    isFiltering,
    waterfallOpen,
    isDark,
    climbCutoffDate,
    resetSignal,
  ]);

  // Canvas 指针与滚轮交互
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;

    const toWorld = (sx: number, sy: number) => {
      const pan = panRef.current;
      const sm = smoothMouseRef.current;
      return {
        x: (sx - (pan.x - sm.x * 8)) / pan.scale,
        y: (sy - (pan.y - sm.y * 5)) / pan.scale,
      };
    };

    const findHitNode = (wx: number, wy: number): StarBody | null => {
      const p = propsRef.current;
      for (const st of p.streams) {
        if (!isStreamLitAtDate(st, p.climbCutoffDate)) continue;
        const body = bodiesMapRef.current.get(st.name);
        if (!body || !body.initialized) continue;
        const hitR = Math.max(20, body.r + 12);
        if (Math.hypot(wx - body.x, wy - body.y) <= hitR) {
          return body;
        }
      }
      return null;
    };

    const onMouseMove = (e: MouseEvent) => {
      const rect = canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      mouseNormRef.current.x = (sx / Math.max(1, rect.width)) * 2 - 1;
      mouseNormRef.current.y = (sy / Math.max(1, rect.height)) * 2 - 1;
      const wp = toWorld(sx, sy);

      const dragging = dragNodeRef.current;
      if (dragging) {
        dragging.x = wp.x;
        dragging.y = wp.y;
        const cx = rect.width * 0.5;
        const cy = rect.height * 0.5;
        const rx = Math.min(rect.width * 0.84, 820);
        const ry = Math.min(rect.height * 0.74, 480);
        dragging.nx = (wp.x - cx) / Math.max(1, rx);
        dragging.ny = (wp.y - cy) / Math.max(1, ry);

        // 检测是否悬停在另一颗已点亮恒星上方以支持拖拽合并（时光回放态严格跳过未诞生星体）
        let mergeTarget: string | null = null;
        const curProps = propsRef.current;
        if (curProps.onRequestMerge) {
          for (const st of curProps.streams) {
            if (st.name === dragging.name) continue;
            if (!isStreamLitAtDate(st, curProps.climbCutoffDate)) continue;
            const body = bodiesMapRef.current.get(st.name);
            if (!body || !body.initialized) continue;
            if (Math.hypot(wp.x - body.x, wp.y - body.y) <= dragging.r + body.r + 12) {
              mergeTarget = body.name;
              break;
            }
          }
        }
        if (dragMergeTargetRef.current !== mergeTarget) {
          dragMergeTargetRef.current = mergeTarget;
          setMergeTargetName(mergeTarget);
        }
        if (curProps.reducedMotion) drawFrame(false);
        return;
      }

      if (panningRef.current) {
        panRef.current.x = sx - panStartRef.current.x;
        panRef.current.y = sy - panStartRef.current.y;
        if (propsRef.current.reducedMotion) drawFrame(false);
        return;
      }

      const hitNode = findHitNode(wp.x, wp.y);
      const prevNode = hoveredNodeRef.current;

      hoveredNodeRef.current = hitNode ? hitNode.name : null;
      canvas.style.cursor = hitNode ? "pointer" : "grab";

      if (hitNode) {
        const nodeObj = propsRef.current.streams.find((s) => s.name === hitNode.name);
        if (nodeObj) {
          setHoverInfo({
            x: Math.min(rect.width - 235, Math.max(12, sx + 14)),
            y: Math.max(14, Math.min(rect.height - 108, sy - 12)),
            node: nodeObj,
          });
        }
      } else if (prevNode) {
        setHoverInfo(null);
      }

      if (
        propsRef.current.reducedMotion &&
        prevNode !== hoveredNodeRef.current
      ) {
        drawFrame(false);
      }
    };

    const onMouseLeave = () => {
      hoveredNodeRef.current = null;
      setHoverInfo(null);
      if (propsRef.current.reducedMotion) drawFrame(false);
    };

    const onMouseDown = (e: MouseEvent) => {
      if (e.button !== 0) return;
      const rect = canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      const wp = toWorld(sx, sy);
      downPosRef.current = { sx, sy };

      const hitNode = findHitNode(wp.x, wp.y);
      if (hitNode) {
        dragNodeRef.current = hitNode;
        setDraggingName(hitNode.name);
        canvas.style.cursor = "grabbing";
        return;
      }

      panningRef.current = true;
      panStartRef.current = {
        x: sx - panRef.current.x,
        y: sy - panRef.current.y,
      };
      canvas.style.cursor = "grabbing";
    };

    const onMouseUp = (e: MouseEvent) => {
      if (!downPosRef.current) return;
      const rect = canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      const moved = Math.hypot(
        sx - downPosRef.current.sx,
        sy - downPosRef.current.sy,
      );
      const dragged = dragNodeRef.current;
      const mergeTarget = dragMergeTargetRef.current;

      if (moved < 6) {
        const p = propsRef.current;
        const wpUp = toWorld(sx, sy);
        const clickedName = dragged?.name ?? findHitNode(wpUp.x, wpUp.y)?.name ?? null;
        if (clickedName) {
          const body = bodiesMapRef.current.get(clickedName);
          if (body) {
            ripplesRef.current.push({
              x: body.x,
              y: body.y,
              color: getStreamSpectrumColor(clickedName, p.isDark),
              bornAt: animTimeRef.current,
              big: false,
            });
          }
          p.onToggleTopic(clickedName);
        }
      } else if (dragged && mergeTarget && dragged.name !== mergeTarget) {
        // 拖放合并后把星体弹回原归一化位，等待用户确认合并
        dragged.nx = dragged.baseNx;
        dragged.ny = dragged.baseNy;
        propsRef.current.onRequestMerge?.(dragged.name, mergeTarget);
      }

      dragNodeRef.current = null;
      dragMergeTargetRef.current = null;
      panningRef.current = false;
      downPosRef.current = null;
      setDraggingName(null);
      setMergeTargetName(null);
      canvas.style.cursor = hoveredNodeRef.current ? "pointer" : "grab";
    };

    const onContextMenu = (e: MouseEvent) => {
      const rect = canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      const wp = toWorld(sx, sy);
      const hitNode = findHitNode(wp.x, wp.y);
      if (hitNode && propsRef.current.onTogglePin) {
        e.preventDefault();
        propsRef.current.onTogglePin(hitNode.name);
      }
    };

    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const rect = canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      const factor = Math.exp(-e.deltaY * 0.0016);
      const cur = panRef.current;
      const nextScale = clamp(cur.scale * factor, MIN_SCALE, MAX_SCALE);
      const ratio = nextScale / cur.scale;
      cur.x = sx - (sx - cur.x) * ratio;
      cur.y = sy - (sy - cur.y) * ratio;
      cur.scale = nextScale;
      if (propsRef.current.reducedMotion) drawFrame(false);
    };

    canvas.addEventListener("mousemove", onMouseMove);
    canvas.addEventListener("mouseleave", onMouseLeave);
    canvas.addEventListener("mousedown", onMouseDown);
    canvas.addEventListener("contextmenu", onContextMenu);
    canvas.addEventListener("wheel", onWheel, { passive: false });
    window.addEventListener("mouseup", onMouseUp);

    return () => {
      canvas.removeEventListener("mousemove", onMouseMove);
      canvas.removeEventListener("mouseleave", onMouseLeave);
      canvas.removeEventListener("mousedown", onMouseDown);
      canvas.removeEventListener("contextmenu", onContextMenu);
      canvas.removeEventListener("wheel", onWheel);
      window.removeEventListener("mouseup", onMouseUp);
    };
  }, [drawFrame]);

  const handleZoomBy = (factor: number) => {
    const container = containerRef.current;
    if (!container) return;
    const rect = container.getBoundingClientRect();
    const cx = rect.width / 2;
    const cy = rect.height / 2;
    const cur = panRef.current;
    const nextScale = clamp(cur.scale * factor, MIN_SCALE, MAX_SCALE);
    const ratio = nextScale / cur.scale;
    cur.x = cx - (cx - cur.x) * ratio;
    cur.y = cy - (cy - cur.y) * ratio;
    cur.scale = nextScale;
    if (reducedMotion) drawFrame(false);
  };

  if (streams.length === 0) {
    return (
      <div className="flex h-full min-h-[360px] flex-col items-center justify-center gap-2 text-center text-[var(--mote-text-muted)]">
        <Sparkles className="h-6 w-6 opacity-40" strokeWidth={1.6} />
        <p className="text-[13px]">{copy.graphEmptyHint}</p>
      </div>
    );
  }

  return (
    <div
      ref={containerRef}
      className="relative h-full w-full select-none overflow-hidden"
    >
      <canvas
        ref={canvasRef}
        className="absolute inset-0 block h-full w-full cursor-grab active:cursor-grabbing"
        role="img"
        aria-label={copy.title}
      />

      {/* 万篇笔记 Top 30 主序星轻提示 */}
      {isTruncated && (
        <div className="pointer-events-none absolute top-3.5 left-1/2 z-10 -translate-x-1/2 rounded-full border border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/82 px-3 py-1 text-[11px] text-[var(--mote-text-secondary)] shadow-sm backdrop-blur-md">
          {copy.top30Notice(streams.length, totalStreamCount)}
        </div>
      )}

      {/* 拖拽合并松手提示 */}
      {draggingName && mergeTargetName && (
        <div className="pointer-events-none absolute top-12 left-1/2 z-20 -translate-x-1/2 rounded-full border border-amber-500/50 bg-[var(--mote-card-fresh)]/92 px-3.5 py-1 text-[11.5px] font-medium text-[var(--mote-text)] shadow-lg backdrop-blur-md">
          {copy.mergeConfirmTitle(draggingName, mergeTargetName)}
        </div>
      )}

      {/* 星图悬停精密 HUD */}
      {hoverInfo && !draggingName && (
        <div
          style={{ left: hoverInfo.x, top: hoverInfo.y }}
          className="pointer-events-none absolute z-20 max-w-[232px] rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-card-fresh)]/90 px-3 py-2 text-[11.5px] shadow-xl backdrop-blur-xl"
        >
          <div className="flex items-center gap-1.5 font-semibold text-[var(--mote-text)]">
            <span
              className="h-2 w-2 shrink-0 rounded-full"
              style={{
                backgroundColor: getStreamSpectrumColor(
                  hoverInfo.node.name,
                  isDark,
                ),
              }}
            />
            <span className="truncate">#{hoverInfo.node.name}</span>
          </div>
          <div className="mt-1 font-mono text-[11px] text-[var(--mote-text-secondary)]">
            {isFiltering
              ? copy.hudMatchedOfTotal(
                  hoverInfo.node.matched_count,
                  hoverInfo.node.note_count,
                )
              : copy.hudNoteCount(hoverInfo.node.note_count)}
            {formatMonthShort(hoverInfo.node.first_seen_at) && (
              <span className="ml-1.5 text-[var(--mote-text-muted)]">
                · {copy.hudFirstSeen(formatMonthShort(hoverInfo.node.first_seen_at)!)}
              </span>
            )}
          </div>
          {(hoverInfo.node.todo_count > 0 || hoverInfo.node.meeting_count > 0) && (
            <div className="mt-1 flex items-center gap-1.5 text-[10.5px] text-[var(--mote-text-muted)]">
              {hoverInfo.node.todo_count > 0 && (
                <span>{copy.todoBadge(hoverInfo.node.todo_count)}</span>
              )}
              {hoverInfo.node.meeting_count > 0 && (
                <span>{copy.meetingBadge(hoverInfo.node.meeting_count)}</span>
              )}
            </div>
          )}
          <div className="mt-1 text-[10.5px] text-[var(--mote-text-muted)]">
            {selectedSet.has(hoverInfo.node.name)
              ? copy.hudClickRemove
              : copy.hudClickOpen}
          </div>
        </div>
      )}

      {/* 左下角克制微提示 */}
      <div className="pointer-events-none absolute bottom-3.5 left-3.5 z-10 hidden rounded-xl border border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/75 px-3 py-1.5 text-[11px] text-[var(--mote-text-muted)] backdrop-blur-md sm:block">
        {copy.graphHint}
      </div>

      {/* 右下角缩放与复位微控 */}
      <div className="absolute right-3.5 bottom-3.5 z-10 flex items-center gap-0.5 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/82 p-1 shadow-md backdrop-blur-md">
        <button
          type="button"
          onClick={() => handleZoomBy(1.16)}
          title={copy.graphZoomIn}
          aria-label={copy.graphZoomIn}
          className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
        >
          <Plus className="h-3.5 w-3.5" strokeWidth={1.9} />
        </button>
        <button
          type="button"
          onClick={() => handleZoomBy(0.86)}
          title={copy.graphZoomOut}
          aria-label={copy.graphZoomOut}
          className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
        >
          <Minus className="h-3.5 w-3.5" strokeWidth={1.9} />
        </button>
        <button
          type="button"
          onClick={() => {
            resetCamera();
            if (reducedMotion) drawFrame(false);
          }}
          title={copy.graphResetView}
          aria-label={copy.graphResetView}
          className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
        >
          <RotateCcw className="h-3.5 w-3.5" strokeWidth={1.8} />
        </button>
      </div>
    </div>
  );
}
