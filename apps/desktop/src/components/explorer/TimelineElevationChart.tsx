import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
} from "react";
import type { TimelineElevationPoint } from "@/types/explorer";

export interface TimelineElevationChartProps {
  points: TimelineElevationPoint[];
  since: string | null;
  until: string | null;
  climbIndex: number | null;
  isDark: boolean;
  onSelectRange: (since: string, until: string) => void;
}

/**
 * 登山时间脊线交互画布（基于真实 `data.timeline_elevation`）：
 * 支持单月点击与横向拖拽区间切片，同时兼容攀登回放进度展示。
 */
export function TimelineElevationChart({
  points,
  since,
  until,
  climbIndex,
  isDark,
  onSelectRange,
}: TimelineElevationChartProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [dragRange, setDragRange] = useState<[number, number] | null>(null);
  const dragStartIdxRef = useRef<number | null>(null);

  const activeRangeIndices = useMemo<[number, number] | null>(() => {
    if (dragRange) {
      return [
        Math.min(dragRange[0], dragRange[1]),
        Math.max(dragRange[0], dragRange[1]),
      ];
    }
    if ((!since && !until) || points.length === 0) return null;
    let first = -1;
    let last = -1;
    for (let i = 0; i < points.length; i++) {
      const pt = points[i];
      const afterStart = !since || pt.end_date >= since;
      const beforeEnd = !until || pt.start_date <= until;
      if (afterStart && beforeEnd) {
        if (first === -1) first = i;
        last = i;
      }
    }
    return first === -1 ? null : [first, last];
  }, [dragRange, since, until, points]);

  const idxFromClientX = useCallback(
    (clientX: number): number => {
      const canvas = canvasRef.current;
      if (!canvas || points.length <= 1) return 0;
      const rect = canvas.getBoundingClientRect();
      const pad = 14;
      const ratio = Math.max(
        0,
        Math.min(1, (clientX - rect.left - pad) / Math.max(1, rect.width - pad * 2)),
      );
      return Math.round(ratio * (points.length - 1));
    },
    [points.length],
  );

  const drawChart = useCallback(() => {
    const canvas = canvasRef.current;
    if (!canvas || points.length === 0) return;
    const parent = canvas.parentElement;
    if (!parent) return;
    const rect = parent.getBoundingClientRect();
    if (rect.width < 40) return;

    const dpr = window.devicePixelRatio || 1;
    const w = Math.floor(rect.width);
    const h = Math.floor(rect.height);
    const cw = Math.floor(w * dpr);
    const ch = Math.floor(h * dpr);
    if (canvas.width !== cw || canvas.height !== ch) {
      canvas.width = cw;
      canvas.height = ch;
    }

    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const light = !isDark;
    ctx.save();
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, w, h);

    const pad = { left: 14, right: 14, top: 10, bottom: 20 };
    const plotW = w - pad.left - pad.right;
    const plotH = h - pad.top - pad.bottom;

    const rawElevs = points.map((pt) => pt.cumulative_count + pt.new_count * 1.4);
    const maxElev = Math.max(1, ...rawElevs) * 1.08;
    const denom = Math.max(1, points.length - 1);

    const coords = points.map((_, i) => ({
      x: points.length === 1 ? pad.left + plotW / 2 : pad.left + (i / denom) * plotW,
      y: pad.top + plotH - (rawElevs[i] / maxElev) * plotH,
    }));

    const traceCurve = (endIdx: number, yOffset = 0) => {
      ctx.beginPath();
      ctx.moveTo(coords[0].x, coords[0].y + yOffset);
      for (let i = 0; i < endIdx && i < coords.length - 1; i++) {
        const p0 = coords[i];
        const p1 = coords[i + 1];
        const mx = (p0.x + p1.x) / 2;
        ctx.bezierCurveTo(
          mx,
          p0.y + yOffset,
          mx,
          p1.y + yOffset,
          p1.x,
          p1.y + yOffset,
        );
      }
      return coords[Math.min(endIdx, coords.length - 1)];
    };

    // 背景远山轮廓
    ctx.save();
    traceCurve(points.length - 1, 5);
    ctx.strokeStyle = light ? "rgba(15,23,42,0.08)" : "rgba(148,163,184,0.12)";
    ctx.lineWidth = 1;
    ctx.stroke();
    ctx.restore();

    // 完整虚线脊线
    ctx.save();
    traceCurve(points.length - 1);
    ctx.strokeStyle = light ? "rgba(15,23,42,0.18)" : "rgba(148,163,184,0.24)";
    ctx.lineWidth = 1.25;
    ctx.setLineDash([3, 4]);
    ctx.stroke();
    ctx.setLineDash([]);
    ctx.restore();

    // 当前攀登进度或完整有效脊线
    const activeEnd =
      climbIndex !== null
        ? Math.max(0, Math.min(points.length - 1, climbIndex))
        : points.length - 1;

    const tip = traceCurve(activeEnd);
    ctx.save();
    ctx.lineTo(tip.x, pad.top + plotH);
    ctx.lineTo(coords[0].x, pad.top + plotH);
    ctx.closePath();
    const fillGrad = ctx.createLinearGradient(0, pad.top, 0, pad.top + plotH);
    fillGrad.addColorStop(
      0,
      light ? "rgba(2,132,199,0.20)" : "rgba(125,211,252,0.22)",
    );
    fillGrad.addColorStop(1, "transparent");
    ctx.fillStyle = fillGrad;
    ctx.fill();
    ctx.restore();

    // 主脊线发光描边
    ctx.save();
    traceCurve(activeEnd);
    const strokeGrad = ctx.createLinearGradient(pad.left, 0, tip.x + 1, 0);
    strokeGrad.addColorStop(0, light ? "#0284c7" : "#38bdf8");
    strokeGrad.addColorStop(1, light ? "#d97706" : "#fde68a");
    ctx.strokeStyle = strokeGrad;
    ctx.lineWidth = 2.1;
    ctx.shadowColor = light ? "rgba(2,132,199,0.32)" : "rgba(125,211,252,0.65)";
    ctx.shadowBlur = 8;
    ctx.stroke();
    ctx.restore();

    // 选中时间区间高亮阴影带
    if (activeRangeIndices && climbIndex === null) {
      const [sIdx, eIdx] = activeRangeIndices;
      const x1 = coords[sIdx].x;
      const x2 = coords[eIdx].x;
      const bandLeft = Math.min(x1, x2) - (sIdx === eIdx ? 8 : 2);
      const bandWidth = Math.max(16, Math.abs(x2 - x1) + (sIdx === eIdx ? 16 : 4));
      ctx.save();
      ctx.fillStyle = light ? "rgba(2,132,199,0.16)" : "rgba(125,211,252,0.18)";
      ctx.fillRect(bandLeft, pad.top - 2, bandWidth, plotH + 4);
      ctx.strokeStyle = light ? "rgba(2,132,199,0.6)" : "rgba(125,211,252,0.65)";
      ctx.lineWidth = 1.2;
      ctx.beginPath();
      ctx.moveTo(bandLeft, pad.top - 2);
      ctx.lineTo(bandLeft, pad.top + plotH + 2);
      ctx.moveTo(bandLeft + bandWidth, pad.top - 2);
      ctx.lineTo(bandLeft + bandWidth, pad.top + plotH + 2);
      ctx.stroke();
      ctx.restore();
    }

    // 峰顶/当前攀登光点
    ctx.save();
    ctx.beginPath();
    ctx.arc(tip.x, tip.y, 7.5, 0, Math.PI * 2);
    ctx.fillStyle = light ? "rgba(217,119,6,0.20)" : "rgba(253,230,138,0.22)";
    ctx.fill();
    ctx.beginPath();
    ctx.arc(tip.x, tip.y, 3.4, 0, Math.PI * 2);
    ctx.fillStyle = light ? "#d97706" : "#ffffff";
    ctx.shadowColor = light ? "#d97706" : "#fde68a";
    ctx.shadowBlur = 10;
    ctx.fill();
    ctx.restore();

    // 坐标轴关键月刻度（首 / 25% / 50% / 75% / 末，自动去重）
    const tickIndices = Array.from(
      new Set([
        0,
        Math.floor(denom * 0.25),
        Math.floor(denom * 0.5),
        Math.floor(denom * 0.75),
        points.length - 1,
      ]),
    );
    ctx.fillStyle = light ? "#64748b" : "#94a3b8";
    ctx.font = '10.5px "SF Mono", ui-monospace, Menlo, monospace';
    for (const idx of tickIndices) {
      ctx.textAlign =
        idx === 0 ? "left" : idx === points.length - 1 ? "right" : "center";
      ctx.fillText(points[idx].label, coords[idx].x, h - 3);
    }

    ctx.restore();
  }, [points, activeRangeIndices, climbIndex, isDark]);

  useEffect(() => {
    drawChart();
    const parent = canvasRef.current?.parentElement;
    if (!parent || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      drawChart();
    });
    ro.observe(parent);
    return () => ro.disconnect();
  }, [drawChart]);

  const isDragging = dragRange !== null;

  useEffect(() => {
    if (!isDragging) return;
    const onMove = (e: MouseEvent) => {
      if (dragStartIdxRef.current === null) return;
      setDragRange([dragStartIdxRef.current, idxFromClientX(e.clientX)]);
    };
    const onUp = (e: MouseEvent) => {
      if (dragStartIdxRef.current === null) return;
      const startIdx = dragStartIdxRef.current;
      const endIdx = idxFromClientX(e.clientX);
      dragStartIdxRef.current = null;
      setDragRange(null);
      const lo = Math.min(startIdx, endIdx);
      const hi = Math.max(startIdx, endIdx);
      if (points[lo] && points[hi]) {
        onSelectRange(points[lo].start_date, points[hi].end_date);
      }
    };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
    return () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };
  }, [isDragging, idxFromClientX, onSelectRange, points]);

  const handleMouseDown = (e: ReactMouseEvent<HTMLCanvasElement>) => {
    if (e.button !== 0 || points.length === 0) return;
    const idx = idxFromClientX(e.clientX);
    dragStartIdxRef.current = idx;
    setDragRange([idx, idx]);
  };

  return (
    <div className="relative h-[72px] w-full cursor-ew-resize select-none">
      <canvas
        ref={canvasRef}
        onMouseDown={handleMouseDown}
        className="block h-full w-full"
      />
    </div>
  );
}
