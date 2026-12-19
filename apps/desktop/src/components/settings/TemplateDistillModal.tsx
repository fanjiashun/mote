import { useEffect, useRef, useState } from "react";
import {
  ChevronDown,
  Eye,
  FileSpreadsheet,
  FileText,
  FileUp,
  Loader2,
  Pencil,
  Sparkles,
  Upload,
  Wand2,
  X,
} from "lucide-react";
import { DocxLayoutPreview } from "./DocxLayoutPreview";
import { SafeMarkdownPreview } from "@/components/stream/SafeMarkdownPreview";
import { useI18n } from "@/i18n";
import { fileToBase64, isImeComposing } from "@/lib/ime";
import { moteApi } from "@/lib/moteApi";
import { useMoteStore } from "@/store/useMoteStore";
import type {
  DistilledTemplateDraft,
  DocxTemplateLayout,
  SaveTemplateInput,
  WritingStyleItem,
} from "@/types/mote";

interface TemplateDistillModalProps {
  open: boolean;
  writingStyles: WritingStyleItem[];
  hasLlmConfigured: boolean;
  onClose: () => void;
  onSaved: (name: string) => void;
}

const ACCEPTED_EXTENSIONS = ".docx,.pdf,.md,.markdown,.txt";
const ALLOWED_SAMPLE_EXTS = new Set([".docx", ".pdf", ".md", ".markdown", ".txt"]);
const BINARY_SAMPLE_MAX_BYTES = 15 * 1024 * 1024;
const TEXT_SAMPLE_MAX_BYTES = 5 * 1024 * 1024;

function validateSampleFile(file: File): string | null {
  const lower = file.name.toLowerCase();
  const dotIdx = lower.lastIndexOf(".");
  const ext = dotIdx >= 0 ? lower.slice(dotIdx) : "";
  if (!ALLOWED_SAMPLE_EXTS.has(ext)) {
    return "不支持该文件格式，请上传 .docx、.pdf、.md、.markdown 或 .txt 文件";
  }
  const isBinaryDoc = ext === ".docx" || ext === ".pdf";
  const maxBytes = isBinaryDoc ? BINARY_SAMPLE_MAX_BYTES : TEXT_SAMPLE_MAX_BYTES;
  if (file.size > maxBytes) {
    return isBinaryDoc
      ? "Word / PDF 样例文件大小不能超过 15 MB"
      : "Markdown / 纯文本样例文件大小不能超过 5 MB";
  }
  return null;
}

