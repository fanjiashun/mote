import React, { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { isImeComposing } from "@/lib/ime";

export interface ContextMenuItem {
  type: "item";
  id: string;
  label: string;
  /** 若提供，首次点击将原地切换为二次确认文案，再次点击才真正触发 */
  confirmLabel?: string;
  icon?: React.ReactNode;
  shortcut?: string;
  danger?: boolean;
  disabled?: boolean;
  onSelect: () => void | Promise<unknown>;
}

export interface ContextMenuSeparator {
  type: "separator";
  id: string;
}

export type ContextMenuEntry = ContextMenuItem | ContextMenuSeparator;

interface ContextMenuState {
  x: number;
  y: number;
  entries: ContextMenuEntry[];
}

let currentMenu: ContextMenuState | null = null;
const listeners = new Set<() => void>();

function emit() {
  for (const l of listeners) l();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function getSnapshot(): ContextMenuState | null {
  return currentMenu;
}

/**
 * 判定当前右键目标是否应放行 macOS 原生菜单：
 * - 有非空文本选区时放行（保留系统复制、查询词典、翻译、朗读、服务等原生能力）
 * - 位于输入框 / 文本域 / 富文本编辑区 / CodeMirror 编辑器内时放行
 */
export function shouldAllowNativeContextMenu(target: EventTarget | null): boolean {
  if (typeof window !== "undefined") {
    const selectedText = window.getSelection()?.toString() ?? "";
    if (selectedText.trim().length > 0) {
      return true;
    }
  }
  if (!(target instanceof HTMLElement)) return false;
  if (target.tagName === "INPUT" || target.tagName === "TEXTAREA") {
    const input = target as HTMLInputElement | HTMLTextAreaElement;
    if (!input.disabled) return true;
  }
  if (target.isContentEditable) return true;
  if (target.closest(".cm-editor")) return true;
  return false;
}

/** 清理首尾冗余分割线与连续重复分割线 */
function normalizeEntries(entries: ContextMenuEntry[]): ContextMenuEntry[] {
  const out: ContextMenuEntry[] = [];
  for (const entry of entries) {
    if (entry.type === "separator") {
      if (out.length === 0 || out[out.length - 1].type === "separator") continue;
      out.push(entry);
    } else {
      out.push(entry);
    }
  }
  while (out.length > 0 && out[out.length - 1].type === "separator") {
    out.pop();
  }
  return out;
}

export function openContextMenu(
  e: React.MouseEvent | MouseEvent,
  entries: ContextMenuEntry[],
): void {
  const normalized = normalizeEntries(entries);
  if (normalized.length === 0) return;
  e.preventDefault();
  e.stopPropagation();
  currentMenu = {
    x: e.clientX,
    y: e.clientY,
    entries: normalized,
  };
  emit();
}

export function closeContextMenu(): void {
  if (!currentMenu) return;
  currentMenu = null;
  emit();
}

/**
 * 挂载在窗口顶层的自定义右键菜单宿主，同时承担空白处屏蔽 WebView 默认菜单的职责。
 */
export function ContextMenuHost() {
  const menu = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number; ready: boolean }>({
    left: 0,
    top: 0,
    ready: false,
  });
  const [activeId, setActiveId] = useState<string | null>(null);
  const [confirmingId, setConfirmingId] = useState<string | null>(null);

  // 全局拦截非编辑区的浏览器默认右键菜单（去除 Reload / Inspect Element 等网页感选项）
  useEffect(() => {
    const onGlobalContextMenu = (e: MouseEvent) => {
      if (e.defaultPrevented) return;
      if (shouldAllowNativeContextMenu(e.target)) {
        closeContextMenu();
        return;
      }
      e.preventDefault();
      closeContextMenu();
    };
    document.addEventListener("contextmenu", onGlobalContextMenu);
    return () => document.removeEventListener("contextmenu", onGlobalContextMenu);
  }, []);

  // 打开新菜单时重置高亮与二次确认状态
  useEffect(() => {
    setActiveId(null);
    setConfirmingId(null);
  }, [menu]);

  // 测量菜单尺寸并做视口边界翻转
  useLayoutEffect(() => {
    if (!menu) return;
    const el = menuRef.current;
    const margin = 8;
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const rect = el?.getBoundingClientRect();
    const width = rect?.width ?? 200;
    const height = rect?.height ?? 200;

    let left = menu.x;
    let top = menu.y;
    if (left + width + margin > vw) {
      left = Math.max(margin, menu.x - width);
    }
    if (top + height + margin > vh) {
      top = Math.max(margin, menu.y - height);
    }
    setPos({ left, top, ready: true });
  }, [menu]);

  // 外部点击、滚动、失焦、窗口缩放、键盘导航
  useEffect(() => {
    if (!menu) return;

    const actionableItems = menu.entries.filter(
      (entry): entry is ContextMenuItem => entry.type === "item" && !entry.disabled,
    );

    const onPointerDown = (e: MouseEvent) => {
      if (menuRef.current && menuRef.current.contains(e.target as Node)) return;
      closeContextMenu();
    };
    const onScroll = (e: Event) => {
      if (menuRef.current && menuRef.current.contains(e.target as Node)) return;
      closeContextMenu();
    };
    const onBlurOrResize = () => closeContextMenu();

    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key === "Escape") {
        e.preventDefault();
        closeContextMenu();
        return;
      }
      if (actionableItems.length === 0) return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const curIdx = actionableItems.findIndex((i) => i.id === activeId);
        const delta = e.key === "ArrowDown" ? 1 : -1;
        const nextIdx =
          curIdx < 0
            ? delta > 0
              ? 0
              : actionableItems.length - 1
            : (curIdx + delta + actionableItems.length) % actionableItems.length;
        setActiveId(actionableItems[nextIdx].id);
        setConfirmingId(null);
      } else if (e.key === "Enter" && activeId) {
        e.preventDefault();
        const item = actionableItems.find((i) => i.id === activeId);
        if (!item) return;
        if (item.confirmLabel && confirmingId !== item.id) {
          setConfirmingId(item.id);
          return;
        }
        closeContextMenu();
        void item.onSelect();
      }
    };

    window.addEventListener("mousedown", onPointerDown, true);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onBlurOrResize);
    window.addEventListener("blur", onBlurOrResize);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("mousedown", onPointerDown, true);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onBlurOrResize);
      window.removeEventListener("blur", onBlurOrResize);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [menu, activeId, confirmingId]);

  if (!menu) return null;

  return (
    <div
      ref={menuRef}
      role="menu"
      onContextMenu={(e) => e.preventDefault()}
      style={{
        left: pos.left,
        top: pos.top,
        visibility: pos.ready ? "visible" : "hidden",
      }}
      className="anim-qc-enter fixed z-[90] min-w-[192px] max-w-[264px] select-none rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] p-1 shadow-[var(--mote-shadow-float)]"
    >
      {menu.entries.map((entry) => {
        if (entry.type === "separator") {
          return <div key={entry.id} role="separator" className="my-1 h-px bg-[var(--mote-border)]" />;
        }
        const isConfirming = Boolean(entry.confirmLabel && confirmingId === entry.id);
        const isActive = activeId === entry.id;
        return (
          <button
            key={entry.id}
            type="button"
            role="menuitem"
            disabled={entry.disabled}
            onMouseEnter={() => {
              if (!entry.disabled) setActiveId(entry.id);
            }}
            onMouseLeave={() => {
              if (activeId === entry.id) setActiveId(null);
            }}
            onClick={(e) => {
              e.stopPropagation();
              if (entry.disabled) return;
              if (entry.confirmLabel && !isConfirming) {
                setConfirmingId(entry.id);
                return;
              }
              closeContextMenu();
              void entry.onSelect();
            }}
            className={`flex w-full items-center justify-between gap-3 rounded-lg px-2.5 py-1.5 text-left text-[12.5px] transition-colors disabled:cursor-not-allowed disabled:opacity-40 ${
              isConfirming
                ? "bg-[var(--mote-danger)] font-medium text-white"
                : entry.danger
                  ? isActive
                    ? "bg-[var(--mote-danger-soft)] text-[var(--mote-danger)]"
                    : "text-[var(--mote-danger)] hover:bg-[var(--mote-danger-soft)]"
                  : isActive
                    ? "bg-[var(--mote-hover)] text-[var(--mote-text)]"
                    : "text-[var(--mote-text)] hover:bg-[var(--mote-hover)]"
            }`}
          >
            <span className="flex min-w-0 items-center gap-2">
              {entry.icon && (
                <span
                  className={`flex h-3.5 w-3.5 shrink-0 items-center justify-center ${
                    isConfirming
                      ? "text-white"
                      : entry.danger
                        ? "text-[var(--mote-danger)]"
                        : "text-[var(--mote-text-secondary)]"
                  }`}
                >
                  {entry.icon}
                </span>
              )}
              <span className="truncate">{isConfirming ? entry.confirmLabel : entry.label}</span>
            </span>
            {entry.shortcut && !isConfirming && (
              <span className="shrink-0 text-[11px] text-[var(--mote-text-muted)]">
                {entry.shortcut}
              </span>
            )}
          </button>
        );
      })}
    </div>
  );
}
