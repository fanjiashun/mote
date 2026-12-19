import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  Hash,
  Lock,
  Unlock,
  Plus,
  Sparkles,
  Trash2,
  RotateCcw,
  Scissors,
  FileDown,
  Check,
  X,
  Mic,
  FileAudio,
  NotebookPen,
  FileText,
  Loader2,
  History,
  Eye,
  Pencil,
} from "lucide-react";
import { MoteEditor } from "@/components/editor/MoteEditor";
import { SafeMarkdownPreview } from "@/components/stream/SafeMarkdownPreview";
import { CardVoiceBar } from "@/components/voice/CardVoiceBar";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import { splitCardBody } from "@/lib/cardSplit";
import {
  buildExportDocxBody,
  composeNoteBody,
  parseNoteSections,
  type DocxExportScope,
} from "@/lib/noteSections";
import { moteApi } from "@/lib/moteApi";
import type { RevisionSource } from "@/types/mote";

type FocusLayoutMode = "split" | "notes" | "generated";
type FocusViewMode = "preview" | "edit";

function toggleMarkdownTaskLine(text: string, lineIndex: number, nextChecked: boolean): string {
  const lines = text.split("\n");
  if (lineIndex < 0 || lineIndex >= lines.length) return text;
  lines[lineIndex] = lines[lineIndex].replace(
    /^(\s*[-*+]\s+)\[([ xX])\]/,
    `$1[${nextChecked ? "x" : " "}]`,
  );
  return lines.join("\n");
}

interface PendingFocusDraft {
  sessionKey: string;
  noteId: string | null;
  draftSessionId: string | null;
  body: string;
  title: string | null;
  topics: string[];
  topicsLocked: boolean;
  dirty: boolean;
  isTrash: boolean;
}

function hasMeaningfulDraftContent(body: string, title: string | null): boolean {
  return Boolean(body.trim() || (title ?? "").trim());
}

const isMacPlatform =
  typeof navigator !== "undefined" &&
  /Mac|iPod|iPhone|iPad/i.test(navigator.platform || navigator.userAgent);

/**
 * 隔离 30~60Hz 流式摘要 delta 订阅的独立右侧预览子组件，避免整棵 FocusEditorModal 全树重渲染。
 */
const FocusSummaryStreamPreview = React.memo(function FocusSummaryStreamPreview({
  vaultPath,
}: {
  vaultPath: string;
}) {
  const { t } = useI18n();
  const preview = useMoteStore((s) => s.generatingSummary?.preview ?? "");
  return (
    <div className="min-h-[52vh]">
      <div className="mb-3 flex items-center gap-2 rounded-lg bg-[var(--mote-accent-soft)]/50 px-3 py-2 text-[12px] text-[var(--mote-accent)]">
        <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin" />
        <span>{t("focus.streamingRightHint")}</span>
      </div>
      {preview ? (
        <SafeMarkdownPreview body={preview} vaultPath={vaultPath} readOnly skipCache />
      ) : (
        <div className="py-6 text-[13px] text-[var(--mote-text-muted)]">
          {t("voice.generatingSummaryPlaceholder")}
        </div>
      )}
    </div>
  );
});

/**
 * 全屏沉浸式撰写视图（支持「我的手记」与「AI 生成文档」无损隔离与左右分栏对比）：
 * - 未生成文档时：纯纸张 760px 居中大画布，零视觉负担
 * - 同时拥有手记与 AI 生成文档（或正在流式生成）时：自动展开左右分栏对比编辑，互不覆盖
 * - 支持独立导出「我的手记 / AI 生成文档 / 完整合并版」为 Word（.docx）
 * - 支持独立删除「我的手记」或「AI 生成文档」（均带二次确认，且始终保留原始录音与另一侧内容）
 */
