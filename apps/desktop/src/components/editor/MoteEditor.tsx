import { useEffect, useRef, useState, useCallback } from "react";
import { EditorState } from "@codemirror/state";
import {
  EditorView,
  keymap,
  placeholder as cmPlaceholder,
} from "@codemirror/view";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import { Bold, Italic, Code, CheckSquare, Quote, Link2 } from "lucide-react";
import { createLivePreviewExtension } from "@/components/editor/livePreviewExtension";
import { fileToBase64 } from "@/lib/ime";
import { moteApi } from "@/lib/moteApi";
import { useI18n } from "@/i18n";

interface MoteEditorProps {
  noteId: string;
  /** 可选：控制 CodeMirror 实例生命周期的会话键（默认等于 noteId）。草稿物化后保持不变，防止销毁重建丢光标/撤销栈 */
  editorSessionKey?: string;
  /** 可选：粘贴/拖入附件前按需物化真实 noteId（用于未落盘的新建草稿态） */
  ensureNoteId?: () => Promise<string | null>;
  initialBody: string;
  vaultPath: string;
  readOnly?: boolean;
  focusNonce?: number;
  /** 外部（如生成会议纪要写回正文）强制同步信号，原地 dispatch 替换内容并保留撤销栈 */
  externalSyncNonce?: number;
  /** 可选：自定义空文档占位提示文案 */
  placeholderText?: string;
  onChange: (nextBody: string) => void;
  onAssetInserted?: (relativePath: string) => void;
}

interface FloatingBarPos {
  top: number;
  left: number;
}

