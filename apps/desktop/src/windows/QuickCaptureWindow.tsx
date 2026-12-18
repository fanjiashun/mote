import { useCallback, useEffect, useRef, useState } from "react";
import { Check, Image as ImageIcon, X, CornerDownLeft } from "lucide-react";
import { fileToBase64, isImeComposing } from "@/lib/ime";
import { isTauriEnv, moteApi, subscribeEvent } from "@/lib/moteApi";
import { useI18n } from "@/i18n";
import { ContextMenuHost } from "@/components/overlays/ContextMenu";

interface PendingImage {
  id: string;
  filename: string;
  previewUrl: string;
  base64Data: string;
  savedRelativePath?: string;
}

type WindowPhase = "enter" | "saving" | "saved" | "closing";

export function QuickCaptureWindow() {
  const { t } = useI18n();
  const [text, setText] = useState("");
  const [images, setImages] = useState<PendingImage[]>([]);
  const [phase, setPhase] = useState<WindowPhase>("enter");
  const [previewDoneBanner, setPreviewDoneBanner] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const imagesRef = useRef<PendingImage[]>([]);
  const pendingTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 若首步 createNote 成功但后续图片保存失败，重试时复用同一笔记 ID 避免产生孤儿笔记
  const inProgressNoteRef = useRef<{ id: string; version: number } | null>(null);

  imagesRef.current = images;

  const focusInput = useCallback(() => {
    requestAnimationFrame(() => {
      textareaRef.current?.focus();
    });
  }, []);

  const revokeAndClearImages = useCallback(() => {
    for (const img of imagesRef.current) {
      URL.revokeObjectURL(img.previewUrl);
    }
    imagesRef.current = [];
    setImages([]);
  }, []);

  // 打开自动聚焦 & 监听 Tauri 预热唤起事件（安全防卸载竞态 + unmount 回收全部 Blob URL 与定时器）
  useEffect(() => {
    document.body.classList.add("mode-quick-capture");
    focusInput();

    const unsub = subscribeEvent("focus-quick-capture", () => {
      setPhase("enter");
      setPreviewDoneBanner(false);
      setSaveError(null);
      focusInput();
    });

    return () => {
      document.body.classList.remove("mode-quick-capture");
      unsub();
      if (pendingTimerRef.current) {
        clearTimeout(pendingTimerRef.current);
        pendingTimerRef.current = null;
      }
      for (const img of imagesRef.current) {
        URL.revokeObjectURL(img.previewUrl);
      }
      imagesRef.current = [];
    };
  }, [focusInput]);

  // 自动弹性撑高 textarea
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(Math.max(el.scrollHeight, 108), 340)}px`;
  }, [text]);

  const handlePaste = async (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const items = e.clipboardData?.items;
    if (!items) return;
    const imageFiles: File[] = [];
    for (const item of Array.from(items)) {
      if (item.type.startsWith("image/")) {
        const f = item.getAsFile();
        if (f) imageFiles.push(f);
      }
    }
    if (imageFiles.length === 0) return;

    e.preventDefault();
    const added: PendingImage[] = [];
    for (const file of imageFiles) {
      try {
        const base64Data = await fileToBase64(file);
        const previewUrl = URL.createObjectURL(file);
        added.push({
          id: `${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
          filename: file.name || `capture-${Date.now()}.png`,
          previewUrl,
          base64Data,
        });
      } catch (err) {
        console.error("读取粘贴图片失败", err);
      }
    }
    if (added.length > 0) {
      setImages((prev) => [...prev, ...added]);
    }
  };

  const removeImage = (id: string) => {
    setImages((prev) => {
      const target = prev.find((i) => i.id === id);
      if (target) URL.revokeObjectURL(target.previewUrl);
      return prev.filter((i) => i.id !== id);
    });
  };

  const handleCancel = () => {
    if (phase === "closing" || phase === "saving") return;
    setSaveError(null);
    setPhase("closing");
    if (pendingTimerRef.current) clearTimeout(pendingTimerRef.current);
    pendingTimerRef.current = setTimeout(() => {
      pendingTimerRef.current = null;
      revokeAndClearImages();
      setText("");
      inProgressNoteRef.current = null;
      void moteApi.hideQuickCapture();
      setPhase("enter");
    }, 130);
  };

  const handleSave = async () => {
    if (phase === "saving" || phase === "saved") return;
    const trimmed = text.trim();
    const currentImages = imagesRef.current;
    if (!trimmed && currentImages.length === 0) {
      handleCancel();
      return;
    }

    setSaveError(null);
    setPhase("saving");
    try {
      let targetNote = inProgressNoteRef.current;
      if (!targetNote) {
        const created = await moteApi.createNote({
          body: trimmed || t("quickCapture.imageNoteFallback"),
        });
        targetNote = { id: created.meta.id, version: created.meta.version };
        inProgressNoteRef.current = targetNote;
      }

      if (currentImages.length > 0) {
        const mdImages: string[] = [];
        for (const img of currentImages) {
          let relPath = img.savedRelativePath;
          if (!relPath) {
            const saved = await moteApi.saveAttachment({
              noteId: targetNote.id,
              filename: img.filename,
              base64Data: img.base64Data,
            });
            relPath = saved.relative_path;
            img.savedRelativePath = relPath;
          }
          mdImages.push(`![${img.filename.replace(/\.[^.]+$/, "")}](${relPath})`);
        }
        const combined = trimmed
          ? `${trimmed}\n\n${mdImages.join("\n")}`
          : mdImages.join("\n");
        await moteApi.updateNoteContent({
          id: targetNote.id,
          body: combined,
          expectedVersion: targetNote.version,
        });
      }

      // 同步主窗自动归类触发规则（后台无阻塞，不阻塞速记窗秒关）：
      // - 2~11 字极短随手记（short_note_fallback_mode !== "uncategorized"）：本地零 Token 秒归「随手记」；
      // - ≥12 字：即便未配置云端 LLM，也允许触发后端确定性关键词/本地规则归类。
      const savedNoteId = targetNote.id;
      if (trimmed.length >= 2) {
        void moteApi
          .getConfig()
          .then((cfg) => {
            const autoOrg = cfg.auto_organize_enabled ?? true;
            if (!autoOrg) return;
            if (trimmed.length < 12) {
              const allowQuickNotes =
                (cfg.short_note_fallback_mode ?? "quick_notes") !== "uncategorized";
              if (!allowQuickNotes) return;
            }
            return moteApi.aiOrganizeNote(savedNoteId);
          })
          .catch(() => {
            // 后台归类偶发网络异常静默忽略，正文已安全落盘
          });
      }

      // 所有附件落盘成功后再统一释放 Blob URL，失败时预览图完好且可无损重试
      inProgressNoteRef.current = null;
      setPhase("saved");
      if (pendingTimerRef.current) clearTimeout(pendingTimerRef.current);
      pendingTimerRef.current = setTimeout(() => {
        pendingTimerRef.current = null;
        setText("");
        revokeAndClearImages();
        if (isTauriEnv()) {
          void moteApi.hideQuickCapture();
          setPhase("enter");
        } else {
          setPreviewDoneBanner(true);
          setPhase("enter");
          focusInput();
        }
      }, 210);
    } catch (err) {
      console.error("速记保存失败", err);
      const msg =
        err instanceof Error && err.message
          ? err.message
          : typeof err === "string" && err
            ? err
            : t("toast.saveConflict");
      setSaveError(msg);
      setPhase("enter");
    }
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (isImeComposing(e)) return;
    if (e.key === "Escape") {
      e.preventDefault();
      handleCancel();
    } else if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
      e.preventDefault();
      void handleSave();
    }
  };

  const cardAnimClass =
    phase === "saved"
      ? "anim-qc-save"
      : phase === "closing"
        ? "anim-qc-cancel"
        : "anim-qc-enter";

  return (
    <div
      className={`flex h-full w-full items-start justify-center p-3 ${
        isTauriEnv() ? "bg-transparent" : "min-h-screen bg-[var(--mote-list)] pt-16"
      }`}
    >
      <div
        className={`${cardAnimClass} relative w-full max-w-[560px] overflow-hidden rounded-2xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] shadow-[var(--mote-shadow-float)] backdrop-blur-2xl`}
      >
        {phase === "saved" && (
          <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center bg-[var(--mote-surface)]/80">
            <div className="flex h-10 w-10 items-center justify-center rounded-full bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]">
              <Check className="h-5 w-5" strokeWidth={2.4} />
            </div>
          </div>
        )}

        <div className="px-5 pb-3 pt-4" data-tauri-drag-region>
          <textarea
            ref={textareaRef}
            value={text}
            onChange={(e) => {
              setText(e.target.value);
              if (previewDoneBanner) setPreviewDoneBanner(false);
              if (saveError) setSaveError(null);
            }}
            onKeyDown={handleKeyDown}
            onPaste={(e) => void handlePaste(e)}
            placeholder={t("quickCapture.placeholder")}
            aria-label={t("quickCapture.aria")}
            rows={4}
            className="mote-scroll w-full resize-none bg-transparent text-[15px] leading-[1.75] text-[var(--mote-text)] placeholder:text-[var(--mote-text-muted)] focus:outline-none"
          />

          {images.length > 0 && (
            <div className="mt-2 flex flex-wrap gap-2">
              {images.map((img) => (
                <div
                  key={img.id}
                  className="anim-image-reveal group relative h-16 w-20 overflow-hidden rounded-lg border border-[var(--mote-border)] bg-[var(--mote-code-bg)]"
                >
                  <img
                    src={img.previewUrl}
                    alt={img.filename}
                    className="h-full w-full object-cover"
                  />
                  <button
                    type="button"
                    onClick={() => removeImage(img.id)}
                    className="absolute right-1 top-1 flex h-4 w-4 items-center justify-center rounded-full bg-black/60 text-white opacity-0 transition-opacity group-hover:opacity-100"
                    title={t("quickCapture.removeImage")}
                  >
                    <X className="h-2.5 w-2.5" />
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="flex items-center justify-between border-t border-[var(--mote-border)]/75 bg-[var(--mote-paper)]/60 px-4 py-2 text-[11.5px] text-[var(--mote-text-muted)]">
          <div className="flex min-w-0 items-center gap-2">
            {saveError ? (
              <span
                title={saveError}
                className="truncate text-[var(--mote-danger)]"
              >
                {saveError}
              </span>
            ) : previewDoneBanner ? (
              <span className="flex items-center gap-1 text-[var(--mote-accent)]">
                <Check className="h-3.5 w-3.5" />
                <span>{t("quickCapture.savedBanner")}</span>
              </span>
            ) : (
              <span className="flex items-center gap-1.5">
                <ImageIcon className="h-3.5 w-3.5 opacity-65" />
                <span>{t("quickCapture.hint")}</span>
              </span>
            )}
          </div>

          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={handleCancel}
              className="rounded-md px-2 py-1 text-[11.5px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
            >
              {t("quickCapture.cancel")}
            </button>
            <button
              type="button"
              onClick={() => void handleSave()}
              disabled={phase === "saving"}
              className="flex items-center gap-1 rounded-lg bg-[var(--mote-accent)] px-2.5 py-1 text-[11.5px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-60"
            >
              <span>{t("common.save")}</span>
              <span className="flex items-center text-[10.5px] opacity-85">
                ⌘<CornerDownLeft className="ml-0.5 h-2.5 w-2.5" />
              </span>
            </button>
          </div>
        </div>
      </div>
      <ContextMenuHost />
    </div>
  );
}
