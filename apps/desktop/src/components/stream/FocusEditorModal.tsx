import { useCallback, useEffect, useRef, useState } from "react";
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
  Check,
  X,
  Mic,
} from "lucide-react";
import { MoteEditor } from "@/components/editor/MoteEditor";
import { CardVoiceBar } from "@/components/voice/CardVoiceBar";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import { splitCardBody } from "@/lib/cardSplit";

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

/**
 * 全屏沉浸式撰写视图（直接铺满整个软件窗口，零弹窗遮罩）：
 * - 顶部融入 macOS 原生红绿灯区域，左侧「← 返回瀑布流 (Esc)」
 * - 整屏纯纸张 + 680px 居中大画布，专注写作时顶部工具自动退淡
 * - 草稿元组严格绑定 noteId，切卡/关闭/卸载前同步清定时器并仅针对原 noteId 刷盘，绝不串写丢稿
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
  const generatingSummary = useMoteStore((s) => s.generatingSummary);
  const focusBodySyncNonce = useMoteStore((s) => s.focusBodySyncNonce);
  const startRecordingForNote = useMoteStore((s) => s.startRecordingForNote);
  const stopRecording = useMoteStore((s) => s.stopRecording);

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
  const showNotice = useMoteStore((s) => s.showNotice);

  const [titleDraft, setTitleDraft] = useState("");
  const [topicPopoverOpen, setTopicPopoverOpen] = useState(false);
  const [timePopoverOpen, setTimePopoverOpen] = useState(false);
  const [newTopic, setNewTopic] = useState("");
  const [confirmPurge, setConfirmPurge] = useState(false);
  const [savingHint, setSavingHint] = useState<"idle" | "saving" | "saved">("idle");

  // 严格绑定草稿快照元组，彻底消灭跨笔记串写；并对未落盘草稿的首次物化做单飞去重
  const draftRef = useRef<PendingFocusDraft | null>(null);
  const materializeInFlightRef = useRef<{
    sessionKey: string;
    promise: Promise<string | null>;
  } | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const popoverRef = useRef<HTMLDivElement | null>(null);
  const timePopoverRef = useRef<HTMLDivElement | null>(null);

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

  // 切换会话或关闭弹窗时，先对旧会话同步刷盘并清理未触发定时器，再初始化新会话草稿
  // 依赖 sessionKey 而非 note.meta.id，保证草稿物化为真实笔记时不重置本地输入与编辑器状态
  useEffect(() => {
    if (!sessionKey || (!note && !draftSession)) {
      if (draftRef.current) {
        void flushDraftSnapshot(draftRef.current);
        draftRef.current = null;
      }
      return;
    }

    if (note) {
      const nextTitle = note.meta.title_source === "user" ? note.meta.title : null;
      setTitleDraft(nextTitle ?? "");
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
    setTopicPopoverOpen(false);
    setTimePopoverOpen(false);
    setSavingHint("idle");

    return () => {
      const leaving = draftRef.current;
      if (leaving && leaving.sessionKey === sessionKey) {
        void flushDraftSnapshot(leaving);
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionKey]);

  const flushDraftSnapshotRef = useRef(flushDraftSnapshot);
  flushDraftSnapshotRef.current = flushDraftSnapshot;

  // 组件卸载兜底：清理残留定时器并刷盘（使用 ref + 空依赖，避免切换语言等导致误清空草稿）
  useEffect(() => {
    return () => {
      if (draftRef.current) {
        void flushDraftSnapshotRef.current(draftRef.current);
        draftRef.current = null;
      }
    };
  }, []);

  // 外部（如卡片内联改标题、AI 归类或合并）更新标题后，若当前未编辑则同步最新标题
  useEffect(() => {
    if (!note || draftRef.current?.dirty) return;
    const synced = note.meta.title_source === "user" ? note.meta.title : "";
    setTitleDraft(synced);
    if (draftRef.current && draftRef.current.noteId === note.meta.id) {
      draftRef.current.title = note.meta.title_source === "user" ? note.meta.title : null;
    }
  }, [note?.meta.id, note?.meta.title, note?.meta.title_source]);

  // 纪要写回正文后同步外部更新内容到编辑器引用
  useEffect(() => {
    if (!note || focusBodySyncNonce === 0) return;
    if (draftRef.current && draftRef.current.noteId === note.meta.id) {
      draftRef.current.body = note.body;
      draftRef.current.dirty = false;
    }
  }, [focusBodySyncNonce, note]);

  useEffect(() => {
    if (!topicPopoverOpen && !timePopoverOpen) return;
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
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [topicPopoverOpen, timePopoverOpen]);

  useEffect(() => {
    if (!sessionKey) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key === "Escape") {
        e.preventDefault();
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
  }, [sessionKey, topicPopoverOpen, timePopoverOpen, flushSave, closeFocusModal]);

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

      // 未落盘草稿若仍为空（含仅空白字符或删空），不触发自动创建卡片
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
    // 单流极简原则：点击已选流则取消归属并解锁，点击未选流则直接切换为唯一主瀑布流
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
    const hasBody = Boolean((draftRef.current?.body ?? note?.body ?? "").trim());
    const hasAudio = Boolean(note?.meta.has_audio || (note?.meta.recordings?.length ?? 0) > 0);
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
    const bodyNow = draftRef.current?.body ?? note?.body ?? "";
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

  const isOrganizing = Boolean(currentNoteId && organizingNoteId === currentNoteId);
  const isRecordingThis = Boolean(currentNoteId && activeRecording?.note_id === currentNoteId);
  const isGeneratingThis = Boolean(currentNoteId && generatingSummary?.noteId === currentNoteId);
  const hasAudio = Boolean(
    note?.meta.has_audio || (note?.meta.recordings && note.meta.recordings.length > 0),
  );

  return (
    <div className="anim-zen-enter fixed inset-0 z-30 flex flex-col bg-[var(--mote-card-fresh)]">
      {/* 全屏极简顶栏 */}
      <header
        data-tauri-drag-region
        className="group/bar flex h-[42px] shrink-0 select-none items-center justify-between px-3"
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

        {/* 右侧工具 */}
        <div className="flex items-center gap-1 opacity-55 transition-opacity duration-150 hover:opacity-100 group-hover/bar:opacity-100">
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
              <button
                type="button"
                title={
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
                className={`flex h-7 items-center gap-1 rounded-md px-2 text-[12px] transition-colors ${
                  isRecordingThis
                    ? "bg-[var(--mote-danger-soft)] text-[var(--mote-danger)]"
                    : "text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-accent)]"
                }`}
              >
                <Mic className={`h-3.5 w-3.5 ${isRecordingThis ? "anim-breathe" : ""}`} />
                <span>{isRecordingThis ? t("focus.stopRecording") : t("focus.record")}</span>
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

      {/* 全屏纯纸张沉浸画布 */}
      <div className="mote-scroll min-h-0 flex-1 overflow-y-auto px-6 pb-24 pt-10">
        <div className="mx-auto w-full max-w-[760px]">
          <input
            type="text"
            readOnly={isTrash}
            value={titleDraft}
            onChange={(e) => {
              const val = e.target.value;
              setTitleDraft(val);
              scheduleSave(
                draftRef.current?.body ?? note?.body ?? "",
                val,
              );
            }}
            placeholder={t("focus.titlePlaceholder")}
            className="mb-5 w-full bg-transparent text-[28px] font-semibold leading-snug tracking-tight text-[var(--mote-text)] outline-none placeholder:text-[var(--mote-text-muted)]/40"
          />

          {currentNoteId && (isRecordingThis || hasAudio || isGeneratingThis) && (
            <CardVoiceBar
              noteId={currentNoteId}
              hasAudio={hasAudio}
              expectedCount={note?.meta.recordings?.length ?? 0}
              recordings={note?.meta.recordings}
              variant="focus"
              readOnly={isTrash}
            />
          )}

          {/* 完整 CodeMirror 6 Live Preview 沉浸编辑器（外部正文同步原地 dispatch 保留撤销栈） */}
          <div className="min-h-[60vh]">
            <MoteEditor
              key={sessionKey}
              noteId={currentNoteId ?? ""}
              editorSessionKey={sessionKey}
              ensureNoteId={ensureNoteIdForAsset}
              initialBody={note?.body ?? ""}
              vaultPath={vaultPath}
              readOnly={isTrash}
              focusNonce={1}
              externalSyncNonce={focusBodySyncNonce}
              onChange={(nextBody) =>
                scheduleSave(
                  nextBody,
                  draftRef.current?.title ?? null,
                )
              }
            />
          </div>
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
        <div className="mx-auto flex h-[38px] w-full max-w-[760px] items-center justify-between gap-4 text-[12px] text-[var(--mote-text-muted)]">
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