export function MoteEditor({
  noteId,
  editorSessionKey,
  ensureNoteId,
  initialBody,
  vaultPath,
  readOnly = false,
  focusNonce = 0,
  externalSyncNonce = 0,
  placeholderText,
  onChange,
  onAssetInserted,
}: MoteEditorProps) {
  const { t, locale } = useI18n();
  const hostRef = useRef<HTMLDivElement | null>(null);
  const viewRef = useRef<EditorView | null>(null);
  const noteIdRef = useRef(noteId);
  const ensureNoteIdRef = useRef(ensureNoteId);
  const onChangeRef = useRef(onChange);
  const onAssetInsertedRef = useRef(onAssetInserted);
  const toolbarTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const isComposingRef = useRef(false);
  const pendingComposingEmitRef = useRef(false);
  const lastExternalSyncRef = useRef(externalSyncNonce);
  const suppressOnChangeRef = useRef(false);

  const [toolbarPos, setToolbarPos] = useState<FloatingBarPos | null>(null);
  const [dropping, setDropping] = useState(false);

  const sessionKey = editorSessionKey ?? noteId;
  noteIdRef.current = noteId;
  ensureNoteIdRef.current = ensureNoteId;
  onChangeRef.current = onChange;
  onAssetInsertedRef.current = onAssetInserted;

  const insertImageFile = useCallback(
    async (file: File) => {
      if (readOnly) return;
      const view = viewRef.current;
      if (!view) return;
      try {
        const resolvedNoteId = ensureNoteIdRef.current
          ? await ensureNoteIdRef.current()
          : noteIdRef.current;
        if (!resolvedNoteId) return;
        const base64Data = await fileToBase64(file);
        const filename = file.name || `paste-${Date.now()}.png`;
        const saved = await moteApi.saveAttachment({
          noteId: resolvedNoteId,
          filename,
          base64Data,
        });
        const currentView = viewRef.current;
        if (!currentView) return;
        const snippet = `\n![${filename.replace(/\.[^.]+$/, "")}](${saved.relative_path})\n`;
        const head = currentView.state.selection.main.head;
        currentView.dispatch({
          changes: { from: head, to: head, insert: snippet },
          selection: { anchor: head + snippet.length },
        });
        currentView.focus();
        onAssetInsertedRef.current?.(saved.relative_path);
      } catch (err) {
        console.error("图片保存失败", err);
      }
    },
    [readOnly],
  );

  // 初始化或切换 noteId 时重建 CodeMirror 实例，避免不同笔记共享撤销栈
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;

    setToolbarPos(null);
    isComposingRef.current = false;
    pendingComposingEmitRef.current = false;

    const updateToolbar = (view: EditorView) => {
      if (toolbarTimerRef.current) clearTimeout(toolbarTimerRef.current);
      if (readOnly || isComposingRef.current || view.composing) {
        setToolbarPos(null);
        return;
      }
      const sel = view.state.selection.main;
      if (sel.empty || sel.to - sel.from < 1) {
        setToolbarPos(null);
        return;
      }
      toolbarTimerRef.current = setTimeout(() => {
        if (!viewRef.current) return;
        const currentSel = viewRef.current.state.selection.main;
        if (currentSel.empty) {
          setToolbarPos(null);
          return;
        }
        const fromCoords = viewRef.current.coordsAtPos(currentSel.from);
        const toCoords = viewRef.current.coordsAtPos(currentSel.to);
        if (!fromCoords || !toCoords) {
          setToolbarPos(null);
          return;
        }
        const centerX = (fromCoords.left + toCoords.right) / 2;
        const topY = Math.min(fromCoords.top, toCoords.top) - 44;
        setToolbarPos({
          top: Math.max(50, topY),
          left: Math.min(Math.max(120, centerX), window.innerWidth - 140),
        });
      }, 80);
    };

    const state = EditorState.create({
      doc: initialBody,
      extensions: [
        history(),
        keymap.of([...defaultKeymap, ...historyKeymap]),
        markdown(),
        EditorView.lineWrapping,
        EditorState.readOnly.of(readOnly),
        EditorView.editable.of(!readOnly),
        cmPlaceholder(placeholderText ?? t("editor.placeholder")),
        createLivePreviewExtension(vaultPath, readOnly),
        EditorView.domEventHandlers({
          compositionstart() {
            isComposingRef.current = true;
            setToolbarPos(null);
            return false;
          },
          compositionend(_event, view) {
            isComposingRef.current = false;
            if (pendingComposingEmitRef.current) {
              pendingComposingEmitRef.current = false;
              queueMicrotask(() => {
                if (viewRef.current === view && !isComposingRef.current) {
                  onChangeRef.current(view.state.doc.toString());
                }
              });
            }
            return false;
          },
          paste(event) {
            if (readOnly) return false;
            const items = event.clipboardData?.items;
            if (!items) return false;
            for (const item of Array.from(items)) {
              if (item.type.startsWith("image/")) {
                const file = item.getAsFile();
                if (file) {
                  event.preventDefault();
                  void insertImageFile(file);
                  return true;
                }
              }
            }
            return false;
          },
          drop(event) {
            setDropping(false);
            if (readOnly) return false;
            const files = event.dataTransfer?.files;
            if (!files || files.length === 0) return false;
            const imgFile = Array.from(files).find((f) => f.type.startsWith("image/"));
            if (imgFile) {
              event.preventDefault();
              void insertImageFile(imgFile);
              return true;
            }
            return false;
          },
        }),
        EditorView.updateListener.of((update) => {
          if (update.docChanged && !suppressOnChangeRef.current) {
            // 中文 IME 合成态暂缓触发 onChange，杜绝拼音中间态自动保存落盘
            if (isComposingRef.current || update.view.composing) {
              pendingComposingEmitRef.current = true;
            } else {
              pendingComposingEmitRef.current = false;
              onChangeRef.current(update.state.doc.toString());
            }
          }
          if (update.selectionSet || update.focusChanged) {
            updateToolbar(update.view);
          }
        }),
      ],
    });

    const view = new EditorView({
      state,
      parent: host,
    });
    viewRef.current = view;

    return () => {
      if (toolbarTimerRef.current) clearTimeout(toolbarTimerRef.current);
      view.destroy();
      viewRef.current = null;
    };
    // 仅在切换会话 / 切换读写态 / vaultPath / 语言变更时重建实例
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionKey, readOnly, vaultPath, locale]);

  // 外部（如 File Watcher / AI 会议纪要写回）更改同一篇笔记正文时原地 dispatch，保留撤销栈
  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    const forceSync = externalSyncNonce !== lastExternalSyncRef.current;
    lastExternalSyncRef.current = externalSyncNonce;

    const currentText = view.state.doc.toString();
    if (currentText !== initialBody && (forceSync || !view.hasFocus)) {
      suppressOnChangeRef.current = true;
      try {
        view.dispatch({
          changes: { from: 0, to: currentText.length, insert: initialBody },
        });
      } finally {
        suppressOnChangeRef.current = false;
      }
    }
  }, [initialBody, externalSyncNonce]);

  // 外部要求聚焦编辑器（推迟 1 帧避免与全屏入场动画首帧同步布局测量打架）
  useEffect(() => {
    if (focusNonce > 0 && viewRef.current && !readOnly) {
      const rafId = window.requestAnimationFrame(() => {
        if (viewRef.current && !readOnly) {
          viewRef.current.focus();
        }
      });
      return () => window.cancelAnimationFrame(rafId);
    }
  }, [focusNonce, readOnly]);

  const applyWrap = (prefix: string, suffix = prefix) => {
    const view = viewRef.current;
    if (!view || readOnly) return;
    const { from, to } = view.state.selection.main;
    if (from === to) return;
    const selected = view.state.sliceDoc(from, to);
    const wrapped =
      selected.startsWith(prefix) && selected.endsWith(suffix)
        ? selected.slice(prefix.length, selected.length - suffix.length)
        : `${prefix}${selected}${suffix}`;
    view.dispatch({
      changes: { from, to, insert: wrapped },
      selection: { anchor: from, head: from + wrapped.length },
    });
    view.focus();
  };

  const applyLinePrefix = (prefix: string) => {
    const view = viewRef.current;
    if (!view || readOnly) return;
    const line = view.state.doc.lineAt(view.state.selection.main.from);
    const already = line.text.startsWith(prefix);
    view.dispatch({
      changes: already
        ? { from: line.from, to: line.from + prefix.length, insert: "" }
        : { from: line.from, to: line.from, insert: prefix },
    });
    view.focus();
    setToolbarPos(null);
  };

  return (
    <div
      className="relative min-h-[420px]"
      onDragOver={(e) => {
        if (!readOnly && Array.from(e.dataTransfer.types).includes("Files")) {
          e.preventDefault();
          setDropping(true);
        }
      }}
      onDragLeave={() => setDropping(false)}
    >
      <div ref={hostRef} className="mote-cm-host" />

      {dropping && (
        <div
          className="pointer-events-none fixed inset-0 z-30 flex items-center justify-center bg-[var(--mote-paper)]/65 backdrop-blur-[2px]"
          aria-hidden="true"
        >
          <div className="rounded-xl border border-dashed border-[var(--mote-accent)] bg-[var(--mote-surface)] px-5 py-3 text-sm text-[var(--mote-accent)] shadow-sm">
            {t("editor.dropImageHint")}
          </div>
        </div>
      )}

      {toolbarPos && !readOnly && (
        <div
          className="anim-toolbar-in fixed z-40 flex items-center gap-0.5 rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] px-1.5 py-1 shadow-[var(--mote-shadow-subtle)]"
          style={{ top: toolbarPos.top, left: toolbarPos.left }}
          onMouseDown={(e) => e.preventDefault()}
          role="toolbar"
          aria-label={t("editor.toolbarAria")}
        >
          <ToolbarBtn title={t("editor.bold")} onClick={() => applyWrap("**")}>
            <Bold className="h-3.5 w-3.5" />
          </ToolbarBtn>
          <ToolbarBtn title={t("editor.italic")} onClick={() => applyWrap("*")}>
            <Italic className="h-3.5 w-3.5" />
          </ToolbarBtn>
          <ToolbarBtn title={t("editor.inlineCode")} onClick={() => applyWrap("`")}>
            <Code className="h-3.5 w-3.5" />
          </ToolbarBtn>
          <div className="mx-0.5 h-3.5 w-px bg-[var(--mote-border)]" />
          <ToolbarBtn title={t("editor.todoItem")} onClick={() => applyLinePrefix("- [ ] ")}>
            <CheckSquare className="h-3.5 w-3.5" />
          </ToolbarBtn>
          <ToolbarBtn title={t("editor.quote")} onClick={() => applyLinePrefix("> ")}>
            <Quote className="h-3.5 w-3.5" />
          </ToolbarBtn>
          <ToolbarBtn title={t("editor.link")} onClick={() => applyWrap("[", "](https://)")}>
            <Link2 className="h-3.5 w-3.5" />
          </ToolbarBtn>
        </div>
      )}
    </div>
  );
}

function ToolbarBtn({
  title,
  onClick,
  children,
}: {
  title: string;
  onClick: () => void;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      title={title}
      onClick={onClick}
      className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
    >
      {children}
    </button>
  );
}
