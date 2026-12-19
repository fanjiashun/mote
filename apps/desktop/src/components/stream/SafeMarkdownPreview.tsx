import React, { useCallback, useMemo } from "react";
import { Check, Play } from "lucide-react";
import { resolveAssetUrl } from "@/lib/moteApi";
import { useMoteStore } from "@/store/useMoteStore";
import { translate, useI18n } from "@/i18n";

interface SafeMarkdownPreviewProps {
  body: string;
  vaultPath: string;
  noteId?: string;
  compact?: boolean;
  readOnly?: boolean;
  /** 跳过模块级 LRU 块解析缓存（流式生成高频刷新场景传 true，避免冲刷正常卡片缓存） */
  skipCache?: boolean;
  /** 空模板样式预览模式：将【...】与 YYYY-MM-DD 等占位提示渲染为浅色待填字段胶囊 */
  templatePreview?: boolean;
  onToggleTask?: (lineIndex: number, nextChecked: boolean) => void;
  onSeekTimestamp?: (seconds: number) => void;
}

// 模块级预编译正则，彻底消除逐行 new RegExp() 重复编译开销
const SUMMARY_MARKER_LINE_RE = /^\s*<!--\s*mote:summary:(?:start|end)\s*-->\s*$/;
const SUMMARY_MARKER_GLOBAL_RE = /<!--\s*mote:summary:(?:start|end)\s*-->/g;
const CODE_BLOCK_GLOBAL_RE = /```[\s\S]*?```/g;
const IMAGE_GLOBAL_RE = /!\[([^\]]*)\]\([^)]+\)/g;
const HEADING_STRIP_RE = /^\s*#{1,6}\s+/gm;
const WHITESPACE_GLOBAL_RE = /\s+/g;

const FENCE_START_RE = /^\s*(```|~~~)/;
const STANDALONE_IMG_RE = /^!\[([^\]]*)\]\(([^)\s]+)(?:\s+"[^"]*")?\)$/;
const TASK_LINE_RE = /^(\s*[-*+]\s+)\[([ xX])\]\s*(.*)$/;
const HEADING_LINE_RE = /^(#{1,6})\s+(.+)$/;
const QUOTE_LINE_RE = /^>\s?(.*)$/;
const HR_LINE_RE = /^\s*([-*_])\1{2,}\s*$/;
const UL_LINE_RE = /^(\s*)[-*+]\s+(.+)$/;
const TABLE_SEP_RE = /^\s*\|?\s*:?-{3,}:?\s*(\|\s*:?-{3,}:?\s*)+\|?\s*$/;
const PLACEHOLDER_SPLIT_RE = /(【[^】]+】|YYYY-MM-DD)/g;

function splitTableRowCells(line: string): string[] {
  const trimmed = line.trim();
  const withoutEdges = trimmed.replace(/^\|/, "").replace(/\|$/, "");
  // 支持单元格内转义 `\|`
  const cells: string[] = [];
  let cur = "";
  for (let i = 0; i < withoutEdges.length; i += 1) {
    if (withoutEdges[i] === "\\" && withoutEdges[i + 1] === "|") {
      cur += "|";
      i += 1;
    } else if (withoutEdges[i] === "|") {
      cells.push(cur.trim());
      cur = "";
    } else {
      cur += withoutEdges[i];
    }
  }
  cells.push(cur.trim());
  return cells;
}

const INLINE_TOKEN_RE =
  /(`[^`]+`|\*\*[^*]+\*\*|\[[^\]]+\]\(https?:\/\/[^)\s]+\)|\[(?:\d{1,2}:)?\d{1,2}:\d{2}\]|https?:\/\/[^\s)\]>]+|(?:^|[\s，。；、])#[A-Za-z0-9_\-\u4e00-\u9fff]{1,24})/g;
const MD_LINK_EXACT_RE = /^\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)$/;
const TIMESTAMP_EXACT_RE = /^\[(?:(\d{1,2}):)?(\d{1,2}):(\d{2})\]$/;
const HTTP_PREFIX_RE = /^https?:\/\//;

