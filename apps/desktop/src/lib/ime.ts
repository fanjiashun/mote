import type React from "react";
import { getCurrentLocale } from "@/i18n";

/**
 * 严格中文 IME 防误触：拦截标准 isComposing 与 macOS WKWebView 的 keyCode === 229。
 */
export function isImeComposing(
  event: KeyboardEvent | React.KeyboardEvent<Element>,
): boolean {
  const native = "nativeEvent" in event ? event.nativeEvent : event;
  return Boolean(
    native.isComposing ||
      // eslint-disable-next-line @typescript-eslint/no-deprecated
      native.keyCode === 229 ||
      native.key === "Process",
  );
}

const EN_REL_MONTH_DAY = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
});
const EN_REL_MONTH_DAY_YEAR = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
  year: "numeric",
});

/**
 * 友好相对时间文案（中英文自适应）
 */
export function formatRelativeTime(iso: string): string {
  const time = new Date(iso).getTime();
  if (Number.isNaN(time)) return "";
  const isEn = getCurrentLocale() === "en";
  const diffSec = Math.max(0, Math.floor((Date.now() - time) / 1000));
  if (diffSec < 45) return isEn ? "Just now" : "刚刚";
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return isEn ? `${diffMin}m ago` : `${diffMin} 分钟前`;
  const diffHour = Math.floor(diffMin / 60);
  if (diffHour < 24) return isEn ? `${diffHour}h ago` : `${diffHour} 小时前`;
  const diffDay = Math.floor(diffHour / 24);
  if (diffDay === 1) return isEn ? "Yesterday" : "昨天";
  if (diffDay < 7) return isEn ? `${diffDay}d ago` : `${diffDay} 天前`;
  const date = new Date(time);
  const now = new Date();
  const month = date.getMonth() + 1;
  const day = date.getDate();
  if (isEn) {
    return date.getFullYear() !== now.getFullYear()
      ? EN_REL_MONTH_DAY_YEAR.format(date)
      : EN_REL_MONTH_DAY.format(date);
  }
  if (date.getFullYear() === now.getFullYear()) {
    return `${month}月${day}日`;
  }
  return `${date.getFullYear()}/${month}/${day}`;
}

/**
 * 回收站剩余保留天数
 */
export function remainingTrashDays(
  deletedAt: string | null | undefined,
  retentionDays = 30,
): number {
  if (!deletedAt) return retentionDays;
  const deleted = new Date(deletedAt).getTime();
  if (Number.isNaN(deleted)) return retentionDays;
  const elapsedDays = Math.floor((Date.now() - deleted) / (24 * 60 * 60 * 1000));
  return Math.max(1, retentionDays - elapsedDays);
}

/**
 * 将本地/浏览器 File 转为纯 base64 字符串（不含 data:...;base64, 前缀）
 */
export function fileToBase64(file: File | Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === "string" ? reader.result : "";
      const commaIdx = result.indexOf(",");
      resolve(commaIdx >= 0 ? result.slice(commaIdx + 1) : result);
    };
    reader.onerror = () => reject(reader.error ?? new Error("读取图片失败"));
    reader.readAsDataURL(file);
  });
}

/**
 * 从 Markdown 正文提取第一张图片路径（用于 ⌘K 含图片结果小缩略图）
 */
export function extractFirstImagePath(body: string): string | null {
  const match = body.match(/!\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)/);
  return match ? match[1] : null;
}

/**
 * 清理 Markdown 语法用于摘要/展示
 */
export function stripMarkdownPreview(body: string): string {
  const imgTag = getCurrentLocale() === "en" ? "[Image]" : "[图片]";
  return body
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, imgTag)
    .replace(/```[\s\S]*?```/g, (m) => m.replace(/```\w*\n?/g, "").replace(/```/g, "").trim())
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/^\s*[-*+]\s+\[[ xX]\]\s+/gm, "☐ ")
    .replace(/^#{1,6}\s+/gm, "")
    .replace(/[*_`>~]/g, "")
    .replace(/\s+/g, " ")
    .trim();
}