export function FocusEditorModal() {
  const { t } = useI18n();
  const note = useMoteStore((s) => s.focusModalNote);
  const draftSession = useMoteStore((s) => s.focusModalDraft);
  const focusModalSessionKey = useMoteStore((s) => s.focusModalSessionKey);
  const view = useMoteStore((s) => s.view);
  const vaultPath = useMoteStore((s) => s.vaultPath);
  const taxonomy = useMoteStore((s) => s.taxonomy);
  const organizingNoteId = useMoteStore((s) => s.organizingNoteId);
  const activeRecording = useMoteStore((s) => s.activeRecording);
  const isGeneratingForCurrent = useMoteStore((s) =>
    Boolean(s.focusModalNote?.meta.id && s.generatingSummary?.noteId === s.focusModalNote.meta.id),
  );
  const focusBodySyncEvent = useMoteStore((s) => s.focusBodySyncEvent);
  const registerActiveEditorFlush = useMoteStore((s) => s.registerActiveEditorFlush);
  const startRecordingForNote = useMoteStore((s) => s.startRecordingForNote);
  const stopRecording = useMoteStore((s) => s.stopRecording);
  const importAudioFileForNote = useMoteStore((s) => s.importAudioFileForNote);
  const importingAudioByNote = useMoteStore((s) => s.importingAudioByNote);

  const createNewNote = useMoteStore((s) => s.createNewNote);
  const updateFocusDraftMeta = useMoteStore((s) => s.updateFocusDraftMeta);
  const closeFocusModal = useMoteStore((s) => s.closeFocusModal);
  const saveCardContent = useMoteStore((s) => s.saveCardContent);
  const updateCardMeta = useMoteStore((s) => s.updateCardMeta);
  const triggerAiOrganize = useMoteStore((s) => s.triggerAiOrganize);
  const splitCard = useMoteStore((s) => s.splitCard);
  const trashNoteById = useMoteStore((s) => s.trashNoteById);
  const restoreNoteById = useMoteStore((s) => s.restoreNoteById);
  const purgeNoteById = useMoteStore((s) => s.purgeNoteById);
  const openHistoryDrawer = useMoteStore((s) => s.openHistoryDrawer);
  const showNotice = useMoteStore((s) => s.showNotice);

  const [titleDraft, setTitleDraft] = useState("");
  const [handNotes, setHandNotes] = useState("");
  const [generatedDoc, setGeneratedDoc] = useState<string | null>(null);
  const [layoutMode, setLayoutMode] = useState<FocusLayoutMode>("notes");
  const [viewMode, setViewMode] = useState<FocusViewMode>("edit");
  const [localSyncNonce, setLocalSyncNonce] = useState(0);
  const [confirmDeletePane, setConfirmDeletePane] = useState<"notes" | "generated" | null>(
    null,
  );
  const [deletingPane, setDeletingPane] = useState<"notes" | "generated" | null>(null);
  const deletingPaneRef = useRef(false);
  const [exportMenuOpen, setExportMenuOpen] = useState(false);

  const [topicPopoverOpen, setTopicPopoverOpen] = useState(false);
  const [timePopoverOpen, setTimePopoverOpen] = useState(false);
  const [newTopic, setNewTopic] = useState("");
  const [confirmPurge, setConfirmPurge] = useState(false);
  const [savingHint, setSavingHint] = useState<"idle" | "saving" | "saved">("idle");
  const [pickingAudio, setPickingAudio] = useState(false);

  // 严格绑定草稿快照元组与双区实时引用，彻底消灭跨笔记串写与左右栏互相覆盖
  const draftRef = useRef<PendingFocusDraft | null>(null);
  const handNotesRef = useRef<string>("");
  const generatedDocRef = useRef<string | null>(null);
  const lastHandledSyncNonceRef = useRef(0);
  const materializeInFlightRef = useRef<{
    sessionKey: string;
    promise: Promise<string | null>;
  } | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const popoverRef = useRef<HTMLDivElement | null>(null);
  const timePopoverRef = useRef<HTMLDivElement | null>(null);
  const exportMenuRef = useRef<HTMLDivElement | null>(null);

  const isDraft = !note && Boolean(draftSession);
  const sessionKey = focusModalSessionKey ?? note?.meta.id ?? draftSession?.sessionId ?? null;
  const isTrash = !isDraft && (view.kind === "trash" || Boolean(note?.meta.deleted_at));

  const materializeDraftSnapshot = useCallback(
    (
      snapshot: PendingFocusDraft,
      opts?: { allowEmpty?: boolean },
    ): Promise<string | null> => {
      if (snapshot.noteId) {
        return Promise.resolve(snapshot.noteId);
      }
      if (!opts?.allowEmpty && !hasMeaningfulDraftContent(snapshot.body, snapshot.title)) {
        return Promise.resolve(null);
      }
      if (materializeInFlightRef.current?.sessionKey === snapshot.sessionKey) {
        return materializeInFlightRef.current.promise;
      }

      const initialBody = snapshot.body;
      const initialTitle = snapshot.title?.trim() ? snapshot.title : null;
      const topics = snapshot.topics.length > 0 ? snapshot.topics : null;
      const lockTopics = snapshot.topics.length > 0 ? snapshot.topicsLocked : false;
      const fromDraftSessionId = snapshot.draftSessionId ?? undefined;

      snapshot.dirty = false;
      const promise = createNewNote(initialBody, {
        title: initialTitle,
        topics,
        lockTopics,
        openFocus: true,
        fromDraftSessionId,
      })
        .then(async (created) => {
          snapshot.noteId = created.meta.id;
          snapshot.draftSessionId = null;
          // 若创建 IPC 耗时期间用户继续输入，立即追平保存最新草稿
          if (snapshot.dirty && !snapshot.isTrash) {
            snapshot.dirty = false;
            await saveCardContent(created.meta.id, snapshot.body, snapshot.title);
          }
          return created.meta.id;
        })
        .catch((err) => {
          snapshot.dirty = true;
          showNotice(err instanceof Error ? err.message : t("toast.saveConflict"));
          return null;
        })
        .finally(() => {
          if (materializeInFlightRef.current?.promise === promise) {
            materializeInFlightRef.current = null;
          }
        });

      materializeInFlightRef.current = {
        sessionKey: snapshot.sessionKey,
        promise,
      };
      return promise;
    },
    [createNewNote, saveCardContent, showNotice, t],
  );

  const flushDraftSnapshot = useCallback(
    async (snapshot: PendingFocusDraft | null): Promise<string | null> => {
      if (timerRef.current) {
        clearTimeout(timerRef.current);
        timerRef.current = null;
      }
      if (!snapshot || snapshot.isTrash) {
        return snapshot?.noteId ?? null;
      }

      if (!snapshot.noteId) {
        if (materializeInFlightRef.current?.sessionKey === snapshot.sessionKey) {
          const realId = await materializeInFlightRef.current.promise;
          if (realId && snapshot.dirty && !snapshot.isTrash) {
            snapshot.dirty = false;
            await saveCardContent(realId, snapshot.body, snapshot.title);
          }
          return realId;
        }
        if (!snapshot.dirty || !hasMeaningfulDraftContent(snapshot.body, snapshot.title)) {
          snapshot.dirty = false;
          return null;
        }
        return materializeDraftSnapshot(snapshot);
      }

      if (!snapshot.dirty) {
        return snapshot.noteId;
      }
      snapshot.dirty = false;
      await saveCardContent(snapshot.noteId, snapshot.body, snapshot.title);
      return snapshot.noteId;
    },
    [materializeDraftSnapshot, saveCardContent],
  );

  const flushSave = useCallback((): Promise<string | null> => {
    return flushDraftSnapshot(draftRef.current);
  }, [flushDraftSnapshot]);

  const flushSaveRef = useRef(flushSave);
  flushSaveRef.current = flushSave;

  // 注册活跃编辑器刷盘钩子：生成 AI 文档前自动把最新手记落盘
  useEffect(() => {
    const activeId = note?.meta.id;
    if (!activeId) return;
    return registerActiveEditorFlush(activeId, async () => {
      await flushSaveRef.current();
    });
  }, [note?.meta.id, registerActiveEditorFlush]);

  const ensureNoteIdForAsset = useCallback(async (): Promise<string | null> => {
    if (timerRef.current) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    const cur = draftRef.current;
    if (!cur || cur.isTrash) return null;
    if (cur.noteId) return cur.noteId;
    return materializeDraftSnapshot(cur, { allowEmpty: true });
  }, [materializeDraftSnapshot]);

  // 切换会话或关闭弹窗时，先对旧会话同步刷盘并清理未触发定时器，再初始化新会话双区状态
  useEffect(() => {
    if (!sessionKey || (!note && !draftSession)) {
      if (draftRef.current) {
        void flushDraftSnapshot(draftRef.current);
        draftRef.current = null;
      }
      return;
    }

    // 切换会话时校准已消费同步事件序号，避免误消费其他笔记或历史残留同步事件
    lastHandledSyncNonceRef.current =
      useMoteStore.getState().focusBodySyncEvent?.nonce ?? 0;

    if (note) {
      const nextTitle = note.meta.title_source === "user" ? note.meta.title : null;
      const parsed = parseNoteSections(note.body);
      setTitleDraft(nextTitle ?? "");
      handNotesRef.current = parsed.handNotes;
      generatedDocRef.current = parsed.hasGenerated ? parsed.generatedDoc : null;
      setHandNotes(parsed.handNotes);
      setGeneratedDoc(parsed.hasGenerated ? parsed.generatedDoc : null);
      if (parsed.hasGenerated && parsed.hasHandNotes) {
        setLayoutMode("split");
      } else if (parsed.hasGenerated) {
        setLayoutMode("generated");
      } else {
        setLayoutMode("notes");
      }
      // 默认编辑态（仅回收站只读时进入预览态），支持顶栏单键或 ⌘E 随时切到清爽排版预览
      setViewMode(isTrash ? "preview" : "edit");
      draftRef.current = {
        sessionKey,
        noteId: note.meta.id,
        draftSessionId: null,
        body: note.body,
        title: nextTitle,
        topics: note.meta.topics,
        topicsLocked: note.meta.topics_locked,
        dirty: false,
        isTrash,
      };
    } else if (draftSession) {
      setTitleDraft("");
      handNotesRef.current = "";
      generatedDocRef.current = null;
      setHandNotes("");
      setGeneratedDoc(null);
      setLayoutMode("notes");
      setViewMode("edit");
      draftRef.current = {
        sessionKey,
        noteId: null,
        draftSessionId: draftSession.sessionId,
        body: "",
        title: null,
        topics: draftSession.topics,
        topicsLocked: draftSession.topicsLocked,
        dirty: false,
        isTrash: false,
      };
    }

    setConfirmPurge(false);
    setConfirmDeletePane(null);
    setDeletingPane(null);
    deletingPaneRef.current = false;
    setExportMenuOpen(false);
    setTopicPopoverOpen(false);
    setTimePopoverOpen(false);
    setSavingHint("idle");

    return () => {
      const leaving = draftRef.current;
      if (leaving && leaving.sessionKey === sessionKey) {
        void flushDraftSnapshot(leaving).then((flushedId) => {
          const targetId = flushedId ?? leaving.noteId;
          if (targetId && !leaving.isTrash) {
            void moteApi.closeNoteHistorySession(targetId);
          }
        });
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionKey]);

  const flushDraftSnapshotRef = useRef(flushDraftSnapshot);
  flushDraftSnapshotRef.current = flushDraftSnapshot;

  // 组件卸载兜底：清理残留定时器并刷盘
  useEffect(() => {
    return () => {
      if (draftRef.current) {
        void flushDraftSnapshotRef.current(draftRef.current);
        draftRef.current = null;
      }
    };
  }, []);

  // 外部更新标题后，若当前未编辑则同步最新标题
  useEffect(() => {
    if (!note || draftRef.current?.dirty) return;
    const synced = note.meta.title_source === "user" ? note.meta.title : "";
    setTitleDraft(synced);
    if (draftRef.current && draftRef.current.noteId === note.meta.id) {
      draftRef.current.title = note.meta.title_source === "user" ? note.meta.title : null;
    }
  }, [note?.meta.id, note?.meta.title, note?.meta.title_source]);

  // 开始流式生成文档且已有手记时，自动切入左右分栏，左侧手记稳如泰山不被顶跑
  useEffect(() => {
    if (!isGeneratingForCurrent) return;
    if (handNotesRef.current.trim().length > 0) {
      setLayoutMode("split");
    } else {
      setLayoutMode("generated");
    }
  }, [isGeneratingForCurrent]);

  useEffect(() => {
    if (!topicPopoverOpen && !timePopoverOpen && !exportMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (topicPopoverOpen && popoverRef.current && !popoverRef.current.contains(e.target as Node)) {
        setTopicPopoverOpen(false);
      }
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
  }, [topicPopoverOpen, timePopoverOpen, exportMenuOpen]);

  useEffect(() => {
    if (!sessionKey) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      const primaryMod = isMacPlatform
        ? e.metaKey && !e.ctrlKey && !e.altKey
        : e.ctrlKey && !e.metaKey && !e.altKey;
      if (primaryMod && !e.shiftKey && e.key.toLowerCase() === "e" && !isTrash) {
        e.preventDefault();
        setViewMode((m) => (m === "preview" ? "edit" : "preview"));
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        if (exportMenuOpen) {
          setExportMenuOpen(false);
          return;
        }
        if (topicPopoverOpen) {
          setTopicPopoverOpen(false);
          return;
        }
        if (timePopoverOpen) {
          setTimePopoverOpen(false);
          return;
        }
        void flushSave();
        closeFocusModal();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    sessionKey,
    isTrash,
    exportMenuOpen,
    topicPopoverOpen,
    timePopoverOpen,
    flushSave,
    closeFocusModal,
  ]);

  const scheduleSave = useCallback(
    (nextBody: string, nextTitle: string | null) => {
      if (isTrash || !sessionKey) return;
      let cur = draftRef.current;
      if (!cur || cur.sessionKey !== sessionKey) {
        cur = {
          sessionKey,
          noteId: note?.meta.id ?? null,
          draftSessionId: draftSession?.sessionId ?? null,
          body: nextBody,
          title: nextTitle,
          topics: note?.meta.topics ?? draftSession?.topics ?? [],
          topicsLocked: note?.meta.topics_locked ?? draftSession?.topicsLocked ?? false,
          dirty: true,
          isTrash: false,
        };
        draftRef.current = cur;
      } else {
        cur.body = nextBody;
        cur.title = nextTitle;
      }

      const isMaterializing =
        materializeInFlightRef.current?.sessionKey === cur.sessionKey;
      if (!cur.noteId && !isMaterializing && !hasMeaningfulDraftContent(nextBody, nextTitle)) {
        if (timerRef.current) {
          clearTimeout(timerRef.current);
          timerRef.current = null;
        }
        cur.dirty = false;
        setSavingHint("idle");
        return;
      }

      cur.dirty = true;
      setSavingHint("saving");
      if (timerRef.current) clearTimeout(timerRef.current);
      const targetSessionKey = cur.sessionKey;
      timerRef.current = setTimeout(() => {
        timerRef.current = null;
        const snap = draftRef.current;
        if (!snap || snap.sessionKey !== targetSessionKey || !snap.dirty) return;
        if (!snap.noteId) {
          void materializeDraftSnapshot(snap).then((realId) => {
            if (realId && draftRef.current?.sessionKey === targetSessionKey && !draftRef.current.dirty) {
              setSavingHint("saved");
            } else if (!realId && draftRef.current?.sessionKey === targetSessionKey) {
              setSavingHint("idle");
            }
          });
          return;
        }
        snap.dirty = false;
        const targetNoteId = snap.noteId;
        const bodyToSave = snap.body;
        const titleToSave = snap.title;
        void saveCardContent(targetNoteId, bodyToSave, titleToSave).then(() => {
          if (draftRef.current?.sessionKey === targetSessionKey && !draftRef.current.dirty) {
            setSavingHint("saved");
          }
        });
      }, 360);
    },
    [
      isTrash,
      sessionKey,
      note?.meta.id,
      note?.meta.topics,
      note?.meta.topics_locked,
      draftSession?.sessionId,
      draftSession?.topics,
      draftSession?.topicsLocked,
      materializeDraftSnapshot,
      saveCardContent,
    ],
  );

  // 精准消费 AI 生成文档写回 / 历史版本恢复同步事件（仅消费一次，绝不重复触发吃字或回弹分栏）
  useEffect(() => {
    if (!note || !focusBodySyncEvent) return;
    if (focusBodySyncEvent.noteId !== note.meta.id) return;
    if (focusBodySyncEvent.nonce <= lastHandledSyncNonceRef.current) return;
    lastHandledSyncNonceRef.current = focusBodySyncEvent.nonce;

    // 消费外部同步前清理挂起的自动保存定时器，防止旧防抖回写覆盖
    if (timerRef.current) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }

    const parsed = parseNoteSections(note.body);
    const nextGen = parsed.hasGenerated ? parsed.generatedDoc : null;

    if (
      focusBodySyncEvent.source === "summary" &&
      draftRef.current &&
      draftRef.current.noteId === note.meta.id &&
      draftRef.current.dirty
    ) {
      // 用户刚在左栏敲字未落盘：保留本地手记，仅更新右栏 AI 文档并用合并正文重新排队保存
      generatedDocRef.current = nextGen;
      setGeneratedDoc(nextGen);
      const localHand = handNotesRef.current;
      const hasLocalHand = localHand.trim().length > 0;
      if (parsed.hasGenerated && hasLocalHand) {
        setLayoutMode("split");
      } else if (parsed.hasGenerated) {
        setLayoutMode("generated");
      } else {
        setLayoutMode("notes");
      }
      setConfirmDeletePane(null);
      const merged = composeNoteBody(localHand, nextGen);
      draftRef.current.body = merged;
      scheduleSave(merged, draftRef.current.title);
      setLocalSyncNonce((n) => n + 1);
      return;
    }

    // source === "restore" 或本地无脏改动：全量同步双区并重置脏标记
    handNotesRef.current = parsed.handNotes;
    generatedDocRef.current = nextGen;
    setHandNotes(parsed.handNotes);
    setGeneratedDoc(nextGen);
    if (parsed.hasGenerated && parsed.hasHandNotes) {
      setLayoutMode("split");
    } else if (parsed.hasGenerated) {
      setLayoutMode("generated");
    } else {
      setLayoutMode("notes");
    }
    setConfirmDeletePane(null);
    if (draftRef.current && draftRef.current.noteId === note.meta.id) {
      draftRef.current.body = note.body;
      draftRef.current.dirty = false;
    }
    setLocalSyncNonce((n) => n + 1);
  }, [focusBodySyncEvent, note, scheduleSave]);

  // 乐观打开后若后台拉回更新的磁盘正文且用户尚未本地改动，静默同步双区正文（不破坏用户手动布局）
  useEffect(() => {
    if (!note) return;
    const cur = draftRef.current;
    if (!cur || cur.noteId !== note.meta.id) return;
    if (cur.dirty || timerRef.current) return;
    if (note.body === cur.body) return;

    const parsed = parseNoteSections(note.body);
    const hadGenerated = generatedDocRef.current !== null;
    const nextGen = parsed.hasGenerated ? parsed.generatedDoc : null;

    handNotesRef.current = parsed.handNotes;
    generatedDocRef.current = nextGen;
    setHandNotes(parsed.handNotes);
    setGeneratedDoc(nextGen);
    if (!hadGenerated && parsed.hasGenerated) {
      setLayoutMode(parsed.hasHandNotes ? "split" : "generated");
    }
    cur.body = note.body;
    setLocalSyncNonce((n) => n + 1);
  }, [note?.meta.id, note?.meta.version, note?.body]);

  const commitImmediateBody = useCallback(
    async (nextBody: string, revisionSource?: RevisionSource) => {
      if (isTrash || !sessionKey) return;
      if (timerRef.current) {
        clearTimeout(timerRef.current);
        timerRef.current = null;
      }
      const cur = draftRef.current;
      if (cur && cur.sessionKey === sessionKey) {
        cur.body = nextBody;
        cur.dirty = false;
      }
      const targetId = cur?.noteId ?? note?.meta.id ?? null;
      if (!targetId) return;
      setSavingHint("saving");
      await saveCardContent(targetId, nextBody, cur?.title ?? null, {
        revisionSource,
      });
      setSavingHint("saved");
    },
    [isTrash, sessionKey, note?.meta.id, saveCardContent],
  );

  const handleHandNotesChange = useCallback(
    (nextHand: string) => {
      handNotesRef.current = nextHand;
      setHandNotes(nextHand);
      const merged = composeNoteBody(nextHand, generatedDocRef.current);
      scheduleSave(merged, draftRef.current?.title ?? null);
    },
    [scheduleSave],
  );

  const handleGeneratedDocChange = useCallback(
    (nextGen: string) => {
      generatedDocRef.current = nextGen;
      setGeneratedDoc(nextGen);
      const merged = composeNoteBody(handNotesRef.current, nextGen);
      scheduleSave(merged, draftRef.current?.title ?? null);
    },
    [scheduleSave],
  );

  const handleToggleHandTask = useCallback(
    (lineIndex: number, nextChecked: boolean) => {
      if (isTrash) return;
      const next = toggleMarkdownTaskLine(handNotesRef.current, lineIndex, nextChecked);
      handleHandNotesChange(next);
      setLocalSyncNonce((n) => n + 1);
    },
    [isTrash, handleHandNotesChange],
  );

  const handleToggleGeneratedTask = useCallback(
    (lineIndex: number, nextChecked: boolean) => {
      if (isTrash || generatedDocRef.current === null) return;
      const next = toggleMarkdownTaskLine(generatedDocRef.current, lineIndex, nextChecked);
      handleGeneratedDocChange(next);
      setLocalSyncNonce((n) => n + 1);
    },
    [isTrash, handleGeneratedDocChange],
  );

  const handlePreviewDoubleClick = useCallback(
    (e: React.MouseEvent) => {
      if (isTrash) return;
      const target = e.target as HTMLElement | null;
      if (target && target.closest("a, button, input")) return;
      setViewMode("edit");
    },
    [isTrash],
  );

  if ((!note && !draftSession) || !sessionKey) return null;

  const currentNoteId = note?.meta.id ?? null;
  const currentTopics = note ? note.meta.topics : (draftSession?.topics ?? []);
  const currentTopicsLocked = note
    ? note.meta.topics_locked
    : (draftSession?.topicsLocked ?? false);

  const allTopics = Array.from(
    new Set([
      ...(taxonomy?.active_topics.map((tp) => tp.name) ?? []),
      ...(taxonomy?.archived_topics.map((tp) => tp.name) ?? []),
      ...currentTopics,
    ]),
  );

  const hasGeneratedSection = generatedDoc !== null;
  const hasGeneratedContent = Boolean(generatedDoc && generatedDoc.trim().length > 0);
  const hasHandContent = handNotes.trim().length > 0;
  const hasBothSections = hasGeneratedContent && hasHandContent;
  const isOrganizing = Boolean(currentNoteId && organizingNoteId === currentNoteId);
  const isRecordingThis = Boolean(currentNoteId && activeRecording?.note_id === currentNoteId);
  const isImportingThis = Boolean(
    pickingAudio || (currentNoteId && importingAudioByNote[currentNoteId]),
  );
  const isGeneratingThis = isGeneratingForCurrent;
  const hasAudio = Boolean(
    note?.meta.has_audio || (note?.meta.recordings && note.meta.recordings.length > 0),
  );

  // 是否展示左右分栏视图（双区同时存在 / 正在流式生成且有手记 / 用户主动点「补充手记」进入分栏）
  const showDualControls = hasGeneratedSection || isGeneratingThis;
  const effectiveLayout: FocusLayoutMode = !showDualControls ? "notes" : layoutMode;
  const isSplitView = effectiveLayout === "split";
  const isPreviewMode = isTrash || viewMode === "preview";
  const combinedSyncNonce = localSyncNonce;

  const applyDraftOrNoteTopics = async (nextTopics: string[], nextLocked: boolean) => {
    if (currentNoteId) {
      await updateCardMeta(currentNoteId, {
        topics: nextTopics,
        lockTopics: nextLocked,
        forceOverrideLocked: true,
      });
      return;
    }
    updateFocusDraftMeta({ topics: nextTopics, topicsLocked: nextLocked });
    if (draftRef.current && draftRef.current.sessionKey === sessionKey) {
      draftRef.current.topics = nextTopics;
      draftRef.current.topicsLocked = nextLocked;
    }
    if (materializeInFlightRef.current?.sessionKey === sessionKey) {
      const realId = await materializeInFlightRef.current.promise;
      if (realId) {
        await updateCardMeta(realId, {
          topics: nextTopics,
          lockTopics: nextLocked,
          forceOverrideLocked: true,
        });
      }
    }
  };

  const handleToggleTopic = async (topicName: string) => {
    const exists = currentTopics.includes(topicName);
    const next = exists ? [] : [topicName];
    await applyDraftOrNoteTopics(next, next.length > 0);
  };

  const handleAddTopic = async () => {
    const cleaned = newTopic.trim().replace(/^#+/, "").trim();
    if (!cleaned) return;
    setNewTopic("");
    if (currentTopics[0] !== cleaned || currentTopics.length !== 1) {
      await applyDraftOrNoteTopics([cleaned], true);
    }
  };

  const handleToggleLockTopics = async () => {
    const nextLocked = !currentTopicsLocked;
    if (currentNoteId) {
      await updateCardMeta(currentNoteId, {
        lockTopics: nextLocked,
        forceOverrideLocked: true,
      });
      return;
    }
    updateFocusDraftMeta({ topicsLocked: nextLocked });
    if (draftRef.current && draftRef.current.sessionKey === sessionKey) {
      draftRef.current.topicsLocked = nextLocked;
    }
    if (materializeInFlightRef.current?.sessionKey === sessionKey) {
      const realId = await materializeInFlightRef.current.promise;
      if (realId) {
        await updateCardMeta(realId, {
          lockTopics: nextLocked,
          forceOverrideLocked: true,
        });
      }
    }
  };

  const handleAiOrganize = async () => {
    const hasTitle = Boolean(titleDraft.trim());
    const hasBody = Boolean(
      composeNoteBody(handNotesRef.current, generatedDocRef.current).trim(),
    );
    if (!hasTitle && !hasBody && !hasAudio) {
      showNotice(t("toast.organizeEmpty"));
      return;
    }
    const targetId = await flushSave();
    if (!targetId) return;
    await triggerAiOrganize(targetId);
  };

  const handleSplit = async () => {
    if (currentNoteId && activeRecording?.note_id === currentNoteId) {
      showNotice(t("card.splitWhileRecording"));
      return;
    }
    const bodyNow = composeNoteBody(handNotesRef.current, generatedDocRef.current);
    const result = splitCardBody(bodyNow);
    if (!result.ok) {
      showNotice(result.reason);
      return;
    }
    const targetId = await flushSave();
    if (!targetId) return;
    await splitCard(targetId, result.first, result.second);
    closeFocusModal();
  };

  const templates = useMoteStore((s) => s.templates);
  const docxMasterTemplates = useMemo(
    () => templates.filter((tpl) => tpl.has_docx_template),
    [templates],
  );
  const hasExportOptions = hasBothSections || docxMasterTemplates.length > 0;

  const handleExportDocx = async (
    scope: DocxExportScope,
    templateId?: string | null,
  ) => {
    setExportMenuOpen(false);
    const titleNow = (titleDraft || note?.meta.title || "").trim();
    const fullBody = composeNoteBody(handNotesRef.current, generatedDocRef.current);
    const { exportBody, resolvedScope } = buildExportDocxBody(
      fullBody,
      scope,
      t("card.exportDocxHeadingNotes"),
    );

    if (!titleNow && !exportBody.trim()) {
      showNotice(t("ctx.exportDocxEmpty"));
      return;
    }
    try {
      const targetId = currentNoteId ? await flushSave() : null;
      const res = await moteApi.exportNoteToDocx({
        noteId: targetId,
        title: titleNow,
        body: exportBody,
        revealInFinder: true,
        exportScope: resolvedScope,
        templateId: templateId ?? null,
      });
      if (res.saved) {
        showNotice(
          t("ctx.exportedDocx", { name: res.file_name || "document.docx" }),
        );
      }
    } catch (err) {
      showNotice(t("ctx.exportDocxFailed", { err: String(err) }));
    }
  };

  const handleDeleteHandNotes = async () => {
    if (deletingPaneRef.current) return;
    deletingPaneRef.current = true;
    setDeletingPane("notes");
    try {
      handNotesRef.current = "";
      setHandNotes("");
      setConfirmDeletePane(null);
      const nextBody = composeNoteBody("", generatedDocRef.current);
      if (generatedDocRef.current !== null) {
        setLayoutMode("generated");
      } else {
        setLayoutMode("notes");
      }
      setLocalSyncNonce((n) => n + 1);
      await commitImmediateBody(nextBody, "delete_notes");
      showNotice(t("focus.deletedHandNotes"));
    } finally {
      deletingPaneRef.current = false;
      setDeletingPane(null);
    }
  };

  const handleDeleteGeneratedDoc = async () => {
    if (deletingPaneRef.current) return;
    deletingPaneRef.current = true;
    setDeletingPane("generated");
    try {
      generatedDocRef.current = null;
      setGeneratedDoc(null);
      setConfirmDeletePane(null);
      const nextBody = composeNoteBody(handNotesRef.current, null);
      setLayoutMode("notes");
      setLocalSyncNonce((n) => n + 1);
      await commitImmediateBody(nextBody, "delete_generated");
      showNotice(t("focus.deletedGeneratedDoc"));
    } finally {
      deletingPaneRef.current = false;
      setDeletingPane(null);
    }
  };

  const handleTrashOrDiscard = async () => {
    if (currentNoteId) {
      await trashNoteById(currentNoteId);
      return;
    }
    if (timerRef.current) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    const cur = draftRef.current;
    if (cur && cur.sessionKey === sessionKey) {
      cur.dirty = false;
    }
    if (materializeInFlightRef.current?.sessionKey === sessionKey) {
      const realId = await materializeInFlightRef.current.promise;
      if (realId) {
        await trashNoteById(realId);
        return;
      }
    }
    closeFocusModal();
  };

  const canvasMaxWidthClass = isSplitView ? "max-w-[1260px]" : "max-w-[760px]";

  const renderHandNotesPaneHeader = () => (
    <div className="mb-3 flex h-6 items-center justify-between gap-2">
      <span className="text-[11.5px] font-medium tracking-wide text-[var(--mote-text-muted)]">
        {t("focus.paneHandNotes")}
      </span>
      <div
        className={`flex items-center gap-0.5 transition-opacity duration-150 ${
          confirmDeletePane === "notes"
            ? "opacity-100"
            : "opacity-0 group-hover/pane:opacity-100 focus-within:opacity-100"
        }`}
      >
        <button
          type="button"
          disabled={!hasHandContent}
          onClick={() => void handleExportDocx("notes")}
          title={t("focus.exportHandNotes")}
          aria-label={t("focus.exportHandNotes")}
          className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)] disabled:pointer-events-none disabled:opacity-30"
        >
          <FileDown className="h-3.5 w-3.5" />
        </button>

        {!isTrash && hasHandContent && (
          confirmDeletePane === "notes" ? (
            <div className="flex items-center gap-1">
              <button
                type="button"
                disabled={deletingPane !== null}
                onClick={() => void handleDeleteHandNotes()}
                className="rounded-md bg-[var(--mote-danger)] px-2 py-0.5 text-[11px] font-medium text-white hover:opacity-90 disabled:opacity-50"
              >
                {t("focus.confirmDeleteHandNotes")}
              </button>
              <button
                type="button"
                onClick={() => setConfirmDeletePane(null)}
                className="rounded-md px-1.5 py-0.5 text-[11px] text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)]"
              >
                {t("common.cancel")}
              </button>
            </div>
          ) : (
            <button
              type="button"
              onClick={() => setConfirmDeletePane("notes")}
              title={t("focus.deleteHandNotes")}
              aria-label={t("focus.deleteHandNotes")}
              className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-danger-soft)] hover:text-[var(--mote-danger)]"
            >
              <Trash2 className="h-3.5 w-3.5" />
            </button>
          )
        )}
      </div>
    </div>
  );

  const renderGeneratedPaneHeader = (showAddNotesBtn: boolean) => (
    <div className="mb-3 flex h-6 items-center justify-between gap-2">
      <div className="flex items-center gap-1.5 text-[11.5px] font-medium tracking-wide text-[var(--mote-text-muted)]">
        {isGeneratingThis && <Loader2 className="h-3 w-3 animate-spin text-[var(--mote-accent)]" />}
        <span>{t("focus.paneGeneratedDoc")}</span>
      </div>
      <div
        className={`flex items-center gap-0.5 transition-opacity duration-150 ${
          confirmDeletePane === "generated"
            ? "opacity-100"
            : "opacity-0 group-hover/pane:opacity-100 focus-within:opacity-100"
        }`}
      >
        {!isTrash && showAddNotesBtn && (
          <button
            type="button"
            onClick={() => setLayoutMode("split")}
            title={t("focus.addHandNotes")}
            aria-label={t("focus.addHandNotes")}
            className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <Plus className="h-3.5 w-3.5" />
          </button>
        )}

        <button
          type="button"
          disabled={isGeneratingThis || !hasGeneratedContent}
          onClick={() => void handleExportDocx("generated")}
          title={t("focus.exportGeneratedDoc")}
          aria-label={t("focus.exportGeneratedDoc")}
          className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)] disabled:pointer-events-none disabled:opacity-30"
        >
          <FileDown className="h-3.5 w-3.5" />
        </button>

        {!isTrash && !isGeneratingThis && hasGeneratedSection && (
          confirmDeletePane === "generated" ? (
            <div className="flex items-center gap-1">
              <button
                type="button"
                disabled={deletingPane !== null}
                onClick={() => void handleDeleteGeneratedDoc()}
                className="rounded-md bg-[var(--mote-danger)] px-2 py-0.5 text-[11px] font-medium text-white hover:opacity-90 disabled:opacity-50"
              >
                {t("focus.confirmDeleteGeneratedDoc")}
              </button>
              <button
                type="button"
                onClick={() => setConfirmDeletePane(null)}
                className="rounded-md px-1.5 py-0.5 text-[11px] text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)]"
              >
                {t("common.cancel")}
              </button>
            </div>
          ) : (
            <button
              type="button"
              onClick={() => setConfirmDeletePane("generated")}
              title={t("focus.deleteGeneratedDoc")}
              aria-label={t("focus.deleteGeneratedDoc")}
              className="flex h-6 w-6 items-center justify-center rounded-md text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-danger-soft)] hover:text-[var(--mote-danger)]"
            >
              <Trash2 className="h-3.5 w-3.5" />
            </button>
          )
        )}
      </div>
    </div>
  );

  const renderGeneratedPaneBody = () => {
    if (isGeneratingThis) {
      return <FocusSummaryStreamPreview vaultPath={vaultPath} />;
    }

    return (
      <>
        {isPreviewMode && (
          <div
            onDoubleClick={handlePreviewDoubleClick}
            title={isTrash ? undefined : t("focus.doubleClickToEdit")}
            className="min-h-[52vh] cursor-text"
          >
            {generatedDoc && generatedDoc.trim() ? (
              <SafeMarkdownPreview
                body={generatedDoc}
                vaultPath={vaultPath}
                noteId={currentNoteId ?? undefined}
                readOnly={isTrash}
                onToggleTask={handleToggleGeneratedTask}
              />
            ) : (
              <div
                onClick={() => {
                  if (!isTrash) setViewMode("edit");
                }}
                className="py-4 text-[13.5px] text-[var(--mote-text-muted)]/75"
              >
                {t("focus.generatedDocPlaceholder")}
              </div>
            )}
          </div>
        )}

        {/* 切预览态时用 CSS hidden 保持 CodeMirror 挂载，完整保留 ⌘Z 撤销栈与光标位置 */}
        {!isTrash && (
          <div className={isPreviewMode ? "hidden" : "min-h-[52vh]"}>
            <MoteEditor
              key={`${sessionKey}:generated`}
              noteId={currentNoteId ?? ""}
              editorSessionKey={`${sessionKey}:generated`}
              ensureNoteId={ensureNoteIdForAsset}
              initialBody={generatedDoc ?? ""}
              vaultPath={vaultPath}
              readOnly={isTrash}
              focusNonce={effectiveLayout === "generated" ? 1 : 0}
              externalSyncNonce={combinedSyncNonce}
              placeholderText={t("focus.generatedDocPlaceholder")}
              onChange={handleGeneratedDocChange}
            />
          </div>
        )}
      </>
    );
  };

  const renderHandNotesPaneBody = (minHeightClass: string, autoFocus: boolean) => (
    <>
      {isPreviewMode && (
        <div
          onDoubleClick={handlePreviewDoubleClick}
          title={isTrash ? undefined : t("focus.doubleClickToEdit")}
          className={`${minHeightClass} cursor-text`}
        >
          {handNotes.trim() ? (
            <SafeMarkdownPreview
              body={handNotes}
              vaultPath={vaultPath}
              noteId={currentNoteId ?? undefined}
              readOnly={isTrash}
              onToggleTask={handleToggleHandTask}
            />
          ) : (
            <div
              onClick={() => {
                if (!isTrash) setViewMode("edit");
              }}
              className="py-4 text-[14px] text-[var(--mote-text-muted)]/65"
            >
              {showDualControls
                ? t("focus.handNotesPlaceholder")
                : t("focus.clickToStartWriting")}
            </div>
          )}
        </div>
      )}

      {!isTrash && (
        <div className={isPreviewMode ? "hidden" : minHeightClass}>
          <MoteEditor
            key={`${sessionKey}:notes`}
            noteId={currentNoteId ?? ""}
            editorSessionKey={`${sessionKey}:notes`}
            ensureNoteId={ensureNoteIdForAsset}
            initialBody={handNotes}
            vaultPath={vaultPath}
            readOnly={isTrash}
            focusNonce={autoFocus ? 1 : 0}
            externalSyncNonce={combinedSyncNonce}
            placeholderText={showDualControls ? t("focus.handNotesPlaceholder") : undefined}
            onChange={handleHandNotesChange}
          />
        </div>
      )}
    </>
  );

  return (
    <div className="anim-zen-enter fixed inset-0 z-30 flex flex-col bg-[var(--mote-card-fresh)]">
      {/* 全屏极简顶栏（左返回 / 中无框轻切换 / 右统一纯图标） */}
      <header
        data-tauri-drag-region
        className="group/bar relative flex h-[42px] shrink-0 select-none items-center justify-between px-3"
      >
        <div className="flex items-center gap-2 pl-[72px]" data-tauri-drag-region>
          <button
            type="button"
            title={t("focus.backTooltip")}
            onClick={() => {
              void flushSave();
              closeFocusModal();
            }}
            className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <ArrowLeft className="h-4 w-4" strokeWidth={1.8} />
          </button>

          {savingHint === "saving" && (
            <span className="h-1.5 w-1.5 rounded-full bg-[var(--mote-accent)] opacity-70" />
          )}
        </div>

        {/* 居中极简无框纯文字切换（仅存在 AI 生成文档时出现） */}
        {showDualControls && (
          <nav
            aria-label="视图切换"
            className="pointer-events-auto absolute left-1/2 top-1/2 flex -translate-x-1/2 -translate-y-1/2 items-center gap-5"
          >
            {(
              [
                { mode: "notes", label: t("focus.tabNotes") },
                { mode: "split", label: t("focus.tabSplit") },
                { mode: "generated", label: t("focus.tabDoc") },
              ] as const
            ).map(({ mode, label }) => {
              const active = effectiveLayout === mode;
              return (
                <button
                  key={mode}
                  type="button"
                  onClick={() => setLayoutMode(mode)}
                  className={`relative py-1 text-[12px] tracking-wide transition-colors ${
                    active
                      ? "font-medium text-[var(--mote-text)]"
                      : "text-[var(--mote-text-muted)]/75 hover:text-[var(--mote-text-secondary)]"
                  }`}
                >
                  <span>{label}</span>
                  {active && (
                    <span className="absolute bottom-0 left-1/2 h-[1.5px] w-3.5 -translate-x-1/2 rounded-full bg-[var(--mote-text)]/75" />
                  )}
                </button>
              );
            })}
          </nav>
        )}

        {/* 右侧统一纯图标工具栏 */}
        <div className="flex items-center gap-0.5 opacity-60 transition-opacity duration-150 hover:opacity-100 group-hover/bar:opacity-100">
          {isTrash && currentNoteId ? (
            <>
              <button
                type="button"
                onClick={() => void restoreNoteById(currentNoteId)}
                className="flex items-center gap-1 rounded-md bg-[var(--mote-accent-soft)] px-2.5 py-1 text-[12px] text-[var(--mote-accent)]"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                <span>{t("common.restore")}</span>
              </button>
              {confirmPurge ? (
                <button
                  type="button"
                  onClick={() => void purgeNoteById(currentNoteId)}
                  className="rounded-md bg-[var(--mote-danger)] px-2.5 py-1 text-[12px] text-white"
                >
                  {t("card.confirmPurge")}
                </button>
              ) : (
                <button
                  type="button"
                  onClick={() => setConfirmPurge(true)}
                  className="rounded-md px-2.5 py-1 text-[12px] text-[var(--mote-danger)] hover:bg-[var(--mote-danger-soft)]"
                >
                  {t("card.purge")}
                </button>
              )}
            </>
          ) : (
            <>
              {/* 单按钮切换预览 / 编辑（编辑态显示「预览」图标，预览态显示「编辑」图标，快捷键 ⌘E） */}
              <button
                type="button"
                title={
                  isPreviewMode
                    ? t("focus.switchToEditTooltip")
                    : t("focus.switchToPreviewTooltip")
                }
                aria-label={
                  isPreviewMode
                    ? t("focus.switchToEditTooltip")
                    : t("focus.switchToPreviewTooltip")
                }
                onClick={() => setViewMode((m) => (m === "preview" ? "edit" : "preview"))}
                className={`flex h-7 w-7 items-center justify-center rounded-md transition-colors ${
                  isPreviewMode
                    ? "text-[var(--mote-accent)] hover:bg-[var(--mote-hover)]"
                    : "text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                }`}
              >
                {isPreviewMode ? (
                  <Pencil className="h-3.5 w-3.5" />
                ) : (
                  <Eye className="h-3.5 w-3.5" />
                )}
              </button>

              <button
                type="button"
                title={
                  isRecordingThis
                    ? t("focus.recordingStopTooltip")
                    : t("focus.recordingStartTooltip")
                }
                aria-label={
                  isRecordingThis
                    ? t("focus.recordingStopTooltip")
                    : t("focus.recordingStartTooltip")
                }
                onClick={() => {
                  void (async () => {
                    if (isRecordingThis) {
                      await flushSave();
                      await stopRecording();
                      return;
                    }
                    const targetId = currentNoteId
                      ? await flushSave()
                      : await ensureNoteIdForAsset();
                    if (targetId) {
                      await startRecordingForNote(targetId);
                    }
                  })();
                }}
                className={`flex h-7 w-7 items-center justify-center rounded-md transition-colors ${
                  isRecordingThis
                    ? "bg-[var(--mote-danger-soft)] text-[var(--mote-danger)]"
                    : "text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)]"
                }`}
              >
                <Mic className={`h-3.5 w-3.5 ${isRecordingThis ? "anim-breathe" : ""}`} />
              </button>

              <button
                type="button"
                disabled={isImportingThis || isRecordingThis}
                title={t("focus.importAudioTooltip")}
                aria-label={t("focus.importAudioTooltip")}
                onClick={() => {
                  void (async () => {
                    if (isImportingThis) return;
                    setPickingAudio(true);
                    let pickedPath: string | null = null;
                    try {
                      pickedPath = await moteApi.pickAudioFile();
                    } catch (err) {
                      showNotice(err instanceof Error ? err.message : String(err));
                      return;
                    } finally {
                      setPickingAudio(false);
                    }
                    if (!pickedPath || !pickedPath.trim()) return;
                    const targetId = currentNoteId
                      ? await flushSave()
                      : await ensureNoteIdForAsset();
                    if (targetId) {
                      await importAudioFileForNote(targetId, {
                        sourcePath: pickedPath.trim(),
                      });
                    }
                  })();
                }}
                className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)] disabled:pointer-events-none disabled:opacity-40"
              >
                {isImportingThis ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin text-[var(--mote-accent)]" />
                ) : (
                  <FileAudio className="h-3.5 w-3.5" />
                )}
              </button>

              <button
                type="button"
                title={t("focus.aiOrganizeTooltip")}
                disabled={isOrganizing}
                onClick={() => void handleAiOrganize()}
                className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)] disabled:opacity-40"
              >
                <Sparkles className={`h-3.5 w-3.5 ${isOrganizing ? "anim-breathe" : ""}`} />
              </button>

              <button
                type="button"
                title={t("focus.splitTooltip")}
                onClick={() => void handleSplit()}
                className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
              >
                <Scissors className="h-3.5 w-3.5" />
              </button>

              {currentNoteId && (
                <button
                  type="button"
                  title={t("focus.historyTooltip")}
                  onClick={() => {
                    void flushSave().then((id) => {
                      openHistoryDrawer(id ?? currentNoteId);
                    });
                  }}
                  className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)]"
                >
                  <History className="h-3.5 w-3.5" />
                </button>
              )}

              {/* 全局导出 Word（同时存在手记与 AI 文档时提供选择菜单，否则一键直出） */}
              <div className="relative" ref={exportMenuRef}>
                <button
                  type="button"
                  title={t("focus.exportDocxTooltip")}
                  onClick={() => {
                    if (hasExportOptions) {
                      setExportMenuOpen((o) => !o);
                    } else if (hasGeneratedContent) {
                      void handleExportDocx("generated");
                    } else {
                      void handleExportDocx("notes");
                    }
                  }}
                  className={`flex h-7 w-7 items-center justify-center rounded-md transition-colors ${
                    exportMenuOpen
                      ? "bg-[var(--mote-active)] text-[var(--mote-accent)]"
                      : "text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)]"
                  }`}
                >
                  <FileDown className="h-3.5 w-3.5" />
                </button>

                {exportMenuOpen && hasExportOptions && (
                  <div className="anim-qc-enter absolute right-0 top-8 z-40 w-60 overflow-hidden rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] p-1 shadow-[var(--mote-shadow-float)]">
                    {hasBothSections ? (
                      <>
                        <button
                          type="button"
                          onClick={() => void handleExportDocx("generated")}
                          className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                        >
                          <Sparkles className="h-3.5 w-3.5 shrink-0 text-[var(--mote-accent)]" />
                          <span>{t("ctx.exportDocxGenerated")}</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => void handleExportDocx("notes")}
                          className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                        >
                          <NotebookPen className="h-3.5 w-3.5 shrink-0 text-[var(--mote-text-secondary)]" />
                          <span>{t("ctx.exportDocxNotes")}</span>
                        </button>
                        <div className="my-1 border-t border-[var(--mote-border)]" />
                        <button
                          type="button"
                          onClick={() => void handleExportDocx("all")}
                          className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                        >
                          <FileText className="h-3.5 w-3.5 shrink-0" />
                          <span>{t("ctx.exportDocxAll")}</span>
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        onClick={() =>
                          void handleExportDocx(
                            hasGeneratedContent ? "generated" : "notes",
                          )
                        }
                        className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                      >
                        <FileText className="h-3.5 w-3.5 shrink-0 text-[var(--mote-text-secondary)]" />
                        <span>{t("ctx.exportDocx")}</span>
                      </button>
                    )}

                    {docxMasterTemplates.length > 0 && (
                      <>
                        <div className="my-1 border-t border-[var(--mote-border)]" />
                        <div className="px-2.5 py-1 text-[10px] font-medium text-[var(--mote-text-muted)]">
                          套用 Word 原版表格模板导出
                        </div>
                        {docxMasterTemplates.map((tpl) => (
                          <button
                            key={tpl.id}
                            type="button"
                            onClick={() =>
                              void handleExportDocx(
                                hasGeneratedContent ? "generated" : "notes",
                                tpl.id,
                              )
                            }
                            className="flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
                          >
                            <span className="truncate">{tpl.name}</span>
                            <span className="shrink-0 rounded bg-sky-500/10 px-1 py-0.5 text-[9.5px] text-sky-700 dark:text-sky-300">
                              原表
                            </span>
                          </button>
                        ))}
                      </>
                    )}
                  </div>
                )}
              </div>

              <button
                type="button"
                aria-disabled={isRecordingThis}
                title={isRecordingThis ? t("card.trashWhileRecording") : t("card.trashTooltip")}
                onClick={() => void handleTrashOrDiscard()}
                className={`flex h-7 w-7 items-center justify-center rounded-md ${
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
      </header>

      {/* 全屏纯纸张沉浸画布（单栏 760px / 左右分栏 1320px） */}
      <div className="mote-scroll min-h-0 flex-1 overflow-y-auto px-6 pb-24 pt-8">
        <div className={`mx-auto w-full transition-[max-width] duration-200 ${canvasMaxWidthClass}`}>
          <input
            type="text"
            readOnly={isTrash}
            value={titleDraft}
            onChange={(e) => {
              const val = e.target.value;
              setTitleDraft(val);
              scheduleSave(
                composeNoteBody(handNotesRef.current, generatedDocRef.current),
                val,
              );
            }}
            placeholder={t("focus.titlePlaceholder")}
            className="mb-5 w-full bg-transparent text-[28px] font-semibold leading-snug tracking-tight text-[var(--mote-text)] outline-none placeholder:text-[var(--mote-text-muted)]/40"
          />

          {currentNoteId && importingAudioByNote[currentNoteId] && (
            <div className="mb-4 flex items-center gap-2 rounded-xl border border-[var(--mote-accent)]/25 bg-[var(--mote-accent-soft)]/35 px-3.5 py-2.5 text-[12.5px] text-[var(--mote-accent)]">
              <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin" />
              <span>{t("focus.importingAudioBanner")}</span>
            </div>
          )}

          {currentNoteId && (isRecordingThis || hasAudio || isGeneratingThis) && (
            <CardVoiceBar
              noteId={currentNoteId}
              hasAudio={hasAudio}
              expectedCount={note?.meta.recordings?.length ?? 0}
              recordings={note?.meta.recordings}
              variant="focus"
              readOnly={isTrash}
              hideStreamingPreview={isGeneratingThis && (isSplitView || effectiveLayout === "generated")}
            />
          )}

          {/* 主编辑区：极简无框纯纸张分栏（38:62 + 左侧吸顶独立滚动） / 仅 AI 文档 / 仅手记 */}
          {isSplitView ? (
            <div className="grid grid-cols-1 gap-8 pt-2 lg:grid-cols-[minmax(0,38fr)_minmax(0,62fr)] lg:items-start lg:gap-0">
              {/* 左栏：我的手记（无框、大屏平滑吸顶并独立滚动，不随右侧长文滚飞） */}
              <section className="group/pane min-w-0 lg:sticky lg:top-6 lg:max-h-[calc(100vh-116px)] lg:overflow-y-auto lg:pr-8 mote-scroll">
                {renderHandNotesPaneHeader()}
                {renderHandNotesPaneBody("min-h-[52vh]", false)}
              </section>

              {/* 右栏：AI 生成文档（仅一条极淡竖向中缝分隔，回归纯纸张） */}
              <section className="group/pane min-w-0 border-t border-[var(--mote-border)]/50 pt-6 lg:border-l lg:border-t-0 lg:border-[var(--mote-border)]/55 lg:pl-9 lg:pt-0">
                {renderGeneratedPaneHeader(false)}
                {renderGeneratedPaneBody()}
              </section>
            </div>
          ) : effectiveLayout === "generated" ? (
            <div className="group/pane">
              {renderGeneratedPaneHeader(!hasHandContent)}
              {renderGeneratedPaneBody()}
            </div>
          ) : (
            <div className="group/pane">
              {showDualControls && renderHandNotesPaneHeader()}
              {renderHandNotesPaneBody("min-h-[60vh]", true)}
            </div>
          )}
        </div>
      </div>

      {/* 底部极淡元数据栏 */}
      <footer
        className={`shrink-0 select-none border-t border-[var(--mote-border)]/60 bg-[var(--mote-card-fresh)] px-6 transition-opacity duration-150 ${
          topicPopoverOpen || timePopoverOpen
            ? "opacity-100"
            : "opacity-65 hover:opacity-100 focus-within:opacity-100"
        }`}
      >
        <div
          className={`mx-auto flex h-[38px] w-full items-center justify-between gap-4 text-[12px] text-[var(--mote-text-muted)] transition-[max-width] duration-200 ${canvasMaxWidthClass}`}
        >
          <div className="relative flex min-w-0 flex-1 items-center gap-1" ref={popoverRef}>
            <div className="flex min-w-0 flex-wrap items-center gap-1">
              {currentTopics.map((topicName) => (
                <span
                  key={topicName}
                  className="group/tag inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  <Hash className="h-3 w-3 shrink-0 opacity-50" strokeWidth={1.7} />
                  <span className="max-w-[140px] truncate">{topicName}</span>
                  {!isTrash && (
                    <button
                      type="button"
                      onClick={() => void handleToggleTopic(topicName)}
                      aria-label={t("common.delete")}
                      className="hidden h-3.5 w-3.5 items-center justify-center rounded opacity-60 hover:opacity-100 group-hover/tag:inline-flex"
                    >
                      <X className="h-2.5 w-2.5" />
                    </button>
                  )}
                </span>
              ))}

              {!isTrash && (
                <button
                  type="button"
                  onClick={() => setTopicPopoverOpen((o) => !o)}
                  title={t("focus.addStreamTooltip")}
                  className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11.5px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  <Plus className="h-3 w-3" />
                  {currentTopics.length === 0 && <span>{t("focus.stream")}</span>}
                </button>
              )}

              {!isTrash && currentTopics.length > 0 && currentTopicsLocked && (
                <button
                  type="button"
                  onClick={() => setTopicPopoverOpen(true)}
                  title={t("focus.lockedTooltip")}
                  className="inline-flex h-5 w-5 items-center justify-center rounded text-[var(--mote-text-muted)]/75 transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  <Lock className="h-2.5 w-2.5" />
                </button>
              )}
            </div>

            {topicPopoverOpen && (
              <div className="anim-qc-enter absolute bottom-9 left-0 z-30 w-60 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] p-2 shadow-[var(--mote-shadow-float)]">
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    void handleAddTopic();
                  }}
                  className="mb-1.5 flex items-center gap-1"
                >
                  <input
                    value={newTopic}
                    onChange={(e) => setNewTopic(e.target.value)}
                    onKeyDown={(e) => {
                      if (isImeComposing(e) && e.key === "Enter") {
                        e.preventDefault();
                      }
                    }}
                    placeholder={t("focus.streamNamePlaceholder")}
                    className="h-7 flex-1 rounded-md border border-[var(--mote-border)] bg-transparent px-2 text-[12px] text-[var(--mote-text)] outline-none focus:border-[var(--mote-accent)]"
                  />
                  <button
                    type="submit"
                    className="h-7 rounded-md bg-[var(--mote-accent)] px-2 text-[11.5px] text-white"
                  >
                    {t("common.add")}
                  </button>
                </form>

                <div className="mote-scroll max-h-44 space-y-0.5 overflow-y-auto">
                  {allTopics.map((topicName) => {
                    const active = currentTopics.includes(topicName);
                    return (
                      <button
                        key={topicName}
                        type="button"
                        onClick={() => void handleToggleTopic(topicName)}
                        className="flex w-full items-center justify-between rounded-md px-2 py-1 text-left text-[12px] text-[var(--mote-text)] hover:bg-[var(--mote-hover)]"
                      >
                        <span className="truncate">{topicName}</span>
                        {active && <Check className="h-3.5 w-3.5 text-[var(--mote-accent)]" />}
                      </button>
                    );
                  })}
                </div>

                {currentTopics.length > 0 && (
                  <div className="mt-1.5 border-t border-[var(--mote-border)] pt-1.5">
                    <button
                      type="button"
                      onClick={() => void handleToggleLockTopics()}
                      title={
                        currentTopicsLocked
                          ? t("focus.lockedTooltip")
                          : t("focus.unlockedTooltip")
                      }
                      className="flex w-full items-center justify-between rounded-md px-2 py-1 text-[11.5px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                    >
                      <span className="flex items-center gap-1.5 truncate">
                        {currentTopicsLocked ? (
                          <Lock className="h-3 w-3 shrink-0 text-[var(--mote-accent)]" />
                        ) : (
                          <Unlock className="h-3 w-3 shrink-0 opacity-60" />
                        )}
                        <span className="truncate">{t("focus.lockStreams")}</span>
                      </span>
                      {currentTopicsLocked && (
                        <Check className="h-3.5 w-3.5 shrink-0 text-[var(--mote-accent)]" />
                      )}
                    </button>
                  </div>
                )}
              </div>
            )}
          </div>

          {note && (
            <div className="relative shrink-0" ref={timePopoverRef}>
              <button
                type="button"
                onClick={() => setTimePopoverOpen((o) => !o)}
                title={t("card.viewTimestamps")}
                className="rounded-md px-1.5 py-0.5 text-[11.5px] tabular-nums text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text-secondary)]"
              >
                {note.meta.updated_at.slice(5, 16).replace("T", " ")}
              </button>

              {timePopoverOpen && (
                <div className="anim-qc-enter absolute bottom-9 right-0 z-30 w-56 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] px-3 py-2 text-[11.5px] shadow-[var(--mote-shadow-float)]">
                  <div className="flex items-center justify-between py-0.5">
                    <span className="text-[var(--mote-text-muted)]">{t("card.created")}</span>
                    <span className="tabular-nums text-[var(--mote-text)]">
                      {note.meta.created_at.slice(0, 19).replace("T", " ")}
                    </span>
                  </div>
                  <div className="flex items-center justify-between py-0.5">
                    <span className="text-[var(--mote-text-muted)]">{t("card.updated")}</span>
                    <span className="tabular-nums text-[var(--mote-text-secondary)]">
                      {note.meta.updated_at.slice(0, 19).replace("T", " ")}
                    </span>
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      </footer>
    </div>
  );
}