type InlineToken =
  | { kind: "text"; value: string }
  | { kind: "code"; value: string }
  | { kind: "bold"; value: string }
  | { kind: "link"; label: string; href: string }
  | { kind: "timestamp"; label: string; seconds: number }
  | { kind: "tag"; prefix: string; tag: string };

type ParsedBlock =
  | { kind: "code"; key: string; lang: string; content: string }
  | { kind: "img"; key: string; alt: string; rawSrc: string }
  | { kind: "task"; key: string; lineIndex: number; checked: boolean; tokens: InlineToken[] }
  | { kind: "heading"; key: string; level: number; tokens: InlineToken[] }
  | { kind: "quote"; key: string; tokens: InlineToken[] }
  | { kind: "hr"; key: string }
  | { kind: "table"; key: string; headers: InlineToken[][]; rows: InlineToken[][][] }
  | { kind: "ul"; key: string; tokens: InlineToken[] }
  | { kind: "space"; key: string }
  | { kind: "p"; key: string; tokens: InlineToken[] };

// 容量 400 条的模块级 LRU 解析缓存（快速虚拟滚动回看时直接命中缓存，10x~100x 提速）
const MAX_PARSE_CACHE = 400;
const parsedBlocksCache = new Map<string, ParsedBlock[]>();
const compactTextCache = new Map<string, string>();

function lruGet<V>(cache: Map<string, V>, key: string): V | undefined {
  const hit = cache.get(key);
  if (hit !== undefined) {
    cache.delete(key);
    cache.set(key, hit);
  }
  return hit;
}

function lruSet<V>(cache: Map<string, V>, key: string, val: V): void {
  if (cache.has(key)) {
    cache.delete(key);
  } else if (cache.size >= MAX_PARSE_CACHE) {
    const oldest = cache.keys().next().value;
    if (oldest !== undefined) cache.delete(oldest);
  }
  cache.set(key, val);
}

/** 将 [mm:ss] 或 [hh:mm:ss] 解析为秒数 */
function parseTimestampSeconds(token: string): number | null {
  const m = TIMESTAMP_EXACT_RE.exec(token);
  if (!m) return null;
  const hrs = m[1] ? Number(m[1]) : 0;
  const mins = Number(m[2]);
  const secs = Number(m[3]);
  if (secs >= 60 || (m[1] && mins >= 60)) return null;
  return hrs * 3600 + mins * 60 + secs;
}

