import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  Maximize2,
  Sparkles,
  Trash2,
  GitMerge,
  Scissors,
  Link2,
  Lock,
  RotateCcw,
  ChevronDown,
  ChevronUp,
  Mic,
  FileAudio,
  Pencil,
  Copy,
  FileDown,
  FolderOpen,
  Check,
  Plus,
  X,
  Hash,
  Columns2,
  NotebookPen,
  FileText,
  History,
} from "lucide-react";
import {
  openContextMenu,
  shouldAllowNativeContextMenu,
  type ContextMenuEntry,
} from "@/components/overlays/ContextMenu";
import { SafeMarkdownPreview } from "@/components/stream/SafeMarkdownPreview";
import { CardVoiceBar } from "@/components/voice/CardVoiceBar";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { fileToBase64, isImeComposing } from "@/lib/ime";
import { splitCardBody } from "@/lib/cardSplit";
import {
  buildExportDocxBody,
  composeNoteBody,
  parseNoteSections,
  type DocxExportScope,
} from "@/lib/noteSections";
import { moteApi } from "@/lib/moteApi";
import type { StreamCard } from "@/types/mote";

interface StreamCardItemProps {
  noteId: string;
  isTrash: boolean;
}

interface StreamCardItemInnerProps {
  card: StreamCard;
  isTrash: boolean;
}

const RELATED_PREVIEW_COUNT = 4;

function formatTimeHM(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

function formatFullDateTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  return `${y}-${m}-${day} ${hh}:${mm}:${ss}`;
}

function isLongCard(body: string): boolean {
  if (body.length > 360) return true;
  let lineCount = 0;
  for (let i = 0; i < body.length; i++) {
    if (body.charCodeAt(i) === 10) {
      lineCount += 1;
      if (lineCount >= 9) return true;
    }
  }
  return false;
}

function hasRichMarkdownSyntax(card: StreamCard): boolean {
  if (
    card.note.has_image ||
    card.note.has_code ||
    card.note.has_todo ||
    card.note.has_link ||
    card.note.has_audio
  ) {
    return true;
  }
  return /(^|\n)\s*(#{1,3}\s|>\s|[-*+]\s|---+)|\*\*[^*]+\*\*|`[^`]+`|\[(?:\d{1,2}:)?\d{1,2}:\d{2}\]|<!--\s*mote:summary:/.test(
    card.body,
  );
}

function wasEditedAfterCreate(createdIso: string, updatedIso: string): boolean {
  const c = new Date(createdIso).getTime();
  const u = new Date(updatedIso).getTime();
  if (Number.isNaN(c) || Number.isNaN(u)) return false;
  return u - c > 90_000;
}

function shouldShowCardTitle(card: StreamCard, isRichPreview: boolean): boolean {
  const title = (card.note.title ?? "").trim();
  if (!title || title === "无标题笔记" || title === "无标题") {
    return false;
  }
  const trimmedBody = card.body.trim();
  // 如果正文第一行本身是 Markdown 标题且当前在渲染富预览，避免上下重复出现同一标题
  if (isRichPreview && /^#{1,3}\s+/.test(trimmedBody)) {
    const firstLineText = trimmedBody
      .split("\n")[0]
      .replace(/^#{1,3}\s+/, "")
      .trim();
    if (firstLineText === title) {
      return false;
    }
  }
  // 本地自动截的短标题如果与整段正文一字不差，不重复显示两遍
  if (card.note.title_source === "auto" && title === trimmedBody) {
    return false;
  }
  return true;
}

/** 根据点击的垂直比例估算文本偏移，让富渲染卡切入编辑时光标直接落在点击行 */
function estimateCursorOffset(body: string, ratioY: number): number {
  const lines = body.split("\n");
  if (lines.length <= 1) return body.length;
  const clamped = Math.max(0, Math.min(0.999, ratioY));
  const targetLine = Math.min(lines.length - 1, Math.floor(clamped * lines.length));
  let offset = 0;
  for (let i = 0; i < targetLine; i++) {
    offset += lines[i].length + 1;
  }
  return offset + lines[targetLine].length;
}

/** 用 caretRangeFromPoint / caretPositionFromPoint 精准计算纯文本点击落点的字符偏移，失败则按行比例兜底 */
function resolvePlainTextCaretOffset(
  container: HTMLElement | null,
  body: string,
  clientX: number,
  clientY: number,
): number {
  if (!body) return 0;
  if (container) {
    let targetNode: Node | null = null;
    let targetOffset = 0;
    const doc = document as Document & {
      caretRangeFromPoint?: (x: number, y: number) => Range | null;
      caretPositionFromPoint?: (
        x: number,
        y: number,
      ) => { offsetNode: Node; offset: number } | null;
    };

    if (typeof doc.caretRangeFromPoint === "function") {
      const range = doc.caretRangeFromPoint(clientX, clientY);
      if (range) {
        targetNode = range.startContainer;
        targetOffset = range.startOffset;
      }
    } else if (typeof doc.caretPositionFromPoint === "function") {
      const pos = doc.caretPositionFromPoint(clientX, clientY);
      if (pos) {
        targetNode = pos.offsetNode;
        targetOffset = pos.offset;
      }
    }

    if (targetNode && container.contains(targetNode)) {
      if (targetNode.nodeType === Node.TEXT_NODE) {
        const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT);
        let acc = 0;
        let current = walker.nextNode();
        while (current) {
          if (current === targetNode) {
            return Math.max(0, Math.min(body.length, acc + targetOffset));
          }
          acc += current.textContent?.length ?? 0;
          current = walker.nextNode();
        }
      } else if (targetNode === container) {
        return targetOffset === 0 ? 0 : body.length;
      }
    }

    const rect = container.getBoundingClientRect();
    if (rect.height > 0) {
      const ratioY = (clientY - rect.top) / rect.height;
      return estimateCursorOffset(body, ratioY);
    }
  }
  return body.length;
}

// 记录 pointerdown/mousedown 落在另一张卡片预览区时的目标 ID，
// 防止正在编辑的旧卡片在 blur 阶段同步折叠塌缩，把目标卡片顶跑导致 click 落空
let pendingSwitchTargetCardId: string | null = null;
let pendingSwitchReleaseCleanup: (() => void) | null = null;

function markPendingSwitchTarget(targetCardId: string) {
  pendingSwitchTargetCardId = targetCardId;
  if (pendingSwitchReleaseCleanup) {
    pendingSwitchReleaseCleanup();
    pendingSwitchReleaseCleanup = null;
  }
  const clearAfterClick = () => {
    window.removeEventListener("mouseup", clearAfterClick, true);
    window.removeEventListener("pointercancel", clearAfterClick, true);
    window.removeEventListener("blur", clearAfterClick);
    pendingSwitchReleaseCleanup = null;
    // 等同次点击的 click 事件派发完成后再重置并兜底收口旧编辑态
    window.setTimeout(() => {
      const prevTarget = pendingSwitchTargetCardId;
      pendingSwitchTargetCardId = null;
      const currentEditing = useMoteStore.getState().editingCardId;
      if (currentEditing && currentEditing !== prevTarget) {
        const activeEl = document.activeElement;
        const editingCardEl = document.getElementById(`stream-card-${currentEditing}`);
        if (!activeEl || !editingCardEl?.contains(activeEl)) {
          useMoteStore.getState().setEditingCardId(null);
        }
      }
    }, 0);
  };
  window.addEventListener("mouseup", clearAfterClick, true);
  window.addEventListener("pointercancel", clearAfterClick, true);
  window.addEventListener("blur", clearAfterClick);
  pendingSwitchReleaseCleanup = () => {
    window.removeEventListener("mouseup", clearAfterClick, true);
    window.removeEventListener("pointercancel", clearAfterClick, true);
    window.removeEventListener("blur", clearAfterClick);
  };
}

/**
 * 瀑布流独立纸卡：
 * - 永远是【单击直接编辑】，绝不需要双击；
 * - 普通短纯文本卡在非聚焦态渲染与 textarea 1:1 像素对齐的轻量 div（0 useLayoutEffect 回流）；
 *   点击正文时瞬间切入 textarea 并通过 caretRangeFromPoint 将光标精准落到点击位置；
 * - 含富 Markdown（图片/待办/代码/链接/标题）或长折叠卡在平时渲染精美预览，单击正文按落点行切入编辑并锁定最小高度防跳动；
 * - 虚拟滚动卸载保护：卸载时若仍有未落盘草稿，立即 flushPendingSave 绝不丢字；
 * - 使用 onBlur（而非 document.mousedown 抢占关闭），从 A 卡直接点 B 卡只需一次点击直达。
 */
export const StreamCardItem = React.memo(function StreamCardItem({
  noteId,
  isTrash,
}: StreamCardItemProps) {
  const card = useMoteStore((s) => s.cardsById[noteId]);
  if (!card) return null;
  return <StreamCardItemInner card={card} isTrash={isTrash} />;
});