export function TemplateDistillModal({
  open,
  writingStyles,
  hasLlmConfigured,
  onClose,
  onSaved,
}: TemplateDistillModalProps) {
  const { t } = useI18n();
  const vaultPath = useMoteStore((s) => s.vaultPath);
  const saveMeetingTemplate = useMoteStore((s) => s.saveMeetingTemplate);
  const showNotice = useMoteStore((s) => s.showNotice);

  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const parseSeqRef = useRef(0);
  const distillSeqRef = useRef(0);

  const [fileName, setFileName] = useState<string | null>(null);
  const [fileFormat, setFileFormat] = useState<string | null>(null);
  const [sampleText, setSampleText] = useState("");
  const [sampleHeader, setSampleHeader] = useState<string | null>(null);
  const [sampleFooter, setSampleFooter] = useState<string | null>(null);
  const [docxBase64, setDocxBase64] = useState<string | null>(null);
  const [sampleDocxLayout, setSampleDocxLayout] =
    useState<DocxTemplateLayout | null>(null);
  const [parsingFile, setParsingFile] = useState(false);
  const [dragging, setDragging] = useState(false);

  const [distilling, setDistilling] = useState(false);
  const [draft, setDraft] = useState<DistilledTemplateDraft | null>(null);
  // 蒸馏完成后默认优先展示「样式预览」（若原文档是 Word 表格则原样预览原 Word 表格），可一键切回「编辑骨架」微调
  const [rightTab, setRightTab] = useState<"preview" | "edit">("preview");
  const [previewMode, setPreviewMode] = useState<"docx" | "note">("docx");
  const [saving, setSaving] = useState(false);

  // 弹窗关闭时作废在途异步任务并释放大内存状态（如 docxBase64）
  useEffect(() => {
    if (open) return;
    parseSeqRef.current += 1;
    distillSeqRef.current += 1;
    setFileName(null);
    setFileFormat(null);
    setSampleText("");
    setSampleHeader(null);
    setSampleFooter(null);
    setDocxBase64(null);
    setSampleDocxLayout(null);
    setParsingFile(false);
    setDragging(false);
    setDistilling(false);
    setDraft(null);
    setRightTab("preview");
    setPreviewMode("docx");
    setSaving(false);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [open, onClose]);

  if (!open) return null;

  const handleFileSelected = async (file: File) => {
    if (parsingFile) return;
    const validationErr = validateSampleFile(file);
    if (validationErr) {
      showNotice(validationErr);
      if (fileInputRef.current) {
        fileInputRef.current.value = "";
      }
      return;
    }
    const seq = ++parseSeqRef.current;
    setParsingFile(true);
    try {
      const base64Data = await fileToBase64(file);
      if (parseSeqRef.current !== seq) return;
      const res = await moteApi.extractSampleDocumentText({
        filename: file.name,
        base64Data,
      });
      if (parseSeqRef.current !== seq) return;
      setFileName(res.file_name);
      setFileFormat(res.format);
      setSampleText(res.text);
      setSampleHeader(res.header_text ?? null);
      setSampleFooter(res.footer_text ?? null);
      const hasDocxTables = Boolean(
        res.format.toLowerCase() === "docx" && res.docx_layout?.has_tables,
      );
      setDocxBase64(hasDocxTables ? base64Data : null);
      setSampleDocxLayout(hasDocxTables ? res.docx_layout ?? null : null);
      setPreviewMode(hasDocxTables ? "docx" : "note");
    } catch (err) {
      if (parseSeqRef.current === seq) {
        showNotice(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (parseSeqRef.current === seq) {
        setParsingFile(false);
      }
      if (fileInputRef.current) {
        fileInputRef.current.value = "";
      }
    }
  };

  const handleRunDistill = async () => {
    const trimmed = sampleText.trim();
    if (!trimmed) {
      showNotice(t("settings.distill.needSample"));
      return;
    }
    const seq = ++distillSeqRef.current;
    setDistilling(true);
    try {
      const result = await moteApi.distillTemplateFromSample({
        sampleText: trimmed,
        filenameHint: fileName,
        headerText: sampleHeader,
        footerText: sampleFooter,
        docxLayout: sampleDocxLayout,
      });
      if (distillSeqRef.current !== seq) return;
      setDraft(result);
      setRightTab("preview");
      setPreviewMode(
        result.docx_layout?.has_tables || sampleDocxLayout?.has_tables
          ? "docx"
          : "note",
      );
    } catch (err) {
      if (distillSeqRef.current === seq) {
        showNotice(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (distillSeqRef.current === seq) {
        setDistilling(false);
      }
    }
  };

  const handleSaveTemplate = async () => {
    if (!draft) return;
    const name = draft.name.trim();
    const systemPrompt = draft.system_prompt.trim();
    const outputStructure = draft.output_structure.trim();
    if (!name) {
      showNotice(t("settings.voice.templateNameRequired"));
      return;
    }
    if (!outputStructure) {
      showNotice("请填写输出结构骨架（Markdown）");
      return;
    }
    if (!systemPrompt) {
      showNotice("请填写 System Prompt（角色设定与提炼要求）");
      return;
    }
    setSaving(true);
    try {
      const activeLayout = draft.docx_layout?.has_tables
        ? draft.docx_layout
        : sampleDocxLayout?.has_tables
          ? sampleDocxLayout
          : null;
      const payload: SaveTemplateInput = {
        name,
        category: draft.category.trim() || t("settings.voice.categoryCustom"),
        description: draft.description.trim(),
        default_style: draft.default_style || null,
        header_text: draft.header_text?.trim() || null,
        footer_text: draft.footer_text?.trim() || null,
        docx_template_base64: activeLayout ? docxBase64 : null,
        docx_layout: activeLayout,
        system_prompt: systemPrompt,
        output_structure: outputStructure,
      };
      const saved = await saveMeetingTemplate(payload);
      onSaved(saved.name);
      setFileName(null);
      setFileFormat(null);
      setSampleText("");
      setSampleHeader(null);
      setSampleFooter(null);
      setDocxBase64(null);
      setSampleDocxLayout(null);
      setDraft(null);
      onClose();
    } catch (err) {
      showNotice(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/35 p-4 backdrop-blur-[2px]"
    >
      <div className="anim-qc-enter flex h-[86vh] w-full max-w-[1200px] flex-col overflow-hidden rounded-2xl border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] shadow-[var(--mote-shadow-float)]">
        {/* 顶栏 */}
        <header className="flex shrink-0 items-center justify-between gap-4 border-b border-[var(--mote-border)] px-5 py-3.5">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <Wand2 className="h-4 w-4 shrink-0 text-[var(--mote-accent)]" />
              <h2 className="truncate text-[14.5px] font-semibold text-[var(--mote-text)]">
                {t("settings.distill.modalTitle")}
              </h2>
            </div>
            <p className="mt-0.5 text-[11.5px] text-[var(--mote-text-muted)]">
              {t("settings.distill.modalSubtitle")}
            </p>
          </div>

          <button
            type="button"
            onClick={onClose}
            aria-label={t("common.close")}
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <X className="h-4 w-4" />
          </button>
        </header>

        {/* 主体左右双栏 */}
        <div className="grid min-h-0 flex-1 grid-cols-1 divide-y divide-[var(--mote-border)] lg:grid-cols-2 lg:divide-x lg:divide-y-0">
          {/* 左栏：上传 / 粘贴样例文档 */}
          <section className="flex min-h-0 flex-col bg-[var(--mote-list)]/25 p-4">
            <div className="mb-2.5 flex items-center justify-between gap-2">
              <span className="text-[12px] font-semibold text-[var(--mote-text)]">
                {t("settings.distill.leftTitle")}
              </span>
              {sampleText.trim().length > 0 && (
                <div className="flex items-center gap-2 text-[11px] text-[var(--mote-text-muted)]">
                  <span>
                    {t("settings.distill.charCount", {
                      count: String(sampleText.trim().length),
                    })}
                  </span>
                  <button
                    type="button"
                    onClick={() => {
                      parseSeqRef.current += 1;
                      distillSeqRef.current += 1;
                      setParsingFile(false);
                      setDistilling(false);
                      setFileName(null);
                      setFileFormat(null);
                      setSampleText("");
                      setSampleHeader(null);
                      setSampleFooter(null);
                      setDocxBase64(null);
                      setSampleDocxLayout(null);
                    }}
                    className="rounded px-1.5 py-0.5 text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                  >
                    {t("settings.distill.clearSample")}
                  </button>
                </div>
              )}
            </div>

            {/* 拖拽 / 点击上传区 */}
            <input
              ref={fileInputRef}
              type="file"
              accept={ACCEPTED_EXTENSIONS}
              disabled={parsingFile}
              className="hidden"
              onChange={(e) => {
                const file = e.target.files?.[0];
                if (file) void handleFileSelected(file);
              }}
            />

            <div
              onDragOver={(e) => {
                e.preventDefault();
                if (!parsingFile) {
                  setDragging(true);
                }
              }}
              onDragLeave={() => setDragging(false)}
              onDrop={(e) => {
                e.preventDefault();
                setDragging(false);
                if (parsingFile) return;
                const file = e.dataTransfer.files?.[0];
                if (file) void handleFileSelected(file);
              }}
              onClick={() => {
                if (!parsingFile) fileInputRef.current?.click();
              }}
              role="button"
              aria-disabled={parsingFile}
              tabIndex={parsingFile ? -1 : 0}
              onKeyDown={(e) => {
                if (parsingFile) return;
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  fileInputRef.current?.click();
                }
              }}
              className={`mb-2.5 flex shrink-0 items-center justify-between gap-3 rounded-xl border border-dashed px-3.5 py-2.5 transition-colors ${
                parsingFile
                  ? "cursor-wait border-[var(--mote-border)] bg-[var(--mote-card-fresh)]/60 opacity-65"
                  : dragging
                    ? "cursor-pointer border-[var(--mote-accent)] bg-[var(--mote-accent-soft)]/50"
                    : fileName
                      ? "cursor-pointer border-[var(--mote-border-strong)] bg-[var(--mote-card-fresh)] hover:border-[var(--mote-accent)]/60"
                      : "cursor-pointer border-[var(--mote-border-strong)] bg-[var(--mote-card-fresh)]/75 hover:border-[var(--mote-accent)]/60 hover:bg-[var(--mote-card-fresh)]"
              }`}
            >
              <div className="flex min-w-0 items-center gap-2.5">
                {parsingFile ? (
                  <Loader2 className="h-4 w-4 shrink-0 animate-spin text-[var(--mote-accent)]" />
                ) : fileName ? (
                  <FileText className="h-4 w-4 shrink-0 text-[var(--mote-accent)]" />
                ) : (
                  <FileUp className="h-4 w-4 shrink-0 text-[var(--mote-text-muted)]" />
                )}
                <div className="min-w-0">
                  <div className="truncate text-[12px] font-medium text-[var(--mote-text)]">
                    {parsingFile
                      ? t("settings.distill.parsingFile")
                      : fileName
                        ? fileName
                        : t("settings.distill.dropHint")}
                  </div>
                  <div className="mt-0.5 truncate text-[10.5px] text-[var(--mote-text-muted)]">
                    {fileName && fileFormat
                      ? `${fileFormat.toUpperCase()} · ${t("settings.distill.supportedFormats")}`
                      : t("settings.distill.supportedFormats")}
                  </div>
                </div>
              </div>

              <span className="inline-flex shrink-0 items-center gap-1 rounded-md border border-[var(--mote-border)] bg-[var(--mote-paper)] px-2 py-1 text-[11px] text-[var(--mote-text-secondary)]">
                <Upload className="h-3 w-3" />
                <span>
                  {fileName
                    ? t("settings.distill.replaceFile")
                    : t("settings.distill.openButton")}
                </span>
              </span>
            </div>

            {/* 若从原 Word 中识别出原版表格母版或页眉/页脚，显式呈现给用户确认 */}
            {(sampleDocxLayout?.has_tables || sampleHeader || sampleFooter) && (
              <div className="mb-2.5 shrink-0 space-y-1 rounded-xl border border-[var(--mote-accent)]/25 bg-[var(--mote-accent-soft)]/35 px-3 py-2 text-[11px]">
                {sampleDocxLayout?.has_tables ? (
                  <>
                    <div className="flex items-center gap-1.5 font-medium text-[var(--mote-accent)]">
                      <FileSpreadsheet className="h-3.5 w-3.5 shrink-0" />
                      <span>{t("settings.distill.docxMasterDetected")}</span>
                    </div>
                    <div className="text-[10.5px] leading-snug text-[var(--mote-text-secondary)]">
                      {t("settings.distill.docxMasterExplain")}
                    </div>
                  </>
                ) : (
                  <div className="font-medium text-[var(--mote-accent)]">
                    {t("settings.distill.detectedChrome")}
                  </div>
                )}
                {sampleHeader && (
                  <div className="truncate text-[var(--mote-text-secondary)]">
                    <span className="text-[var(--mote-text-muted)]">页眉：</span>
                    {sampleHeader}
                  </div>
                )}
                {sampleFooter && (
                  <div className="truncate text-[var(--mote-text-secondary)]">
                    <span className="text-[var(--mote-text-muted)]">页脚：</span>
                    {sampleFooter}
                  </div>
                )}
              </div>
            )}

            {/* 样例原文预览/直接粘贴区 */}
            <textarea
              value={sampleText}
              onChange={(e) => setSampleText(e.target.value)}
              placeholder={t("settings.distill.sampleTextareaPlaceholder")}
              className="mote-scroll min-h-0 flex-1 resize-none rounded-xl border border-[var(--mote-border)] bg-[var(--mote-card-fresh)] p-3 text-[12px] leading-relaxed text-[var(--mote-text)] outline-none placeholder:text-[var(--mote-text-muted)]/60 focus:border-[var(--mote-accent)]"
            />

            <div className="mt-3 flex items-center justify-between gap-3">
              {!hasLlmConfigured ? (
                <span className="text-[11px] leading-snug text-amber-700 dark:text-amber-300">
                  {t("settings.distill.heuristicNotice")}
                </span>
              ) : (
                <span className="text-[11px] text-[var(--mote-text-muted)]">
                  {t("settings.distill.emptyRightTitle")}
                </span>
              )}

              <button
                type="button"
                disabled={distilling || parsingFile || !sampleText.trim()}
                onClick={() => void handleRunDistill()}
                className="inline-flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--mote-accent)] px-3.5 py-2 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-45"
              >
                {distilling ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Sparkles className="h-3.5 w-3.5" />
                )}
                <span>
                  {distilling
                    ? t("settings.distill.running")
                    : draft
                      ? t("settings.distill.rerunButton")
                      : t("settings.distill.runButton")}
                </span>
              </button>
            </div>
          </section>

          {/* 右栏：蒸馏出的模板样张预览 & 手动微调 */}
          <section className="flex min-h-0 flex-col bg-[var(--mote-card-fresh)] p-4">
            <div className="mb-2.5 flex items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <span className="text-[12px] font-semibold text-[var(--mote-text)]">
                  {t("settings.distill.rightTitle")}
                </span>
                {draft && (
                  <span
                    className={`rounded px-1.5 py-0.5 text-[10px] font-medium ${
                      draft.used_llm
                        ? "bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]"
                        : "bg-amber-500/12 text-amber-700 dark:text-amber-300"
                    }`}
                  >
                    {draft.used_llm
                      ? t("settings.distill.llmDoneBadge")
                      : t("settings.distill.ruleDoneBadge")}
                  </span>
                )}
              </div>

              {draft && (
                <div className="inline-flex items-center rounded-lg border border-[var(--mote-border)] bg-[var(--mote-list)]/65 p-0.5 text-[11px]">
                  <button
                    type="button"
                    onClick={() => setRightTab("preview")}
                    className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 transition-colors ${
                      rightTab === "preview"
                        ? "bg-[var(--mote-card-fresh)] font-medium text-[var(--mote-accent)] shadow-xs"
                        : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                    }`}
                  >
                    <Eye className="h-3 w-3" />
                    <span>{t("settings.distill.tabPreview")}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => setRightTab("edit")}
                    className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 transition-colors ${
                      rightTab === "edit"
                        ? "bg-[var(--mote-card-fresh)] font-medium text-[var(--mote-text)] shadow-xs"
                        : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                    }`}
                  >
                    <Pencil className="h-3 w-3" />
                    <span>{t("settings.distill.tabEdit")}</span>
                  </button>
                </div>
              )}
            </div>

            {!draft ? (
              <div className="flex flex-1 flex-col items-center justify-center rounded-xl border border-dashed border-[var(--mote-border)] bg-[var(--mote-list)]/20 px-8 text-center">
                {distilling ? (
                  <>
                    <Loader2 className="mb-3 h-7 w-7 animate-spin text-[var(--mote-accent)]" />
                    <div className="text-[13px] font-medium text-[var(--mote-text)]">
                      {t("settings.distill.running")}
                    </div>
                  </>
                ) : (
                  <>
                    <Wand2 className="mb-3 h-7 w-7 text-[var(--mote-text-muted)]/60" />
                    <div className="text-[13px] font-medium text-[var(--mote-text)]">
                      {t("settings.distill.emptyRightTitle")}
                    </div>
                    <p className="mt-1.5 max-w-sm text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
                      {t("settings.distill.emptyRightDesc")}
                    </p>
                  </>
                )}
              </div>
            ) : (
              <div className="mote-scroll min-h-0 flex-1 space-y-3 overflow-y-auto pr-1">
                {/* 模板基础属性行（预览和编辑两种视图都随时可调） */}
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
                  <div className="space-y-1 sm:col-span-2">
                    <label className="text-[11px] text-[var(--mote-text-muted)]">
                      {t("settings.voice.templateNameLabel")}
                    </label>
                    <input
                      type="text"
                      value={draft.name}
                      onChange={(e) =>
                        setDraft((prev) =>
                          prev ? { ...prev, name: e.target.value } : prev,
                        )
                      }
                      className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12.5px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                    />
                  </div>
                  <div className="space-y-1">
                    <label className="text-[11px] text-[var(--mote-text-muted)]">
                      {t("settings.voice.templateCategoryLabel")}
                    </label>
                    <input
                      type="text"
                      value={draft.category}
                      onChange={(e) =>
                        setDraft((prev) =>
                          prev ? { ...prev, category: e.target.value } : prev,
                        )
                      }
                      className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12.5px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                    />
                  </div>
                </div>

                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-3">
                  <div className="space-y-1 sm:col-span-2">
                    <label className="text-[11px] text-[var(--mote-text-muted)]">
                      {t("settings.voice.templateDescLabel")}
                    </label>
                    <input
                      type="text"
                      value={draft.description}
                      onChange={(e) =>
                        setDraft((prev) =>
                          prev ? { ...prev, description: e.target.value } : prev,
                        )
                      }
                      className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                    />
                  </div>
                  <div className="space-y-1">
                    <label className="text-[11px] text-[var(--mote-text-muted)]">
                      {t("settings.voice.templateStyleLabel")}
                    </label>
                    <div className="relative">
                      <select
                        value={draft.default_style ?? ""}
                        onChange={(e) =>
                          setDraft((prev) =>
                            prev
                              ? { ...prev, default_style: e.target.value || null }
                              : prev,
                          )
                        }
                        className="w-full appearance-none rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] py-1.5 pl-2.5 pr-7 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                      >
                        <option value="">
                          {t("settings.voice.templateStyleFollowGlobal")}
                        </option>
                        {writingStyles.map((st) => (
                          <option key={st.id} value={st.id}>
                            {st.name}
                          </option>
                        ))}
                      </select>
                      <ChevronDown className="pointer-events-none absolute right-2 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--mote-text-muted)]" />
                    </div>
                  </div>
                </div>

                {rightTab === "preview" ? (
                  /* 样式预览：若来自含表格的 Word 文档，默认 100% 原样预览原 Word 表格母版，同时可切看平时笔记分段样式 */
                  (() => {
                    const effectiveLayout = draft.docx_layout?.has_tables
                      ? draft.docx_layout
                      : sampleDocxLayout?.has_tables
                        ? sampleDocxLayout
                        : null;
                    const showingDocx = Boolean(
                      effectiveLayout && previewMode === "docx",
                    );
                    return (
                      <div className="space-y-2">
                        <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-[var(--mote-text-muted)]">
                          {effectiveLayout ? (
                            <div className="inline-flex items-center rounded-md border border-[var(--mote-border)] bg-[var(--mote-list)]/60 p-0.5 text-[10.5px]">
                              <button
                                type="button"
                                onClick={() => setPreviewMode("docx")}
                                className={`rounded px-2 py-0.5 transition-colors ${
                                  showingDocx
                                    ? "bg-[var(--mote-card-fresh)] font-medium text-[var(--mote-accent)] shadow-xs"
                                    : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                                }`}
                              >
                                {t("settings.distill.previewWordTable")}
                              </button>
                              <button
                                type="button"
                                onClick={() => setPreviewMode("note")}
                                className={`rounded px-2 py-0.5 transition-colors ${
                                  !showingDocx
                                    ? "bg-[var(--mote-card-fresh)] font-medium text-[var(--mote-accent)] shadow-xs"
                                    : "text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                                }`}
                              >
                                {t("settings.distill.previewNoteMarkdown")}
                              </button>
                            </div>
                          ) : (
                            <span>{t("settings.distill.previewPaperBadge")}</span>
                          )}
                          <button
                            type="button"
                            onClick={() => setRightTab("edit")}
                            className="text-[var(--mote-accent)] hover:underline"
                          >
                            {t("settings.distill.tabEdit")} →
                          </button>
                        </div>

                        {showingDocx && effectiveLayout ? (
                          <DocxLayoutPreview
                            layout={effectiveLayout}
                            markdownBody={draft.output_structure}
                            vaultPath={vaultPath}
                            headerOverride={draft.header_text}
                            footerOverride={draft.footer_text}
                          />
                        ) : (
                          <div className="overflow-hidden rounded-xl border border-[var(--mote-border-strong)]/80 bg-[var(--mote-paper)] shadow-[0_2px_10px_rgba(0,0,0,0.04)]">
                            {/* 模拟 Word 页眉 */}
                            {draft.header_text?.trim() && (
                              <div className="border-b border-[var(--mote-border)]/70 bg-[var(--mote-list)]/45 px-5 py-2 text-right text-[11px] text-[var(--mote-text-muted)]">
                                {draft.header_text.trim()}
                              </div>
                            )}

                            {/* 纸张正文 */}
                            <div className="px-5 py-4">
                              {!draft.output_structure.trimStart().startsWith("# ") && (
                                <div className="mb-3 border-b border-[var(--mote-border)] pb-2 text-[17px] font-semibold tracking-tight text-[var(--mote-text)]">
                                  {draft.name || t("settings.distill.modalTitle")}
                                </div>
                              )}
                              <SafeMarkdownPreview
                                body={draft.output_structure}
                                vaultPath={vaultPath}
                                readOnly
                                templatePreview
                              />
                            </div>

                            {/* 模拟 Word 页脚 */}
                            {draft.footer_text?.trim() && (
                              <div className="border-t border-[var(--mote-border)]/70 bg-[var(--mote-list)]/45 px-5 py-2 text-center text-[11px] text-[var(--mote-text-muted)]">
                                {draft.footer_text.trim()}
                              </div>
                            )}
                          </div>
                        )}
                      </div>
                    );
                  })()
                ) : (
                  /* 手动微调源码与页眉/页脚/System Prompt */
                  <>
                    <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                      <div className="space-y-1">
                        <label className="text-[11px] text-[var(--mote-text-muted)]">
                          {t("settings.distill.headerLabel")}
                        </label>
                        <input
                          type="text"
                          value={draft.header_text ?? ""}
                          onChange={(e) =>
                            setDraft((prev) =>
                              prev
                                ? { ...prev, header_text: e.target.value || null }
                                : prev,
                            )
                          }
                          placeholder={t("settings.distill.headerPlaceholder")}
                          className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                        />
                      </div>
                      <div className="space-y-1">
                        <label className="text-[11px] text-[var(--mote-text-muted)]">
                          {t("settings.distill.footerLabel")}
                        </label>
                        <input
                          type="text"
                          value={draft.footer_text ?? ""}
                          onChange={(e) =>
                            setDraft((prev) =>
                              prev
                                ? { ...prev, footer_text: e.target.value || null }
                                : prev,
                            )
                          }
                          placeholder={t("settings.distill.footerPlaceholder")}
                          className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                        />
                      </div>
                    </div>

                    <div className="space-y-1">
                      <label className="text-[11px] text-[var(--mote-text-muted)]">
                        {t("settings.voice.templateStructureLabel")}
                      </label>
                      <textarea
                        rows={10}
                        value={draft.output_structure}
                        onChange={(e) =>
                          setDraft((prev) =>
                            prev
                              ? { ...prev, output_structure: e.target.value }
                              : prev,
                          )
                        }
                        className="w-full resize-y rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-2 font-mono text-[11.5px] leading-relaxed text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                      />
                    </div>

                    <div className="space-y-1">
                      <label className="text-[11px] text-[var(--mote-text-muted)]">
                        {t("settings.voice.templatePromptLabel")}
                      </label>
                      <textarea
                        rows={4}
                        value={draft.system_prompt}
                        onChange={(e) =>
                          setDraft((prev) =>
                            prev ? { ...prev, system_prompt: e.target.value } : prev,
                          )
                        }
                        className="w-full resize-y rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12px] leading-relaxed text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                      />
                    </div>
                  </>
                )}
              </div>
            )}

            <div className="mt-3 flex shrink-0 items-center justify-end gap-2 border-t border-[var(--mote-border)] pt-3">
              <button
                type="button"
                onClick={onClose}
                className="rounded-lg px-3 py-1.5 text-[12px] text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)]"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                disabled={!draft || saving}
                onClick={() => void handleSaveTemplate()}
                className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--mote-accent)] px-4 py-1.5 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-45"
              >
                {saving && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
                <span>
                  {saving
                    ? t("common.saving")
                    : t("settings.distill.saveAsTemplate")}
                </span>
              </button>
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}