function tokenizeInline(text: string): InlineToken[] {
  const tokens: InlineToken[] = [];
  let lastIndex = 0;
  INLINE_TOKEN_RE.lastIndex = 0;
  let match: RegExpExecArray | null;

  while ((match = INLINE_TOKEN_RE.exec(text)) !== null) {
    if (match.index > lastIndex) {
      tokens.push({ kind: "text", value: text.slice(lastIndex, match.index) });
    }
    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`")) {
      tokens.push({ kind: "code", value: token.slice(1, -1) });
    } else if (token.startsWith("**") && token.endsWith("**")) {
      tokens.push({ kind: "bold", value: token.slice(2, -2) });
    } else if (token.startsWith("[")) {
      const m = MD_LINK_EXACT_RE.exec(token);
      if (m) {
        tokens.push({ kind: "link", label: m[1], href: m[2] });
      } else {
        const secs = parseTimestampSeconds(token);
        if (secs !== null) {
          tokens.push({ kind: "timestamp", label: token.slice(1, -1), seconds: secs });
        } else {
          tokens.push({ kind: "text", value: token });
        }
      }
    } else if (HTTP_PREFIX_RE.test(token)) {
      tokens.push({ kind: "link", label: token, href: token });
    } else {
      const hashIdx = token.indexOf("#");
      tokens.push({
        kind: "tag",
        prefix: token.slice(0, hashIdx),
        tag: token.slice(hashIdx),
      });
    }
    lastIndex = match.index + token.length;
  }

  if (lastIndex < text.length) {
    tokens.push({ kind: "text", value: text.slice(lastIndex) });
  }
  return tokens;
}

function parseMarkdownBlocks(body: string, skipCache = false): ParsedBlock[] {
  if (!skipCache) {
    const cached = lruGet(parsedBlocksCache, body);
    if (cached) return cached;
  }

  const normalized = body.includes("\r") ? body.replace(/\r\n/g, "\n") : body;
  const lines = normalized.split("\n");
  const blocks: ParsedBlock[] = [];

  let i = 0;
  while (i < lines.length) {
    const line = lines[i];

    if (SUMMARY_MARKER_LINE_RE.test(line)) {
      i += 1;
      continue;
    }

    if (FENCE_START_RE.test(line)) {
      const trimmed = line.trim();
      const fence = trimmed.slice(0, 3);
      const lang = trimmed.slice(3).trim();
      const codeLines: string[] = [];
      const startIdx = i;
      i += 1;
      while (i < lines.length && !lines[i].trim().startsWith(fence)) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1;
      blocks.push({
        kind: "code",
        key: `code-${startIdx}`,
        lang,
        content: codeLines.join("\n"),
      });
      continue;
    }

    const imgMatch = STANDALONE_IMG_RE.exec(line.trim());
    if (imgMatch) {
      blocks.push({
        kind: "img",
        key: `img-${i}`,
        alt: imgMatch[1],
        rawSrc: imgMatch[2],
      });
      i += 1;
      continue;
    }

    const taskMatch = TASK_LINE_RE.exec(line);
    if (taskMatch) {
      blocks.push({
        kind: "task",
        key: `task-${i}`,
        lineIndex: i,
        checked: taskMatch[2].toLowerCase() === "x",
        tokens: tokenizeInline(taskMatch[3]),
      });
      i += 1;
      continue;
    }

    const hMatch = HEADING_LINE_RE.exec(line);
    if (hMatch) {
      blocks.push({
        kind: "heading",
        key: `h-${i}`,
        level: hMatch[1].length,
        tokens: tokenizeInline(hMatch[2]),
      });
      i += 1;
      continue;
    }

    const qMatch = QUOTE_LINE_RE.exec(line);
    if (qMatch) {
      blocks.push({
        kind: "quote",
        key: `q-${i}`,
        tokens: tokenizeInline(qMatch[1]),
      });
      i += 1;
      continue;
    }

    if (HR_LINE_RE.test(line)) {
      blocks.push({ kind: "hr", key: `hr-${i}` });
      i += 1;
      continue;
    }

    // Markdown 表格（表头行 + --- 分隔行 + 数据行）
    if (
      line.includes("|") &&
      i + 1 < lines.length &&
      TABLE_SEP_RE.test(lines[i + 1])
    ) {
      const headerCells = splitTableRowCells(line);
      const colCount = headerCells.length;
      const headers = headerCells.map((c) => tokenizeInline(c));
      const startRow = i;
      i += 2;
      const bodyRows: InlineToken[][][] = [];
      while (i < lines.length) {
        const rowLine = lines[i];
        if (!rowLine.trim() || !rowLine.includes("|")) break;
        const cells = splitTableRowCells(rowLine);
        while (cells.length < colCount) cells.push("");
        bodyRows.push(cells.slice(0, colCount).map((c) => tokenizeInline(c)));
        i += 1;
      }
      blocks.push({
        kind: "table",
        key: `tbl-${startRow}`,
        headers,
        rows: bodyRows,
      });
      continue;
    }

    const ulMatch = UL_LINE_RE.exec(line);
    if (ulMatch) {
      blocks.push({
        kind: "ul",
        key: `ul-${i}`,
        tokens: tokenizeInline(ulMatch[2]),
      });
      i += 1;
      continue;
    }

    if (line.trim() === "") {
      blocks.push({ kind: "space", key: `sp-${i}` });
      i += 1;
      continue;
    }

    blocks.push({
      kind: "p",
      key: `p-${i}`,
      tokens: tokenizeInline(line),
    });
    i += 1;
  }

  if (!skipCache) {
    lruSet(parsedBlocksCache, body, blocks);
  }
  return blocks;
}

function getCompactLine(body: string, codeBadge: string, imgBadge: string): string {
  const cacheKey = `${codeBadge}\0${imgBadge}\0${body}`;
  const cached = lruGet(compactTextCache, cacheKey);
  if (cached !== undefined) return cached;

  const singleLine = body
    .replace(SUMMARY_MARKER_GLOBAL_RE, " ")
    .replace(CODE_BLOCK_GLOBAL_RE, codeBadge)
    .replace(IMAGE_GLOBAL_RE, imgBadge)
    .replace(HEADING_STRIP_RE, "")
    .replace(WHITESPACE_GLOBAL_RE, " ")
    .trim();
  lruSet(compactTextCache, cacheKey, singleLine);
  return singleLine;
}

function renderTextWithPlaceholders(
  text: string,
  keyPrefix: string,
  templatePreview: boolean,
): React.ReactNode {
  if (!templatePreview) return text;
  const parts = text.split(PLACEHOLDER_SPLIT_RE);
  if (parts.length <= 1) return text;
  return parts.map((part, idx) => {
    if (!part) return null;
    if (
      (part.startsWith("【") && part.endsWith("】")) ||
      part === "YYYY-MM-DD"
    ) {
      const display = part.startsWith("【") ? part.slice(1, -1) : part;
      return (
        <span
          key={`${keyPrefix}-ph-${idx}`}
          className="mx-0.5 inline-block rounded border border-dashed border-[var(--mote-accent)]/40 bg-[var(--mote-accent-soft)]/45 px-1.5 py-[1px] text-[12px] font-normal text-[var(--mote-text-secondary)]"
        >
          {display}
        </span>
      );
    }
    return <React.Fragment key={`${keyPrefix}-tx-${idx}`}>{part}</React.Fragment>;
  });
}

function renderTokens(
  tokens: InlineToken[],
  onSeek: (seconds: number) => void,
  canSeek: boolean,
  templatePreview = false,
): React.ReactNode[] {
  const out: React.ReactNode[] = [];
  for (let i = 0; i < tokens.length; i += 1) {
    const tk = tokens[i];
    switch (tk.kind) {
      case "text":
        out.push(
          <React.Fragment key={i}>
            {renderTextWithPlaceholders(tk.value, `t-${i}`, templatePreview)}
          </React.Fragment>,
        );
        break;
      case "code":
        out.push(
          <code
            key={i}
            className="rounded bg-[var(--mote-code-bg)] px-1.5 py-0.5 font-mono text-[12.5px] text-[var(--mote-text)]"
          >
            {tk.value}
          </code>,
        );
        break;
      case "bold":
        out.push(
          <strong key={i} className="font-semibold text-[var(--mote-text)]">
            {tk.value}
          </strong>,
        );
        break;
      case "link":
        out.push(
          <a
            key={i}
            href={tk.href}
            target="_blank"
            rel="noopener noreferrer"
            onClick={(e) => e.stopPropagation()}
            className="text-[var(--mote-accent)] underline decoration-[var(--mote-accent)]/40 underline-offset-2 hover:decoration-[var(--mote-accent)]"
          >
            {tk.label}
          </a>,
        );
        break;
      case "timestamp":
        out.push(
          <button
            key={i}
            type="button"
            title={
              canSeek
                ? translate("preview.seekAudio", { time: tk.label })
                : translate("preview.timestamp", { time: tk.label })
            }
            onMouseDown={(e) => e.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              if (canSeek) {
                onSeek(tk.seconds);
              }
            }}
            className="mx-0.5 inline-flex items-center gap-0.5 rounded-full border border-[var(--mote-accent)]/25 bg-[var(--mote-accent-soft)] px-1.5 py-[1px] align-baseline font-mono text-[11px] leading-[1.35] tabular-nums text-[var(--mote-accent)] transition-colors hover:bg-[var(--mote-accent)] hover:text-white"
          >
            <Play className="h-2.5 w-2.5 fill-current" />
            <span>{tk.label}</span>
          </button>,
        );
        break;
      case "tag":
        if (tk.prefix) out.push(tk.prefix);
        out.push(
          <span key={i} className="text-[var(--mote-accent)]">
            {tk.tag}
          </span>,
        );
        break;
    }
  }
  return out;
}

/**
 * 纯 React 安全只读 Markdown 渲染器（React.memo + 预编译正则 + 400 条 LRU 解析缓存）：
 * - 不使用 dangerouslySetInnerHTML，天然免疫 XSS
 * - 统一支持 # ~ ###### 标题，兼容 \r\n 换行
 */
export const SafeMarkdownPreview = React.memo(function SafeMarkdownPreview({
  body,
  vaultPath,
  noteId,
  compact = false,
  readOnly = false,
  skipCache = false,
  templatePreview = false,
  onToggleTask,
  onSeekTimestamp,
}: SafeMarkdownPreviewProps) {
  const { t } = useI18n();

  const handleSeek = useCallback(
    (seconds: number) => {
      if (onSeekTimestamp) {
        onSeekTimestamp(seconds);
        return;
      }
      if (noteId) {
        useMoteStore.getState().seekCardAudio(noteId, seconds);
      }
    },
    [noteId, onSeekTimestamp],
  );

  const parsed = useMemo(
    () => (compact ? [] : parseMarkdownBlocks(body, skipCache)),
    [compact, body, skipCache],
  );

  if (compact) {
    const singleLine = getCompactLine(
      body,
      t("preview.codeBadge"),
      t("preview.imageBadge"),
    );
    return (
      <div className="truncate text-[14px] leading-[1.6] text-[var(--mote-text)]">
        {singleLine || "\u00A0"}
      </div>
    );
  }

  const canSeek = Boolean(noteId || onSeekTimestamp);

  return (
    <div className="space-y-0.5">
      {parsed.map((block) => {
        switch (block.kind) {
          case "code":
            return (
              <pre
                key={block.key}
                className="my-2 overflow-x-auto rounded-lg border border-[var(--mote-border)] bg-[var(--mote-code-bg)] px-3 py-2 font-mono text-[12.5px] leading-[1.55] text-[var(--mote-text)]"
              >
                {block.lang && (
                  <div className="mb-1 text-[10.5px] uppercase tracking-wider text-[var(--mote-text-muted)]">
                    {block.lang}
                  </div>
                )}
                <code>{block.content}</code>
              </pre>
            );
          case "img": {
            const alt = block.alt || t("preview.imageAlt");
            const src = resolveAssetUrl(block.rawSrc, vaultPath);
            if (!src) {
              return (
                <div key={block.key} className="my-1 text-[12px] text-[var(--mote-text-muted)]">
                  [{alt}]
                </div>
              );
            }
            return (
              <div key={block.key} className="my-2">
                <img
                  src={src}
                  alt={alt}
                  loading="lazy"
                  className="max-h-[300px] max-w-full rounded-lg border border-[var(--mote-border)] bg-[var(--mote-code-bg)] object-contain"
                />
              </div>
            );
          }
          case "task":
            return (
              <div
                key={block.key}
                className="flex items-start gap-2 py-[2px] text-[14.5px] leading-[1.7]"
              >
                <button
                  type="button"
                  disabled={readOnly}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (!readOnly && onToggleTask) {
                      onToggleTask(block.lineIndex, !block.checked);
                    }
                  }}
                  className={`mt-[5px] flex h-[15px] w-[15px] shrink-0 items-center justify-center rounded-[4px] border transition-colors ${
                    block.checked
                      ? "border-[var(--mote-accent)] bg-[var(--mote-accent)] text-white"
                      : "border-[var(--mote-border-strong)] bg-transparent hover:border-[var(--mote-accent)]"
                  }`}
                  aria-label={
                    block.checked ? t("preview.markIncomplete") : t("preview.markComplete")
                  }
                >
                  {block.checked && <Check className="h-2.5 w-2.5" strokeWidth={2.5} />}
                </button>
                <span
                  className={`min-w-0 flex-1 break-words ${
                    block.checked
                      ? "text-[var(--mote-text-muted)] line-through"
                      : "text-[var(--mote-text)]"
                  }`}
                >
                  {renderTokens(block.tokens, handleSeek, canSeek, templatePreview)}
                </span>
              </div>
            );
          case "heading": {
            const cls =
              block.level === 1
                ? "mt-1 mb-1.5 text-[17.5px] font-semibold tracking-tight text-[var(--mote-text)]"
                : block.level === 2
                  ? templatePreview
                    ? "mt-3 mb-1.5 border-b border-[var(--mote-border)] pb-1 text-[14.5px] font-semibold text-[var(--mote-text)]"
                    : "mt-1 mb-0.5 text-[16px] font-semibold text-[var(--mote-text)]"
                  : block.level === 3
                    ? "mt-2 text-[13.5px] font-semibold text-[var(--mote-text)]"
                    : "mt-0.5 text-[14px] font-medium text-[var(--mote-text-secondary)]";
            return (
              <div key={block.key} className={cls}>
                {renderTokens(block.tokens, handleSeek, canSeek, templatePreview)}
              </div>
            );
          }
          case "quote":
            return (
              <div
                key={block.key}
                className="my-1 border-l-2 border-[var(--mote-border-strong)] pl-3 text-[14px] leading-[1.65] text-[var(--mote-text-secondary)]"
              >
                {renderTokens(block.tokens, handleSeek, canSeek, templatePreview)}
              </div>
            );
          case "hr":
            return (
              <hr key={block.key} className="my-2.5 border-t border-[var(--mote-border)]" />
            );
          case "table":
            return (
              <div
                key={block.key}
                className="my-2.5 overflow-x-auto rounded-lg border border-[var(--mote-border-strong)]/80"
              >
                <table className="w-full border-collapse text-left text-[12.5px] leading-[1.55]">
                  <thead>
                    <tr className="bg-[var(--mote-list)]/85">
                      {block.headers.map((cellTokens, cIdx) => (
                        <th
                          key={cIdx}
                          className="border-b border-r border-[var(--mote-border)] px-3 py-2 font-semibold text-[var(--mote-text)] last:border-r-0"
                        >
                          {renderTokens(cellTokens, handleSeek, canSeek, templatePreview)}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {block.rows.map((row, rIdx) => (
                      <tr
                        key={rIdx}
                        className="border-b border-[var(--mote-border)]/75 last:border-b-0 odd:bg-[var(--mote-card-fresh)] even:bg-[var(--mote-list)]/25"
                      >
                        {row.map((cellTokens, cIdx) => (
                          <td
                            key={cIdx}
                            className="border-r border-[var(--mote-border)]/75 px-3 py-2 align-top text-[var(--mote-text)] last:border-r-0"
                          >
                            {renderTokens(cellTokens, handleSeek, canSeek, templatePreview)}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            );
          case "ul":
            return (
              <div
                key={block.key}
                className="flex items-start gap-2 text-[14px] leading-[1.7]"
              >
                <span className="mt-[10px] h-1 w-1 shrink-0 rounded-full bg-[var(--mote-text-muted)]" />
                <span className="min-w-0 flex-1 break-words">
                  {renderTokens(block.tokens, handleSeek, canSeek, templatePreview)}
                </span>
              </div>
            );
          case "space":
            return <div key={block.key} className="h-2" />;
          case "p":
            return (
              <p
                key={block.key}
                className="break-words text-[14px] leading-[1.7] text-[var(--mote-text)]"
              >
                {renderTokens(block.tokens, handleSeek, canSeek, templatePreview)}
              </p>
            );
        }
      })}
    </div>
  );
});