const StreamCardItemInner = React.memo(function StreamCardItemInner({
  card,
  isTrash,
}: StreamCardItemInnerProps) {
  const { t } = useI18n();
  const noteId = card.note.id;

  const vaultPath = useMoteStore((s) => s.vaultPath);
  const density = useMoteStore((s) => s.density);
  const registerActiveEditorFlush = useMoteStore((s) => s.registerActiveEditorFlush);
  const storeEditing = useMoteStore((s) => !isTrash && s.editingCardId === noteId);
  const expanded = useMoteStore((s) => Boolean(s.expandedCardIds[noteId]));
  const relatedOpen = useMoteStore((s) => Boolean(s.openRelatedIds[noteId]));
  const relatedResult = useMoteStore((s) => s.relatedByNoteId[noteId]);
  const relatedItems = relatedResult?.items;
  const relatedTotal = relatedResult?.total ?? 0;
  const highlighted = useMoteStore((s) => s.highlightedCardId === noteId);
  const newlyCreated = useMoteStore((s) => s.newlyCreatedId === noteId);
  const organizing = useMoteStore((s) => s.organizingNoteId === noteId);
  const isBeingMerged = useMoteStore((s) => Boolean(s.mergingSourceIds[noteId]));
  const isMergeSource = useMoteStore((s) => s.mergeSourceId === noteId);
  const isMergeCandidate = useMoteStore(
    (s) => Boolean(!isTrash && s.mergeSourceId && s.mergeSourceId !== noteId),
  );
  const trashSelectMode = useMoteStore((s) => isTrash && s.trashSelectMode);
  const isTrashSelected = useMoteStore(
    (s) => isTrash && Boolean(s.selectedTrashIds[noteId]),
  );
  const isRecordingThis = useMoteStore((s) => s.activeRecording?.note_id === noteId);
  const hasOtherRecording = useMoteStore(
    (s) => Boolean(s.activeRecording && s.activeRecording.note_id !== noteId),
  );
  const isGeneratingSummary = useMoteStore(
    (s) => s.generatingSummary?.noteId === noteId,
  );
  const cachedRecCount = useMoteStore(
    (s) => s.noteRecordingsByNoteId[noteId]?.length ?? 0,
  );
  const hasAudio = Boolean(
    card.note.has_audio || (card.note.recording_count ?? 0) > 0 || cachedRecCount > 0,
  );

  const [draft, setDraft] = useState(card.body);
  const [activeSection, setActiveSection] = useState<"generated" | "notes">("generated");
  const [exportMenuOpen, setExportMenuOpen] = useState(false);
  const [focused, setFocused] = useState(false);
  const [editingTitle, setEditingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState((card.note.title ?? "").trim());
  const [timePopoverOpen, setTimePopoverOpen] = useState(false);
  const [summaryPopoverOpen, setSummaryPopoverOpen] = useState(false);
  const [confirmPurge, setConfirmPurge] = useState(false);
  const [relatedExpanded, setRelatedExpanded] = useState(false);
  const [topicPickerOpen, setTopicPickerOpen] = useState(false);
  const [topicPickerQuery, setTopicPickerQuery] = useState("");
  const topicPickerRef = useRef<HTMLDivElement | null>(null);
  const topicPickerInputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!topicPickerOpen) {
      setTopicPickerQuery("");
      return;
    }
    requestAnimationFrame(() => topicPickerInputRef.current?.focus());
    const onDocDown = (e: MouseEvent) => {
      if (topicPickerRef.current && !topicPickerRef.current.contains(e.target as Node)) {
        setTopicPickerOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key === "Escape") {
        setTopicPickerOpen(false);
      }
    };
    document.addEventListener("mousedown", onDocDown);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDocDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [topicPickerOpen]);

  const handleQuickUpdateTopics = async (
    nextTopics: string[],
    opts?: { lockTopics?: boolean },
  ) => {
    const cleaned = Array.from(
      new Set(nextTopics.map((x) => x.trim().replace(/^#+/, "").trim()).filter(Boolean)),
    ).slice(0, 1);
    const lockTopics =
      opts?.lockTopics !== undefined
        ? cleaned.length > 0 && opts.lockTopics
        : cleaned.length > 0;
    await useMoteStore.getState().updateCardMeta(noteId, {
      topics: cleaned,
      // 删光错分类时自动解锁；历史多流卡移出单个标签时保留原有锁定状态，避免误锁剩余 AI 流
      lockTopics,
      forceOverrideLocked: true,
    });
  };

  useEffect(() => {
    if (!relatedOpen) {
      setRelatedExpanded(false);
    }
  }, [relatedOpen]);

  const saveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const latestBodyRef = useRef(card.body);
  const dirtyRef = useRef(false);
  const activeSectionRef = useRef(activeSection);
  activeSectionRef.current = activeSection;
  const titleInputRef = useRef<HTMLInputElement | null>(null);
  const titleCommittedRef = useRef(false);
  const editingTitleRef = useRef(false);
  const titleDraftRef = useRef((card.note.title ?? "").trim());
  const prevDisplayTitleRef = useRef((card.note.title ?? "").trim());
  const cardRef = useRef<HTMLElement | null>(null);
  const timePopoverRef = useRef<HTMLDivElement | null>(null);
  const exportMenuRef = useRef<HTMLDivElement | null>(null);
  const previewRef = useRef<HTMLDivElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const pendingCursorRef = useRef<number | null>(null);
  const preservedMinHeightRef = useRef<number>(0);

  const sections = useMemo(() => parseNoteSections(draft), [draft]);
  const visibleBody = useMemo(() => {
    if (sections.hasBoth) {
      return activeSection === "generated" ? sections.generatedDoc : sections.handNotes;
    }
    if (sections.hasGenerated) {
      return sections.generatedDoc;
    }
    return draft;
  }, [sections, activeSection, draft]);

  const long = useMemo(() => isLongCard(visibleBody), [visibleBody]);
  const compact = density === "compact" && !storeEditing;
  const isEditing = storeEditing || focused || editingTitle;

  const richSyntax = useMemo(() => hasRichMarkdownSyntax(card), [card]);

  // 普通纯文本短卡：非聚焦态走 0 回流轻量 div，单击后瞬切 textarea 并精准落光标
  const isPlainShortCard =
    !isTrash &&
    !compact &&
    !long &&
    !isMergeCandidate &&
    !richSyntax &&
    !sections.hasGenerated;

  const showTextarea = storeEditing;

  useEffect(() => {
    if (!dirtyRef.current) {
      latestBodyRef.current = card.body;
      setDraft(card.body);
    }
  }, [card.body]);

  useEffect(() => {
    if (!editingTitle) {
      setTitleDraft((card.note.title ?? "").trim());
    }
  }, [card.note.title, editingTitle]);

  useLayoutEffect(() => {
    if (!editingTitle) return;
    const el = titleInputRef.current;
    if (!el) return;
    el.focus({ preventScroll: true });
    el.select();
  }, [editingTitle]);

  // 仅在真正进入编辑态渲染 textarea 时测量高度，非聚焦态 0 同步回流
  useLayoutEffect(() => {
    if (!showTextarea) return;
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    const minH = preservedMinHeightRef.current > 0 ? preservedMinHeightRef.current : 24;
    el.style.height = `${Math.max(minH, el.scrollHeight)}px`;
  }, [visibleBody, showTextarea]);

  // 点击切入编辑时，立即聚焦并将光标精准落到点击位置（含 WKWebView 首帧光标绘制兜底）
  useLayoutEffect(() => {
    if (!storeEditing) {
      setFocused(false);
      return;
    }
    const el = textareaRef.current;
    if (!el) return;
    const rawPos = pendingCursorRef.current ?? el.value.length;
    pendingCursorRef.current = null;
    const clamped = Math.max(0, Math.min(el.value.length, rawPos));

    if (document.activeElement !== el) {
      el.focus({ preventScroll: true });
    }
    el.setSelectionRange(clamped, clamped);
    if (document.activeElement === el) {
      setFocused(true);
    }

    // macOS WKWebView 在动态挂载 textarea + 修改高度后偶发首帧漏绘光标或丢焦，下一帧补一次确认
    const rafId = window.requestAnimationFrame(() => {
      if (useMoteStore.getState().editingCardId !== noteId) return;
      const cur = textareaRef.current;
      if (!cur) return;
      if (document.activeElement !== cur) {
        cur.focus({ preventScroll: true });
        const pos = Math.max(0, Math.min(cur.value.length, clamped));
        cur.setSelectionRange(pos, pos);
      }
      if (document.activeElement === cur) {
        setFocused(true);
      }
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [storeEditing, noteId]);

  const flushPendingSave = async (): Promise<void> => {
    if (
      editingTitleRef.current ||
      (titleInputRef.current && document.activeElement === titleInputRef.current)
    ) {
      await commitTitleEdit();
    }
    if (saveTimerRef.current) {
      clearTimeout(saveTimerRef.current);
      saveTimerRef.current = null;
    }
    if (dirtyRef.current) {
      dirtyRef.current = false;
      await useMoteStore.getState().saveCardContent(noteId, latestBodyRef.current);
    }
  };

  const flushPendingSaveRef = useRef(flushPendingSave);
  flushPendingSaveRef.current = flushPendingSave;

  // 卡片处于编辑态时向 store 注册活跃编辑器刷盘钩子，防止生成文档等操作读到未落盘手记
  useEffect(() => {
    if (!isEditing) return;
    return registerActiveEditorFlush(noteId, () => flushPendingSaveRef.current());
  }, [isEditing, noteId, registerActiveEditorFlush]);

  const handleAiOrganize = async () => {
    const currentTitle = editingTitle
      ? titleDraft.trim()
      : card.note.title_source === "user"
        ? card.note.title.trim()
        : "";
    const currentBody = latestBodyRef.current.trim();
    if (!currentTitle && !currentBody && !hasAudio) {
      useMoteStore.getState().showNotice(t("toast.organizeEmpty"));
      return;
    }
    await flushPendingSave();
    await useMoteStore.getState().triggerAiOrganize(noteId);
  };

  // 合并打包后平滑收拢源卡占位，避免 820ms 移除时下方卡片瞬间跳动
  useLayoutEffect(() => {
    const el = cardRef.current;
    if (!isBeingMerged || !el) return;
    const initialH = el.offsetHeight;
    el.style.height = `${initialH}px`;
    el.style.overflow = "hidden";
    el.style.boxSizing = "border-box";
    const timer = window.setTimeout(() => {
      if (!cardRef.current) return;
      cardRef.current.style.transition =
        "height 420ms cubic-bezier(0.22, 1, 0.36, 1), padding-top 420ms cubic-bezier(0.22, 1, 0.36, 1), padding-bottom 420ms cubic-bezier(0.22, 1, 0.36, 1), margin-top 420ms cubic-bezier(0.22, 1, 0.36, 1)";
      cardRef.current.style.height = "0px";
      cardRef.current.style.paddingTop = "0px";
      cardRef.current.style.paddingBottom = "0px";
      cardRef.current.style.marginTop = "0px";
    }, 280);
    return () => {
      window.clearTimeout(timer);
      if (el) {
        el.style.transition = "";
        el.style.height = "";
        el.style.paddingTop = "";
        el.style.paddingBottom = "";
        el.style.marginTop = "";
        el.style.overflow = "";
      }
    };
  }, [isBeingMerged]);

  // 虚拟滚动卸载保护：卡片滑出视口卸载时，若仍有未落盘正文或标题草稿，立即刷盘防丢字
  useEffect(() => {
    return () => {
      if (saveTimerRef.current) {
        clearTimeout(saveTimerRef.current);
        saveTimerRef.current = null;
      }
      const nextTitle =
        editingTitleRef.current &&
        !titleCommittedRef.current &&
        titleDraftRef.current.trim() !== prevDisplayTitleRef.current
          ? titleDraftRef.current.trim()
          : undefined;

      if (dirtyRef.current || nextTitle !== undefined) {
        dirtyRef.current = false;
        titleCommittedRef.current = true;
        void useMoteStore
          .getState()
          .saveCardContent(noteId, latestBodyRef.current, nextTitle);
      }
    };
  }, [noteId]);

  useEffect(() => {
    if (!timePopoverOpen && !exportMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (
        timePopoverOpen &&
        timePopoverRef.current &&
        !timePopoverRef.current.contains(e.target as Node)
      ) {
        setTimePopoverOpen(false);
      }
      if (
        exportMenuOpen &&
        exportMenuRef.current &&
        !exportMenuRef.current.contains(e.target as Node)
      ) {
        setExportMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [timePopoverOpen, exportMenuOpen]);

  const handleDraftChange = (nextBody: string) => {
    setDraft(nextBody);
    latestBodyRef.current = nextBody;
    dirtyRef.current = true;
    if (saveTimerRef.current) clearTimeout(saveTimerRef.current);
    saveTimerRef.current = setTimeout(() => {
      dirtyRef.current = false;
      void useMoteStore.getState().saveCardContent(noteId, latestBodyRef.current);
    }, 450);
  };

  const handleVisibleBodyChange = (nextSlice: string) => {
    const curParsed = parseNoteSections(latestBodyRef.current);
    if (curParsed.hasBoth) {
      const merged =
        activeSectionRef.current === "generated"
          ? composeNoteBody(curParsed.handNotes, nextSlice)
          : composeNoteBody(nextSlice, curParsed.generatedDoc);
      handleDraftChange(merged);
      return;
    }
    if (curParsed.hasGenerated) {
      handleDraftChange(composeNoteBody(curParsed.handNotes, nextSlice));
      return;
    }
    handleDraftChange(nextSlice);
  };

  const runExportDocx = async (scope: DocxExportScope) => {
    setExportMenuOpen(false);
    const store = useMoteStore.getState();
    const fullBody = latestBodyRef.current;
    const exportTitle = (
      editingTitleRef.current
        ? titleDraftRef.current
        : titleDraftRef.current || card.note.title || ""
    ).trim();
    const { exportBody, resolvedScope } = buildExportDocxBody(
      fullBody,
      scope,
      t("card.exportDocxHeadingNotes"),
    );
    if (!exportTitle && !exportBody.trim()) {
      store.showNotice(t("ctx.exportDocxEmpty"));
      return;
    }
    try {
      await flushPendingSave();
      const res = await moteApi.exportNoteToDocx({
        noteId,
        title: exportTitle,
        body: exportBody,
        revealInFinder: true,
        exportScope: resolvedScope,
      });
      if (res.saved) {
        store.showNotice(
          t("ctx.exportedDocx", { name: res.file_name || "document.docx" }),
        );
      }
    } catch (err) {
      store.showNotice(t("ctx.exportDocxFailed", { err: String(err) }));
    }
  };

  const hasSelectionInsidePreview = () => {
    const sel = window.getSelection();
    if (!sel || sel.toString().length === 0) return false;
    const container = previewRef.current;
    if (!container) return false;
    return Boolean(
      (sel.anchorNode && container.contains(sel.anchorNode)) ||
        (sel.focusNode && container.contains(sel.focusNode)),
    );
  };

  const enterDirectEdit = (e: React.MouseEvent<HTMLDivElement>) => {
    if (isMergeCandidate) return;
    if (isTrash) {
      void useMoteStore.getState().openFocusModal(noteId);
      return;
    }
    // 仅当用户在当前卡片预览区内拖选复制文字时才不打断选区
    if (hasSelectionInsidePreview()) return;

    const container = previewRef.current;
    const rect = container?.getBoundingClientRect();
    preservedMinHeightRef.current = rect && rect.height > 0 ? Math.max(24, rect.height) : 24;
    pendingCursorRef.current = resolvePlainTextCaretOffset(
      container,
      latestBodyRef.current,
      e.clientX,
      e.clientY,
    );
    useMoteStore.getState().setEditingCardId(noteId);
  };

  const enterRichCardEdit = (e: React.MouseEvent<HTMLDivElement>) => {
    if (isMergeCandidate) return;
    if (isTrash) {
      void useMoteStore.getState().openFocusModal(noteId);
      return;
    }
    // 仅当用户在当前卡片预览区内拖选复制文字时才不打断选区
    if (hasSelectionInsidePreview()) return;

    const rect = previewRef.current?.getBoundingClientRect();
    if (rect && rect.height > 0) {
      preservedMinHeightRef.current = Math.min(rect.height, 420);
      const ratioY = (e.clientY - rect.top) / rect.height;
      pendingCursorRef.current = estimateCursorOffset(visibleBody, ratioY);
    } else {
      preservedMinHeightRef.current = 48;
      pendingCursorRef.current = visibleBody.length;
    }
    useMoteStore.getState().setEditingCardId(noteId);
  };

  const handleTextareaBlur = (e: React.FocusEvent<HTMLTextAreaElement>) => {
    setFocused(false);
    void flushPendingSave().then(() => {
      if (!isTrash) {
        void moteApi.closeNoteHistorySession(noteId);
      }
    });
    preservedMinHeightRef.current = 0;

    // 焦点移向本卡片的标题输入框时，交给标题编辑态管理，不闪烁
    const nextTarget = e.relatedTarget as Node | null;
    if (nextTarget && titleInputRef.current && nextTarget === titleInputRef.current) {
      return;
    }
    // 用户正在按下另一张卡片的预览区：等待 mouseup/click 完成后由目标卡接管或兜底关闭，
    // 避免此处同步卸载 textarea 导致长卡折叠把下方目标卡片顶跑
    if (pendingSwitchTargetCardId && pendingSwitchTargetCardId !== noteId) {
      return;
    }
    if (useMoteStore.getState().editingCardId === noteId) {
      useMoteStore.getState().setEditingCardId(null);
    }
  };

  const handlePasteImage = async (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const items = e.clipboardData?.items;
    if (!items) return;
    for (const item of Array.from(items)) {
      if (item.kind === "file" && item.type.startsWith("image/")) {
        const file = item.getAsFile();
        if (!file) continue;
        e.preventDefault();
        const fallbackPos = textareaRef.current?.selectionStart ?? null;
        try {
          const base64Data = await fileToBase64(file);
          const filename = file.name || `paste-${Date.now()}.png`;
          const saved = await moteApi.saveAttachment({ noteId, filename, base64Data });
          const snippet = `\n![${filename.replace(/\.[^.]+$/, "")}](${saved.relative_path})\n`;
          // 异步写附件完成后，基于最新的 latestBodyRef 重新解析当前可见分区，杜绝异步期间输入丢失
          const curParsed = parseNoteSections(latestBodyRef.current);
          const latestVisible = curParsed.hasBoth
            ? activeSectionRef.current === "generated"
              ? curParsed.generatedDoc
              : curParsed.handNotes
            : curParsed.hasGenerated
              ? curParsed.generatedDoc
              : latestBodyRef.current;
          const el = textareaRef.current;
          const rawPos = el ? el.selectionStart : (fallbackPos ?? latestVisible.length);
          const pos = Math.max(0, Math.min(latestVisible.length, rawPos));
          const nextSlice =
            latestVisible.slice(0, pos) + snippet + latestVisible.slice(pos);
          handleVisibleBodyChange(nextSlice);
        } catch {
          useMoteStore.getState().showNotice(t("card.pasteImageFailed"));
        }
        return;
      }
    }
  };

  const handleToggleTaskInPreview = useCallback(
    (lineIndex: number, nextChecked: boolean) => {
      if (saveTimerRef.current) {
        clearTimeout(saveTimerRef.current);
        saveTimerRef.current = null;
      }
      dirtyRef.current = false;
      const curParsed = parseNoteSections(latestBodyRef.current);
      const targetText = curParsed.hasBoth
        ? activeSection === "generated"
          ? curParsed.generatedDoc
          : curParsed.handNotes
        : curParsed.hasGenerated
          ? curParsed.generatedDoc
          : latestBodyRef.current;
      const normalized = targetText.replace(/\r\n/g, "\n");
      const lines = normalized.split("\n");
      if (lineIndex < 0 || lineIndex >= lines.length) return;
      lines[lineIndex] = lines[lineIndex].replace(
        /^(\s*[-*+]\s+)\[([ xX])\]/,
        `$1[${nextChecked ? "x" : " "}]`,
      );
      const nextSlice = lines.join("\n");
      const nextBody = curParsed.hasBoth
        ? activeSection === "generated"
          ? composeNoteBody(curParsed.handNotes, nextSlice)
          : composeNoteBody(nextSlice, curParsed.generatedDoc)
        : curParsed.hasGenerated
          ? composeNoteBody(curParsed.handNotes, nextSlice)
          : nextSlice;
      latestBodyRef.current = nextBody;
      setDraft(nextBody);
      void useMoteStore.getState().saveCardContent(noteId, nextBody);
    },
    [noteId, activeSection],
  );

  const rawTitle = (card.note.title ?? "").trim();
  const hasDisplayTitle =
    rawTitle.length > 0 && rawTitle !== "无标题笔记" && rawTitle !== "无标题";
  const isVoiceCard = isRecordingThis || hasAudio || isGeneratingSummary;
  const showTitleRow =
    !compact &&
    (editingTitle ||
      isVoiceCard ||
      shouldShowCardTitle(card, !isPlainShortCard && !showTextarea));

  editingTitleRef.current = editingTitle;
  titleDraftRef.current = titleDraft;
  prevDisplayTitleRef.current = hasDisplayTitle ? rawTitle : "";

  const startEditTitle = (e: React.MouseEvent) => {
    if (isTrash || isMergeCandidate) return;
    e.stopPropagation();
    titleCommittedRef.current = false;
    setTitleDraft(hasDisplayTitle ? rawTitle : "");
    setEditingTitle(true);
  };

  const commitTitleEdit = (): Promise<void> => {
    if (titleCommittedRef.current) return Promise.resolve();
    titleCommittedRef.current = true;
    setEditingTitle(false);
    if (
      useMoteStore.getState().editingCardId === noteId &&
      document.activeElement !== textareaRef.current
    ) {
      useMoteStore.getState().setEditingCardId(null);
    }

    const nextTitle = titleDraft.trim();
    const prevDisplay = hasDisplayTitle ? rawTitle : "";
    if (card.note.title_source === "user" && nextTitle === prevDisplay) {
      return Promise.resolve();
    }
    if (card.note.title_source === "auto" && (nextTitle === prevDisplay || nextTitle === "")) {
      return Promise.resolve();
    }

    if (saveTimerRef.current) {
      clearTimeout(saveTimerRef.current);
      saveTimerRef.current = null;
    }
    dirtyRef.current = false;
    return useMoteStore
      .getState()
      .saveCardContent(noteId, latestBodyRef.current, nextTitle);
  };

  const cancelTitleEdit = () => {
    titleCommittedRef.current = true;
    setTitleDraft(hasDisplayTitle ? rawTitle : "");
    setEditingTitle(false);
    if (
      useMoteStore.getState().editingCardId === noteId &&
      document.activeElement !== textareaRef.current
    ) {
      useMoteStore.getState().setEditingCardId(null);
    }
  };

  const handleSplitQuick = async () => {
    const store = useMoteStore.getState();
    if (isRecordingThis) {
      store.showNotice(t("card.splitWhileRecording"));
      return;
    }
    const result = splitCardBody(latestBodyRef.current);
    if (!result.ok) {
      store.showNotice(result.reason);
      return;
    }
    await flushPendingSave();
    store.setEditingCardId(null);
    await store.splitCard(noteId, result.first, result.second);
  };

  const handleCardContextMenu = (e: React.MouseEvent<HTMLElement>) => {
    // 编辑输入态或用户拖蓝选中文字时放行系统原生菜单（复制/粘贴/查询/翻译等）
    if (shouldAllowNativeContextMenu(e.target)) return;

    const store = useMoteStore.getState();

    if (isTrash) {
      openContextMenu(e, [
        {
          type: "item",
          id: "restore",
          label: t("ctx.restoreNote"),
          icon: <RotateCcw className="h-3.5 w-3.5" />,
          onSelect: () => store.restoreNoteById(noteId),
        },
        { type: "separator", id: "sep-trash" },
        {
          type: "item",
          id: "purge",
          label: t("card.purge"),
          confirmLabel: t("ctx.confirmPurge"),
          danger: true,
          icon: <Trash2 className="h-3.5 w-3.5" />,
          onSelect: () => store.purgeNoteById(noteId),
        },
      ]);
      return;
    }

    const canSplit = !isRecordingThis && splitCardBody(latestBodyRef.current).ok;

    const handleCopyFull = async () => {
      const body = latestBodyRef.current;
      const customTitle =
        card.note.title_source !== "auto" ? (card.note.title ?? "").trim() : "";
      const firstLine = body.trimStart().split("\n")[0]?.replace(/^#{1,3}\s+/, "").trim() ?? "";
      const textToCopy =
        customTitle && firstLine !== customTitle ? `# ${customTitle}\n\n${body}` : body;
      try {
        await navigator.clipboard.writeText(textToCopy);
        store.showNotice(t("ctx.copiedMarkdown"));
      } catch {
        store.showNotice(t("ctx.copyFailed"));
      }
    };

    const curSections = parseNoteSections(latestBodyRef.current);

    const handleRevealInFinder = async () => {
      try {
        await flushPendingSave();
        await moteApi.revealNoteInFinder(noteId, false);
      } catch (err) {
        store.showNotice(t("ctx.revealFailed", { err: String(err) }));
      }
    };

    const exportEntries: ContextMenuEntry[] = curSections.hasBoth
      ? [
          {
            type: "item",
            id: "export-docx-generated",
            label: t("ctx.exportDocxGenerated"),
            icon: <Sparkles className="h-3.5 w-3.5" />,
            onSelect: () => runExportDocx("generated"),
          },
          {
            type: "item",
            id: "export-docx-notes",
            label: t("ctx.exportDocxNotes"),
            icon: <NotebookPen className="h-3.5 w-3.5" />,
            onSelect: () => runExportDocx("notes"),
          },
          {
            type: "item",
            id: "export-docx-all",
            label: t("ctx.exportDocxAll"),
            icon: <FileDown className="h-3.5 w-3.5" />,
            onSelect: () => runExportDocx("all"),
          },
        ]
      : [
          {
            type: "item",
            id: "export-docx",
            label: t("ctx.exportDocx"),
            icon: <FileDown className="h-3.5 w-3.5" />,
            onSelect: () =>
              runExportDocx(curSections.hasGeneratedContent ? "generated" : "notes"),
          },
        ];

    const entries: ContextMenuEntry[] = [
      {
        type: "item",
        id: "focus",
        label: curSections.hasBoth ? t("card.compareSideBySide") : t("ctx.focusEdit"),
        icon: curSections.hasBoth ? (
          <Columns2 className="h-3.5 w-3.5" />
        ) : (
          <Maximize2 className="h-3.5 w-3.5" />
        ),
        onSelect: async () => {
          await flushPendingSave();
          return store.openFocusModal(noteId);
        },
      },
      {
        type: "item",
        id: "copy-full",
        label: t("ctx.copyFull"),
        icon: <Copy className="h-3.5 w-3.5" />,
        onSelect: handleCopyFull,
      },
      {
        type: "item",
        id: "history",
        label: t("ctx.viewHistory"),
        icon: <History className="h-3.5 w-3.5" />,
        onSelect: () => {
          void flushPendingSave().then(() => {
            store.openHistoryDrawer(noteId);
          });
        },
      },
      ...exportEntries,
      {
        type: "item",
        id: "record",
        label: isRecordingThis ? t("ctx.stopRecording") : t("ctx.startRecording"),
        disabled: hasOtherRecording,
        icon: <Mic className="h-3.5 w-3.5" />,
        onSelect: async () => {
          await flushPendingSave();
          if (isRecordingThis) {
            return store.stopRecording();
          }
          return store.startRecordingForNote(noteId);
        },
      },
      {
        type: "item",
        id: "import-audio",
        label: t("ctx.importAudio"),
        disabled: isRecordingThis,
        icon: <FileAudio className="h-3.5 w-3.5" />,
        onSelect: async () => {
          await flushPendingSave();
          return store.importAudioFileForNote(noteId);
        },
      },
      { type: "separator", id: "sep-1" },
      {
        type: "item",
        id: "edit-topics",
        label: t("ctx.editStreams"),
        icon: <Hash className="h-3.5 w-3.5" />,
        onSelect: async () => {
          await flushPendingSave();
          setTopicPickerOpen(true);
        },
      },
      {
        type: "item",
        id: "ai-organize",
        label: organizing ? t("card.aiOrganizing") : t("ctx.aiOrganize"),
        disabled: organizing,
        icon: <Sparkles className="h-3.5 w-3.5" />,
        onSelect: () => handleAiOrganize(),
      },
      {
        type: "item",
        id: "merge",
        label: t("ctx.mergeCard"),
        icon: <GitMerge className="h-3.5 w-3.5" />,
        onSelect: async () => {
          await flushPendingSave();
          store.startMergeFrom(noteId);
        },
      },
      ...(canSplit
        ? [
            {
              type: "item" as const,
              id: "split",
              label: t("ctx.splitCard"),
              icon: <Scissors className="h-3.5 w-3.5" />,
              onSelect: () => handleSplitQuick(),
            },
          ]
        : []),
      {
        type: "item",
        id: "reveal",
        label: t("ctx.revealInFinder"),
        icon: <FolderOpen className="h-3.5 w-3.5" />,
        onSelect: handleRevealInFinder,
      },
      { type: "separator", id: "sep-2" },
      {
        type: "item",
        id: "trash",
        label: t("card.trashTooltip"),
        danger: true,
        disabled: isRecordingThis,
        icon: <Trash2 className="h-3.5 w-3.5" />,
        onSelect: () => store.trashNoteById(noteId),
      },
    ];

    openContextMenu(e, entries);
  };

  const patina = isTrash ? 2 : Math.min(3, Math.max(0, card.patina_level));
  const collapsed = long && !expanded && !storeEditing && density !== "compact";
  const editedFlag = useMemo(
    () => wasEditedAfterCreate(card.note.created_at, card.note.updated_at),
    [card.note.created_at, card.note.updated_at],
  );

  return (
    <article
      ref={cardRef}
      id={`stream-card-${noteId}`}
      onContextMenu={handleCardContextMenu}
      onClickCapture={(e) => {
        if (isTrash && trashSelectMode) {
          e.preventDefault();
          e.stopPropagation();
          useMoteStore.getState().toggleTrashSelection(noteId, e.shiftKey);
        }
      }}
      onClick={() => {
        if (isMergeCandidate) {
          const src = useMoteStore.getState().mergeSourceId;
          if (src) void useMoteStore.getState().mergeCards(noteId, src);
        }
      }}
      onMouseDown={(e) => {
        if (e.button !== 0 || !storeEditing) return;
        const target = e.target as HTMLElement | null;
        if (
          target &&
          !target.closest("textarea, input, button, a, h3, [role='button']")
        ) {
          // 编辑正文时点到本卡片的空白内边距，保持 textarea 焦点不丢失
          e.preventDefault();
          textareaRef.current?.focus({ preventScroll: true });
        }
      }}
      className={`mote-waterfall-card group relative px-5 hover:z-20 ${
        timePopoverOpen || summaryPopoverOpen || exportMenuOpen ? "z-30" : "z-0"
      } ${isBeingMerged ? "pointer-events-none opacity-0" : ""} ${
        compact ? "py-2.5" : "py-4"
      } mote-card-patina-${patina} ${isEditing ? "mote-card-editing" : ""} ${
        isTrash && trashSelectMode ? "cursor-pointer select-none" : ""
      } ${
        isTrashSelected ? "ring-1.5 ring-[var(--mote-accent)]" : ""
      } ${
        isMergeSource ? "ring-1.5 ring-[var(--mote-accent)]" : ""
      } ${
        isMergeCandidate
          ? "cursor-pointer ring-1 ring-dashed ring-[var(--mote-accent)]/60 hover:ring-[var(--mote-accent)]"
          : ""
      } ${highlighted ? "mote-card-pulse" : ""} ${newlyCreated ? "anim-card-drop" : ""}`}
    >
      {isMergeCandidate && (
        <div className="mb-2 flex items-center gap-1 text-[11px] font-medium text-[var(--mote-accent)]">
          <GitMerge className="h-3 w-3" />
          <span>{t("card.mergeTargetHint")}</span>
        </div>
      )}

      {/* 卡片顶部眉注（点击时间可弹出完整创建时间与最后修改时间） */}
      {!compact && (
        <div className="mb-2 flex h-6 items-center justify-between gap-2 select-none">
          <div
            ref={timePopoverRef}
            className="relative flex items-center gap-2 text-[11.5px] text-[var(--mote-text-muted)]"
          >
            {isTrash && (
              <button
                type="button"
                aria-label={t("trash.toggleSelectCard")}
                aria-pressed={isTrashSelected}
                onMouseDown={(e) => e.preventDefault()}
                onClick={(e) => {
                  e.stopPropagation();
                  useMoteStore.getState().toggleTrashSelection(noteId, e.shiftKey);
                }}
                className={`flex h-4 w-4 shrink-0 items-center justify-center rounded-full border transition-all ${
                  isTrashSelected
                    ? "border-[var(--mote-accent)] bg-[var(--mote-accent)] text-white opacity-100"
                    : trashSelectMode
                      ? "border-[var(--mote-border-strong)] bg-transparent opacity-100 hover:border-[var(--mote-accent)]"
                      : "border-[var(--mote-border-strong)] bg-transparent opacity-0 group-hover:opacity-100 hover:border-[var(--mote-accent)]"
                }`}
              >
                {isTrashSelected && <Check className="h-2.5 w-2.5" strokeWidth={2.8} />}
              </button>
            )}

            <button
              type="button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={(e) => {
                e.stopPropagation();
                setTimePopoverOpen((o) => !o);
              }}
              title={t("card.viewTimestamps")}
              className="flex items-center gap-1.5 rounded px-1 py-0.5 tabular-nums transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text-secondary)]"
            >
              <span>{formatTimeHM(card.note.updated_at)}</span>
              {editedFlag && <span className="h-1 w-1 rounded-full bg-[var(--mote-accent)]/60" />}
            </button>

            {!isTrash && patina >= 3 && !isEditing && (
              <span
                title={t("card.staleHint")}
                className="h-1.5 w-1.5 rounded-full bg-[var(--mote-text-muted)]/45"
              />
            )}

            {timePopoverOpen && (
              <div
                onClick={(e) => e.stopPropagation()}
                className="anim-qc-enter absolute left-0 top-6 z-30 w-52 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] px-3 py-2 text-[11.5px] shadow-[var(--mote-shadow-float)]"
              >
                <div className="flex items-center justify-between py-0.5">
                  <span className="text-[var(--mote-text-muted)]">{t("card.created")}</span>
                  <span className="tabular-nums text-[var(--mote-text)]">
                    {formatFullDateTime(card.note.created_at)}
                  </span>
                </div>
                <div className="flex items-center justify-between py-0.5">
                  <span className="text-[var(--mote-text-muted)]">{t("card.updated")}</span>
                  <span className="tabular-nums text-[var(--mote-text-secondary)]">
                    {formatFullDateTime(card.note.updated_at)}
                  </span>
                </div>
              </div>
            )}
          </div>

          <div
            className={`flex items-center gap-0.5 transition-opacity duration-150 ${
              isEditing || isTrash || isRecordingThis
                ? "opacity-100"
                : "opacity-0 group-hover:opacity-100 focus-within:opacity-100"
            }`}
          >
            {isTrash ? (
              !trashSelectMode && (
                <>
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      void useMoteStore.getState().restoreNoteById(noteId);
                    }}
                    className="flex items-center gap-1 rounded-md px-2 py-0.5 text-[11.5px] text-[var(--mote-accent)] hover:bg-[var(--mote-accent-soft)]"
                  >
                    <RotateCcw className="h-3 w-3" />
                    <span>{t("common.restore")}</span>
                  </button>
                  {confirmPurge ? (
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        void useMoteStore.getState().purgeNoteById(noteId);
                      }}
                      className="rounded-md bg-[var(--mote-danger)] px-2 py-0.5 text-[11px] text-white"
                    >
                      {t("card.confirmPurge")}
                    </button>
                  ) : (
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        setConfirmPurge(true);
                      }}
                      className="rounded-md px-2 py-0.5 text-[11.5px] text-[var(--mote-danger)] hover:bg-[var(--mote-danger-soft)]"
                    >
                      {t("card.purge")}
                    </button>
                  )}
                </>
              )
            ) : (
              <>
                <button
                  type="button"
                  title={
                    isRecordingThis
                      ? t("card.recordingThisTooltip")
                      : hasOtherRecording
                        ? t("card.recordingOtherTooltip")
                        : t("card.startRecordingTooltip")
                  }
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={(e) => {
                    e.stopPropagation();
                    void (async () => {
                      await flushPendingSave();
                      if (isRecordingThis) {
                        await useMoteStore.getState().stopRecording();
                      } else {
                        await useMoteStore.getState().startRecordingForNote(noteId);
                      }
                    })();
                  }}
                  className={`flex h-6 w-6 items-center justify-center rounded-md transition-colors ${
                    isRecordingThis
                      ? "bg-[var(--mote-danger-soft)] text-[var(--mote-danger)]"
                      : "text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)]"
                  }`}
                >
                  <Mic className={`h-3.5 w-3.5 ${isRecordingThis ? "anim-breathe" : ""}`} />
                </button>

                <button
                  type="button"
                  title={t("card.focusTooltip")}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={(e) => {
                    e.stopPropagation();
                    void flushPendingSave().then(() =>
                      useMoteStore.getState().openFocusModal(noteId),
                    );
                  }}
                  className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  <Maximize2 className="h-3.5 w-3.5" />
                </button>

                <div
                  className="relative"
                  onMouseEnter={() => setSummaryPopoverOpen(true)}
                  onMouseLeave={() => setSummaryPopoverOpen(false)}
                >
                  <button
                    type="button"
                    aria-label={t("card.aiOrganizeAria")}
                    disabled={organizing}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={(e) => {
                      e.stopPropagation();
                      void handleAiOrganize();
                    }}
                    className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)] disabled:opacity-40"
                  >
                    <Sparkles
                      className={`h-3.5 w-3.5 ${organizing ? "anim-breathe text-[var(--mote-accent)]" : ""}`}
                    />
                  </button>

                  {summaryPopoverOpen && (
                    <div className="anim-qc-enter pointer-events-none absolute right-0 top-7 z-40 w-64 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] px-3 py-2.5 text-left shadow-[var(--mote-shadow-float)]">
                      {organizing ? (
                        <div className="text-[11.5px] text-[var(--mote-accent)]">
                          {t("card.aiOrganizing")}
                        </div>
                      ) : card.note.summary?.trim() ? (
                        <>
                          <div className="mb-1 text-[10.5px] font-medium tracking-wide text-[var(--mote-text-muted)]">
                            {t("card.summaryLabel")}
                          </div>
                          <p className="text-[12px] leading-relaxed text-[var(--mote-text-secondary)]">
                            {card.note.summary.trim()}
                          </p>
                        </>
                      ) : (
                        <div className="text-[11.5px] text-[var(--mote-text-muted)]">
                          {t("card.aiOrganizeHint")}
                        </div>
                      )}
                    </div>
                  )}
                </div>

                <button
                  type="button"
                  title={t("card.mergeTooltip")}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={(e) => {
                    e.stopPropagation();
                    void flushPendingSave().then(() => {
                      useMoteStore.getState().startMergeFrom(noteId);
                    });
                  }}
                  className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  <GitMerge className="h-3.5 w-3.5" />
                </button>

                <button
                  type="button"
                  title={t("card.splitTooltip")}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={(e) => {
                    e.stopPropagation();
                    void handleSplitQuick();
                  }}
                  className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  <Scissors className="h-3.5 w-3.5" />
                </button>

                <div className="relative" ref={exportMenuRef}>
                  <button
                    type="button"
                    title={t("card.exportDocxTooltip")}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={(e) => {
                      e.stopPropagation();
                      if (sections.hasBoth) {
                        setExportMenuOpen((o) => !o);
                      } else {
                        void runExportDocx(
                          sections.hasGeneratedContent ? "generated" : "notes",
                        );
                      }
                    }}
                    className={`flex h-6 w-6 items-center justify-center rounded-md transition-colors ${
                      exportMenuOpen
                        ? "bg-[var(--mote-active)] text-[var(--mote-accent)]"
                        : "text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)]"
                    }`}
                  >
                    <FileDown className="h-3.5 w-3.5" />
                  </button>

                  {exportMenuOpen && sections.hasBoth && (
                    <div
                      onClick={(e) => e.stopPropagation()}
                      onMouseDown={(e) => e.stopPropagation()}
                      className="anim-qc-enter absolute right-0 top-7 z-40 w-48 overflow-hidden rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] p-1 shadow-[var(--mote-shadow-float)]"
                    >
                      <button
                        type="button"
                        onClick={() => void runExportDocx("generated")}
                        className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[11.5px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                      >
                        <Sparkles className="h-3 w-3 shrink-0 text-[var(--mote-accent)]" />
                        <span>{t("ctx.exportDocxGenerated")}</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => void runExportDocx("notes")}
                        className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[11.5px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                      >
                        <NotebookPen className="h-3 w-3 shrink-0 text-[var(--mote-text-secondary)]" />
                        <span>{t("ctx.exportDocxNotes")}</span>
                      </button>
                      <div className="my-1 border-t border-[var(--mote-border)]" />
                      <button
                        type="button"
                        onClick={() => void runExportDocx("all")}
                        className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[11.5px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                      >
                        <FileText className="h-3 w-3 shrink-0" />
                        <span>{t("ctx.exportDocxAll")}</span>
                      </button>
                    </div>
                  )}
                </div>

                <button
                  type="button"
                  aria-disabled={isRecordingThis}
                  title={isRecordingThis ? t("card.trashWhileRecording") : t("card.trashTooltip")}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={(e) => {
                    e.stopPropagation();
                    void useMoteStore.getState().trashNoteById(noteId);
                  }}
                  className={`flex h-6 w-6 items-center justify-center rounded-md ${
                    isRecordingThis
                      ? "cursor-not-allowed text-[var(--mote-text-muted)] opacity-35"
                      : "text-[var(--mote-text-muted)] hover:bg-[var(--mote-danger-soft)] hover:text-[var(--mote-danger)]"
                  }`}
                >
                  <Trash2 className="h-3.5 w-3.5" />
                </button>
              </>
            )}
          </div>
        </div>
      )}

      {/* 卡片标题（支持卡片界面单击直接内联修改；语音/会议纪要卡片始终展示标题栏） */}
      {showTitleRow && (
        <div className="mb-1.5">
          {editingTitle && !isTrash ? (
            <input
              ref={titleInputRef}
              type="text"
              value={titleDraft}
              onClick={(e) => e.stopPropagation()}
              onMouseDown={(e) => e.stopPropagation()}
              onChange={(e) => setTitleDraft(e.target.value)}
              onBlur={commitTitleEdit}
              onKeyDown={(e) => {
                if (isImeComposing(e)) return;
                if (e.key === "Enter") {
                  e.preventDefault();
                  commitTitleEdit();
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  cancelTitleEdit();
                }
              }}
              placeholder={
                isVoiceCard ? t("card.meetingTitlePlaceholder") : t("card.titlePlaceholder")
              }
              className="w-full border-b border-[var(--mote-accent)]/60 bg-transparent pb-0.5 text-[15.5px] font-semibold leading-snug tracking-tight text-[var(--mote-text)] caret-[var(--mote-accent)] outline-none placeholder:font-normal placeholder:text-[var(--mote-text-muted)]/55"
            />
          ) : (
            <h3
              onClick={startEditTitle}
              title={!isTrash && !isMergeCandidate ? t("card.clickToEditTitle") : undefined}
              className={`group/title flex items-center gap-1.5 rounded-md -mx-1 px-1 py-0.5 text-[15.5px] font-semibold leading-snug tracking-tight transition-colors ${
                !isTrash && !isMergeCandidate
                  ? "cursor-text hover:bg-[var(--mote-hover)]/75"
                  : ""
              } ${
                hasDisplayTitle
                  ? "text-[var(--mote-text)]"
                  : "font-normal text-[var(--mote-text-muted)]/60"
              }`}
            >
              <span className="min-w-0 truncate">
                {hasDisplayTitle ? rawTitle : t("card.addMeetingTitle")}
              </span>
              {!isTrash && !isMergeCandidate && (
                <Pencil className="h-3 w-3 shrink-0 text-[var(--mote-text-muted)] opacity-0 transition-opacity group-hover/title:opacity-70" />
              )}
            </h3>
          )}
        </div>
      )}

      {/* 卡片内嵌极简语音条（录制中 / 已有录音 / 正在整理纪要时显示；合并选目标模式下放行点击） */}
      {!compact && isVoiceCard && (
        <div className={isMergeCandidate ? "pointer-events-none" : undefined}>
          <CardVoiceBar
            noteId={noteId}
            hasAudio={hasAudio}
            expectedCount={card.note.recording_count ?? 0}
            variant="card"
            readOnly={isTrash}
          />
        </div>
      )}

      {/* 同时存在「AI 生成文档」与「我的手记」时，提供轻量切换胶囊与直达左右分栏对比入口 */}
      {!compact && sections.hasBoth && (
        <div
          onClick={(e) => e.stopPropagation()}
          onMouseDown={(e) => e.stopPropagation()}
          className="mb-2 flex items-center justify-between gap-2 select-none"
        >
          <div className="inline-flex items-center rounded-lg border border-[var(--mote-border)] bg-[var(--mote-list)]/65 p-0.5 text-[11px]">
            <button
              type="button"
              onClick={() => {
                flushPendingSave();
                setActiveSection("generated");
              }}
              className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 transition-colors ${
                activeSection === "generated"
                  ? "bg-[var(--mote-card-fresh)] font-medium text-[var(--mote-accent)] shadow-xs"
                  : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
              }`}
            >
              <Sparkles className="h-2.5 w-2.5" />
              <span>{t("card.tabGeneratedDoc")}</span>
            </button>
            <button
              type="button"
              onClick={() => {
                flushPendingSave();
                setActiveSection("notes");
              }}
              className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 transition-colors ${
                activeSection === "notes"
                  ? "bg-[var(--mote-card-fresh)] font-medium text-[var(--mote-text)] shadow-xs"
                  : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
              }`}
            >
              <NotebookPen className="h-2.5 w-2.5" />
              <span>{t("card.tabHandNotes")}</span>
            </button>
          </div>

          <button
            type="button"
            title={t("card.compareSideBySideTooltip")}
            onClick={() => {
              void flushPendingSave().then(() =>
                useMoteStore.getState().openFocusModal(noteId),
              );
            }}
            className="inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-accent-soft)] hover:text-[var(--mote-accent)]"
          >
            <Columns2 className="h-3 w-3" />
            <span>{t("card.compareSideBySide")}</span>
          </button>
        </div>
      )}

      {/* 正文区：普通短卡常驻 0ms 原生编辑；富渲染/长卡单击按落点行切入编辑 */}
      <div className="mote-card-body transition-opacity duration-150">
        {showTextarea ? (
          <textarea
            ref={textareaRef}
            value={visibleBody}
            onFocus={() => {
              setFocused(true);
              if (patina > 0) {
                useMoteStore.getState().touchCard(noteId);
              }
            }}
            onBlur={handleTextareaBlur}
            onChange={(e) => handleVisibleBodyChange(e.target.value)}
            onPaste={(e) => void handlePasteImage(e)}
            onKeyDown={(e) => {
              if (isImeComposing(e)) return;
              if (e.key === "Escape" || ((e.metaKey || e.ctrlKey) && e.key === "Enter")) {
                e.preventDefault();
                textareaRef.current?.blur();
              } else if (
                (e.metaKey || e.ctrlKey) &&
                e.shiftKey &&
                e.key.toLowerCase() === "f"
              ) {
                e.preventDefault();
                textareaRef.current?.blur();
                void flushPendingSave().then(() =>
                  useMoteStore.getState().openFocusModal(noteId),
                );
              }
            }}
            className="block w-full resize-none overflow-hidden bg-transparent text-[14.5px] leading-[1.72] text-[var(--mote-text)] caret-[var(--mote-accent)] outline-none"
          />
        ) : compact ? (
          <div
            onMouseDown={(e) => {
              if (e.button === 0 && !isTrash && !isMergeCandidate) {
                markPendingSwitchTarget(noteId);
              }
            }}
            onClick={(e) => {
              e.stopPropagation();
              enterRichCardEdit(e);
            }}
            className="flex cursor-text items-center gap-3 pr-7"
          >
            {isTrash && (
              <button
                type="button"
                aria-label={t("trash.toggleSelectCard")}
                aria-pressed={isTrashSelected}
                onMouseDown={(e) => e.preventDefault()}
                onClick={(e) => {
                  e.stopPropagation();
                  useMoteStore.getState().toggleTrashSelection(noteId, e.shiftKey);
                }}
                className={`flex h-4 w-4 shrink-0 items-center justify-center rounded-full border transition-all ${
                  isTrashSelected
                    ? "border-[var(--mote-accent)] bg-[var(--mote-accent)] text-white opacity-100"
                    : trashSelectMode
                      ? "border-[var(--mote-border-strong)] bg-transparent opacity-100 hover:border-[var(--mote-accent)]"
                      : "border-[var(--mote-border-strong)] bg-transparent opacity-0 group-hover:opacity-100 hover:border-[var(--mote-accent)]"
                }`}
              >
                {isTrashSelected && <Check className="h-2.5 w-2.5" strokeWidth={2.8} />}
              </button>
            )}
            <span className="w-10 shrink-0 text-[11.5px] tabular-nums text-[var(--mote-text-muted)]">
              {formatTimeHM(card.note.created_at)}
            </span>
            <div className="min-w-0 flex-1">
              <SafeMarkdownPreview
                body={card.body}
                vaultPath={vaultPath}
                noteId={noteId}
                compact
                readOnly={isTrash}
              />
            </div>
            {(isRecordingThis || hasAudio) && (
              <span
                title={isRecordingThis ? t("composer.recording") : t("card.hasAudio")}
                className={`flex shrink-0 items-center gap-0.5 rounded-full px-1.5 py-0.5 text-[10px] ${
                  isRecordingThis
                    ? "bg-[var(--mote-danger-soft)] text-[var(--mote-danger)]"
                    : "bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]"
                }`}
              >
                <Mic className={`h-2.5 w-2.5 ${isRecordingThis ? "anim-breathe" : ""}`} />
              </span>
            )}
          </div>
        ) : isPlainShortCard ? (
          <div
            ref={previewRef}
            onMouseDown={(e) => {
              if (e.button === 0 && !isTrash && !isMergeCandidate) {
                markPendingSwitchTarget(noteId);
              }
            }}
            onClick={(e) => {
              e.stopPropagation();
              enterDirectEdit(e);
            }}
            className="block min-h-[24px] w-full cursor-text whitespace-pre-wrap break-words bg-transparent text-[14.5px] leading-[1.72] text-[var(--mote-text)]"
          >
            {draft || "\u00A0"}
          </div>
        ) : (
          <div
            ref={previewRef}
            onMouseDown={(e) => {
              if (e.button === 0 && !isTrash && !isMergeCandidate) {
                markPendingSwitchTarget(noteId);
              }
            }}
            onClick={(e) => {
              e.stopPropagation();
              enterRichCardEdit(e);
            }}
            className={`relative cursor-text ${collapsed ? "max-h-[210px] overflow-hidden" : ""}`}
          >
            <SafeMarkdownPreview
              body={visibleBody}
              vaultPath={vaultPath}
              noteId={noteId}
              readOnly={isTrash}
              onToggleTask={handleToggleTaskInPreview}
            />
            {collapsed && (
              <div
                className={`mote-card-fade-mask-${patina} pointer-events-none absolute inset-x-0 bottom-0 h-14`}
              />
            )}
          </div>
        )}
      </div>

      {/* 长卡折叠/展开与全屏入口（纯图标极简） */}
      {long && !storeEditing && !compact && (
        <div className="mt-1.5 flex items-center gap-1">
          <button
            type="button"
            title={expanded ? t("common.collapse") : t("common.expand")}
            onClick={(e) => {
              e.stopPropagation();
              useMoteStore.getState().toggleCardExpanded(noteId);
            }}
            className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            {expanded ? (
              <ChevronUp className="h-3.5 w-3.5" />
            ) : (
              <ChevronDown className="h-3.5 w-3.5" />
            )}
          </button>
          <button
            type="button"
            title={t("card.focusReadWrite")}
            onClick={(e) => {
              e.stopPropagation();
              void useMoteStore.getState().openFocusModal(noteId);
            }}
            className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-accent-soft)] hover:text-[var(--mote-accent)]"
          >
            <Maximize2 className="h-3.5 w-3.5" />
          </button>
        </div>
      )}

      {/* 卡片底部极轻流归属胶囊（支持 hover 1-click 移出错流 / + 快捷换流） + 纯图标内联关联 */}
      {!compact && (card.note.topics.length > 0 || !isTrash) && (
        <div className="mt-2 flex flex-wrap items-center gap-1.5 text-[11px] text-[var(--mote-text-muted)]">
          {card.note.topics.map((topic) => (
            <span
              key={topic}
              className="group/chip inline-flex items-center rounded-md bg-[var(--mote-hover)] text-[11px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-active)] hover:text-[var(--mote-accent)]"
            >
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  if (!isTrash) {
                    void useMoteStore.getState().setView({ kind: "topic", topic });
                  }
                }}
                className="inline-flex items-center gap-1 py-0.5 pl-1.5 pr-1"
              >
                <span>{topic}</span>
                {card.note.topics_locked && <Lock className="h-2.5 w-2.5 opacity-55" />}
              </button>
              {!isTrash && (
                <button
                  type="button"
                  title={t("card.removeStreamTooltip", { topic })}
                  aria-label={t("card.removeStreamTooltip", { topic })}
                  onClick={(e) => {
                    e.stopPropagation();
                    const remaining = card.note.topics.filter((x) => x !== topic);
                    void handleQuickUpdateTopics(remaining, {
                      lockTopics: remaining.length > 0 ? card.note.topics_locked : false,
                    });
                  }}
                  className="mr-0.5 hidden h-4 w-4 items-center justify-center rounded text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-accent)]/15 hover:text-[var(--mote-accent)] group-hover/chip:flex"
                >
                  <X className="h-2.5 w-2.5" />
                </button>
              )}
            </span>
          ))}

          {!isTrash && (
            <div className="relative" ref={topicPickerRef}>
              <button
                type="button"
                title={t("card.addStreamTooltip")}
                aria-label={t("card.addStreamTooltip")}
                onClick={(e) => {
                  e.stopPropagation();
                  setTopicPickerOpen((o) => !o);
                }}
                className={`inline-flex h-5 items-center gap-0.5 rounded-md border px-1.5 text-[10.5px] transition-opacity ${
                  topicPickerOpen
                    ? "border-[var(--mote-accent)]/45 bg-[var(--mote-accent-soft)] text-[var(--mote-accent)] opacity-100"
                    : "border-transparent text-[var(--mote-text-muted)] opacity-0 hover:border-[var(--mote-border)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] group-hover:opacity-85"
                }`}
              >
                <Plus className="h-3 w-3" />
                {card.note.topics.length === 0 && (
                  <span>{t("card.addStreamShort")}</span>
                )}
              </button>

              {topicPickerOpen && (() => {
                const state = useMoteStore.getState();
                const pinned = state.config?.pinned_streams ?? [];
                const active = state.taxonomy?.active_topics ?? [];
                const archived = state.taxonomy?.archived_topics ?? [];
                const seen = new Set<string>();
                const allNames: string[] = [];
                for (const s of pinned) {
                  if (s && !seen.has(s)) {
                    seen.add(s);
                    allNames.push(s);
                  }
                }
                for (const item of active) {
                  if (item.name && !seen.has(item.name)) {
                    seen.add(item.name);
                    allNames.push(item.name);
                  }
                }
                for (const item of archived) {
                  if (item.name && !seen.has(item.name)) {
                    seen.add(item.name);
                    allNames.push(item.name);
                  }
                }
                const q = topicPickerQuery.trim();
                const qLower = q.toLowerCase();
                const candidates = allNames.filter(
                  (name) =>
                    !card.note.topics.includes(name) &&
                    (!qLower || name.toLowerCase().includes(qLower)),
                );
                const exactExists =
                  Boolean(q) &&
                  (allNames.some((n) => n.toLowerCase() === qLower) ||
                    card.note.topics.some((n) => n.toLowerCase() === qLower));

                return (
                  <div
                    onClick={(e) => e.stopPropagation()}
                    className="anim-qc-enter absolute bottom-6 left-0 z-40 w-52 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] p-1.5 shadow-[var(--mote-shadow-float)]"
                  >
                    <input
                      ref={topicPickerInputRef}
                      type="text"
                      value={topicPickerQuery}
                      onChange={(e) => setTopicPickerQuery(e.target.value)}
                      onKeyDown={(e) => {
                        if (isImeComposing(e)) return;
                        if (e.key === "Enter") {
                          e.preventDefault();
                          const pick = candidates[0] ?? (q && !exactExists ? q : null);
                          if (pick) {
                            setTopicPickerOpen(false);
                            void handleQuickUpdateTopics([pick]);
                          }
                        }
                      }}
                      placeholder={t("card.streamPickerPlaceholder")}
                      className="mb-1.5 h-7 w-full rounded-lg border border-[var(--mote-border)] bg-[var(--mote-paper)] px-2 text-[11.5px] text-[var(--mote-text)] outline-none placeholder:text-[var(--mote-text-muted)] focus:border-[var(--mote-accent)]"
                    />
                    <div className="mote-scroll max-h-44 space-y-0.5 overflow-y-auto">
                      {candidates.slice(0, 20).map((name) => (
                        <button
                          key={name}
                          type="button"
                          onClick={() => {
                            setTopicPickerOpen(false);
                            void handleQuickUpdateTopics([name]);
                          }}
                          className="flex w-full items-center gap-1.5 rounded-lg px-2 py-1.5 text-left text-[11.5px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                        >
                          <Hash className="h-3 w-3 shrink-0 text-[var(--mote-text-muted)]" />
                          <span className="truncate">{name}</span>
                        </button>
                      ))}
                      {q && !exactExists && (
                        <button
                          type="button"
                          onClick={() => {
                            setTopicPickerOpen(false);
                            void handleQuickUpdateTopics([q]);
                          }}
                          className="flex w-full items-center gap-1.5 rounded-lg px-2 py-1.5 text-left text-[11.5px] font-medium text-[var(--mote-accent)] transition-colors hover:bg-[var(--mote-accent-soft)]"
                        >
                          <Plus className="h-3 w-3 shrink-0" />
                          <span className="truncate">
                            {t("card.createAndAddStream", { name: q })}
                          </span>
                        </button>
                      )}
                      {candidates.length === 0 && (!q || exactExists) && (
                        <p className="px-2 py-2 text-center text-[11px] text-[var(--mote-text-muted)]">
                          {t("card.streamPickerEmpty")}
                        </p>
                      )}
                    </div>
                  </div>
                );
              })()}
            </div>
          )}

          {!isTrash && (
            <button
              type="button"
              title={t("card.relatedCards")}
              onClick={(e) => {
                e.stopPropagation();
                void useMoteStore.getState().toggleCardRelated(noteId);
              }}
              className={`ml-auto flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] transition-opacity ${
                relatedOpen
                  ? "bg-[var(--mote-accent-soft)] text-[var(--mote-accent)] opacity-100"
                  : "text-[var(--mote-text-muted)] opacity-0 hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] group-hover:opacity-80"
              }`}
            >
              <Link2 className="h-3.5 w-3.5" />
              {relatedTotal > 0 && (
                <span className="tabular-nums">
                  {relatedTotal > 99 ? "99+" : relatedTotal}
                </span>
              )}
            </button>
          )}
        </div>
      )}

      {/* 紧凑模式悬浮全屏按钮 */}
      {compact && !isTrash && (
        <button
          type="button"
          title={t("card.focusWriteView")}
          onClick={(e) => {
            e.stopPropagation();
            void useMoteStore.getState().openFocusModal(noteId);
          }}
          className="absolute right-2.5 top-2 hidden h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] group-hover:flex"
        >
          <Maximize2 className="h-3.5 w-3.5" />
        </button>
      )}

      {/* 内联展开的相关旧卡 */}
      {relatedOpen && !compact && !isTrash && (
        <div className="mt-2.5 border-l-2 border-[var(--mote-border-strong)] pl-3">
          {!relatedItems ? (
            <div className="text-[11.5px] text-[var(--mote-text-muted)]">
              {t("card.findingRelated")}
            </div>
          ) : relatedItems.length === 0 ? (
            <div className="text-[11.5px] text-[var(--mote-text-muted)]">
              {t("card.noRelated")}
            </div>
          ) : (
            (() => {
              const hasOverflowPreview = relatedItems.length > RELATED_PREVIEW_COUNT;
              const hiddenPreviewCount = Math.max(
                0,
                relatedItems.length - RELATED_PREVIEW_COUNT,
              );
              const visibleRelated = relatedExpanded
                ? relatedItems
                : relatedItems.slice(0, RELATED_PREVIEW_COUNT);

              return (
                <>
                  <div
                    className={`space-y-1 ${
                      relatedExpanded && hasOverflowPreview
                        ? "mote-scroll max-h-56 overflow-y-auto pr-1"
                        : ""
                    }`}
                  >
                    {visibleRelated.map((rel) => (
                      <button
                        key={rel.note.id}
                        type="button"
                        title={rel.note.title}
                        onClick={(e) => {
                          e.stopPropagation();
                          void useMoteStore.getState().selectNote(rel.note.id, false);
                        }}
                        className="flex w-full items-baseline justify-between gap-2 rounded-md px-1.5 py-1 text-left text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                      >
                        <span className="truncate">
                          <span className="mr-1.5 text-[11px] tabular-nums text-[var(--mote-text-muted)]">
                            {rel.note.created_at.slice(5, 10)}
                          </span>
                          {rel.note.title}
                        </span>
                        <span className="shrink-0 text-[10.5px] tabular-nums text-[var(--mote-text-muted)]">
                          {Math.round(rel.similarity * 100)}%
                        </span>
                      </button>
                    ))}
                    {relatedExpanded && relatedResult?.has_more && (
                      <div className="px-1.5 pt-1 text-[10.5px] text-[var(--mote-text-muted)]">
                        {t("card.relatedTopLimitHint", {
                          shown: relatedItems.length,
                          total: relatedTotal,
                        })}
                      </div>
                    )}
                  </div>

                  {hasOverflowPreview && (
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        setRelatedExpanded((prev) => !prev);
                      }}
                      className="mt-1 inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text-secondary)]"
                    >
                      {relatedExpanded ? (
                        <>
                          <ChevronUp className="h-3 w-3" />
                          <span>{t("card.collapseRelated")}</span>
                        </>
                      ) : (
                        <>
                          <ChevronDown className="h-3 w-3" />
                          <span>
                            {t("card.showMoreRelated", {
                              count: hiddenPreviewCount,
                            })}
                          </span>
                        </>
                      )}
                    </button>
                  )}
                </>
              );
            })()
          )}
        </div>
      )}
    </article>
  );
});
