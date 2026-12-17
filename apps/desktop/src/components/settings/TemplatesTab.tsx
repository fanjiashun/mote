import { useEffect, useState } from "react";
import {
  ChevronDown,
  Pencil,
  Plus,
  RotateCcw,
  Sparkles,
  Trash2,
} from "lucide-react";
import { useMoteStore, type SettingsTabId } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import type {
  GlobalConfig,
  MeetingTemplate,
  SaveTemplateInput,
} from "@/types/mote";
import {
  FieldGroup,
  SettingsSection,
  type CommitConfigPatch,
} from "./SettingsShared";

interface TemplatesTabProps {
  config: GlobalConfig;
  commitPatch: CommitConfigPatch;
  onNavigateTab: (tab: SettingsTabId) => void;
  onEditingChange?: (editing: boolean) => void;
}

export function TemplatesTab({
  config,
  commitPatch,
  onNavigateTab,
  onEditingChange,
}: TemplatesTabProps) {
  const { t } = useI18n();
  const templates = useMoteStore((s) => s.templates);
  const saveMeetingTemplate = useMoteStore((s) => s.saveMeetingTemplate);
  const deleteMeetingTemplate = useMoteStore((s) => s.deleteMeetingTemplate);
  const resetBuiltinTemplate = useMoteStore((s) => s.resetBuiltinTemplate);
  const showNotice = useMoteStore((s) => s.showNotice);

  const [editingTemplate, setEditingTemplate] = useState<
    (SaveTemplateInput & { builtin?: boolean }) | null
  >(null);
  const [savingTemplate, setSavingTemplate] = useState(false);
  const [confirmDeleteTplId, setConfirmDeleteTplId] = useState<string | null>(
    null,
  );
  const [resettingTplId, setResettingTplId] = useState<string | null>(null);

  useEffect(() => {
    onEditingChange?.(Boolean(editingTemplate));
    return () => onEditingChange?.(false);
  }, [editingTemplate, onEditingChange]);

  useEffect(() => {
    if (!editingTemplate) return;
    const onKey = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setEditingTemplate(null);
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [editingTemplate]);

  const hasLlmConfigured = Boolean(
    config.llm_base_url?.trim() && config.llm_model?.trim(),
  );

  const handleOpenNewTemplate = () => {
    setConfirmDeleteTplId(null);
    setEditingTemplate({
      id: null,
      name: "",
      category: t("settings.voice.categoryCustom"),
      description: "",
      system_prompt: t("settings.voice.defaultTemplatePrompt"),
      output_structure: t("settings.voice.defaultTemplateStructure"),
      builtin: false,
    });
  };

  const handleEditTemplate = (tpl: MeetingTemplate) => {
    setConfirmDeleteTplId(null);
    setEditingTemplate({
      id: tpl.id,
      name: tpl.name,
      category: tpl.category,
      description: tpl.description,
      system_prompt: tpl.system_prompt,
      output_structure: tpl.output_structure,
      builtin: tpl.builtin,
    });
  };

  const handleSaveTemplateForm = async () => {
    if (!editingTemplate || savingTemplate) return;
    if (!editingTemplate.name.trim()) {
      showNotice(t("settings.voice.templateNameRequired"));
      return;
    }
    setSavingTemplate(true);
    try {
      await saveMeetingTemplate({
        id: editingTemplate.id ?? null,
        name: editingTemplate.name.trim(),
        description: editingTemplate.description.trim(),
        category:
          editingTemplate.category.trim() ||
          t("settings.voice.categoryCustom"),
        system_prompt: editingTemplate.system_prompt,
        output_structure: editingTemplate.output_structure,
      });
      setEditingTemplate(null);
    } catch (err) {
      showNotice(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingTemplate(false);
    }
  };

  const handleResetTemplate = async (id: string) => {
    if (resettingTplId) return;
    setResettingTplId(id);
    try {
      await resetBuiltinTemplate(id);
    } catch (err) {
      showNotice(err instanceof Error ? err.message : String(err));
    } finally {
      setResettingTplId(null);
    }
  };

  const handleDeleteTemplate = async (id: string) => {
    try {
      await deleteMeetingTemplate(id);
      setConfirmDeleteTplId(null);
    } catch (err) {
      showNotice(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <div className="space-y-6">
      {/* 未配置 LLM 时的轻量引导条 */}
      {!hasLlmConfigured && (
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-amber-500/30 bg-amber-500/[0.07] px-4 py-3 text-[12px]">
          <div className="flex items-center gap-2 text-amber-800 dark:text-amber-200">
            <Sparkles className="h-3.5 w-3.5 shrink-0" />
            <span>{t("settings.templates.needLlmBanner")}</span>
          </div>
          <button
            type="button"
            onClick={() => onNavigateTab("ai")}
            className="shrink-0 rounded-lg border border-amber-500/35 bg-[var(--mote-paper)] px-2.5 py-1 text-[11.5px] font-medium text-amber-800 transition-colors hover:bg-amber-500/10 dark:text-amber-200"
          >
            {t("settings.templates.goConfigLlm")}
          </button>
        </div>
      )}

      {/* 默认纪要模板 */}
      <FieldGroup
        label={t("settings.voice.defaultTemplateLabel")}
        hint={t("settings.voice.defaultTemplateHint")}
      >
        <div className="relative max-w-[320px]">
          <select
            aria-label={t("settings.voice.defaultTemplateLabel")}
            value={config.recording_default_template ?? "meeting-standard"}
            onChange={(e) =>
              void commitPatch({ recording_default_template: e.target.value })
            }
            className="w-full appearance-none rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] py-1.5 pl-3 pr-8 text-[12.5px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
          >
            {templates.length > 0 ? (
              templates.map((tpl) => (
                <option key={tpl.id} value={tpl.id}>
                  {tpl.name}
                </option>
              ))
            ) : (
              <option value="meeting-standard">
                {t("settings.voice.standardMeetingTemplate")}
              </option>
            )}
          </select>
          <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--mote-text-muted)]" />
        </div>
      </FieldGroup>

      <div className="h-px bg-[var(--mote-border)]" />

      {/* 模板库管理与编辑 */}
      <SettingsSection
        title={t("settings.voice.templatesHeader")}
        description={t("settings.voice.templatesSub")}
        action={
          !editingTemplate && (
            <button
              type="button"
              onClick={handleOpenNewTemplate}
              className="flex shrink-0 items-center gap-1 rounded-lg bg-[var(--mote-accent)] px-2.5 py-1.5 text-[11.5px] font-medium text-white transition-opacity hover:opacity-90"
            >
              <Plus className="h-3.5 w-3.5" />
              <span>{t("settings.voice.newTemplate")}</span>
            </button>
          )
        }
      >
        {editingTemplate ? (
          <div className="space-y-3 rounded-xl border border-[var(--mote-accent)]/40 bg-[var(--mote-surface)] p-4">
            <div className="flex items-center justify-between">
              <span className="text-[12.5px] font-semibold text-[var(--mote-text)]">
                {editingTemplate.id
                  ? t("settings.voice.editTemplateTitle", {
                      name: editingTemplate.name || editingTemplate.id,
                    })
                  : t("settings.voice.newTemplateTitle")}
              </span>
              <button
                type="button"
                onClick={() => setEditingTemplate(null)}
                className="rounded-md px-2 py-0.5 text-[11.5px] text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
              >
                {t("common.cancel")}
              </button>
            </div>

            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <div className="space-y-1">
                <label className="text-[11px] text-[var(--mote-text-muted)]">
                  {t("settings.voice.templateNameLabel")}
                </label>
                <input
                  type="text"
                  value={editingTemplate.name}
                  onChange={(e) =>
                    setEditingTemplate((prev) =>
                      prev ? { ...prev, name: e.target.value } : prev,
                    )
                  }
                  placeholder={t("settings.voice.templateNamePlaceholder")}
                  className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12.5px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                />
              </div>
              <div className="space-y-1">
                <label className="text-[11px] text-[var(--mote-text-muted)]">
                  {t("settings.voice.templateCategoryLabel")}
                </label>
                <input
                  type="text"
                  value={editingTemplate.category}
                  onChange={(e) =>
                    setEditingTemplate((prev) =>
                      prev ? { ...prev, category: e.target.value } : prev,
                    )
                  }
                  placeholder={t("settings.voice.templateCategoryPlaceholder")}
                  className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12.5px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                />
              </div>
            </div>

            <div className="space-y-1">
              <label className="text-[11px] text-[var(--mote-text-muted)]">
                {t("settings.voice.templateDescLabel")}
              </label>
              <input
                type="text"
                value={editingTemplate.description}
                onChange={(e) =>
                  setEditingTemplate((prev) =>
                    prev ? { ...prev, description: e.target.value } : prev,
                  )
                }
                placeholder={t("settings.voice.templateDescPlaceholder")}
                className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12.5px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
            </div>

            <div className="space-y-1">
              <label className="text-[11px] text-[var(--mote-text-muted)]">
                {t("settings.voice.templatePromptLabel")}
              </label>
              <textarea
                rows={4}
                value={editingTemplate.system_prompt}
                onChange={(e) =>
                  setEditingTemplate((prev) =>
                    prev ? { ...prev, system_prompt: e.target.value } : prev,
                  )
                }
                className="w-full resize-y rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12px] leading-relaxed text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
            </div>

            <div className="space-y-1">
              <label className="text-[11px] text-[var(--mote-text-muted)]">
                {t("settings.voice.templateStructureLabel")}
              </label>
              <textarea
                rows={6}
                value={editingTemplate.output_structure}
                onChange={(e) =>
                  setEditingTemplate((prev) =>
                    prev ? { ...prev, output_structure: e.target.value } : prev,
                  )
                }
                className="w-full resize-y rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 font-mono text-[11.5px] leading-relaxed text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
            </div>

            <div className="flex items-center justify-end gap-2 pt-1">
              <button
                type="button"
                onClick={() => setEditingTemplate(null)}
                className="rounded-lg px-3 py-1.5 text-[12px] text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)]"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                disabled={savingTemplate}
                onClick={() => void handleSaveTemplateForm()}
                className="rounded-lg bg-[var(--mote-accent)] px-3.5 py-1.5 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-55"
              >
                {savingTemplate
                  ? t("common.saving")
                  : t("settings.voice.saveTemplate")}
              </button>
            </div>
          </div>
        ) : (
          <div className="space-y-2">
            {templates.map((tpl) => (
              <div
                key={tpl.id}
                className="rounded-xl border border-[var(--mote-border)] bg-[var(--mote-list)]/45 px-4 py-3 transition-colors hover:bg-[var(--mote-list)]/80"
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="text-[12.5px] font-medium text-[var(--mote-text)]">
                        {tpl.name}
                      </span>
                      <span className="rounded bg-[var(--mote-hover)] px-1.5 py-0.5 text-[10px] text-[var(--mote-text-muted)]">
                        {tpl.category}
                      </span>
                      <span
                        className={`rounded px-1.5 py-0.5 text-[10px] ${
                          tpl.builtin
                            ? "bg-[var(--mote-accent-soft)] text-[var(--mote-accent)]"
                            : "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                        }`}
                      >
                        {tpl.builtin
                          ? t("settings.voice.builtinBadge")
                          : t("settings.voice.categoryCustom")}
                      </span>
                    </div>
                    {tpl.description && (
                      <p className="mt-1 text-[11.5px] leading-relaxed text-[var(--mote-text-secondary)]">
                        {tpl.description}
                      </p>
                    )}
                  </div>

                  <div className="flex shrink-0 items-center gap-1">
                    <button
                      type="button"
                      onClick={() => handleEditTemplate(tpl)}
                      title={t("settings.voice.editTemplateTooltip")}
                      className="flex items-center gap-1 rounded-md px-2 py-1 text-[11px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                    >
                      <Pencil className="h-3 w-3" />
                      <span>{t("common.edit")}</span>
                    </button>

                    {tpl.builtin ? (
                      <button
                        type="button"
                        disabled={resettingTplId === tpl.id}
                        onClick={() => void handleResetTemplate(tpl.id)}
                        title={t("settings.voice.resetDefaultTooltip")}
                        className="flex items-center gap-1 rounded-md px-2 py-1 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-45"
                      >
                        <RotateCcw className="h-3 w-3" />
                        <span>{t("settings.voice.resetDefault")}</span>
                      </button>
                    ) : confirmDeleteTplId === tpl.id ? (
                      <button
                        type="button"
                        onClick={() => void handleDeleteTemplate(tpl.id)}
                        className="rounded-md bg-[var(--mote-danger)] px-2 py-1 text-[11px] text-white"
                      >
                        {t("common.confirmDelete")}
                      </button>
                    ) : (
                      <button
                        type="button"
                        onClick={() => setConfirmDeleteTplId(tpl.id)}
                        title={t("settings.voice.deleteTemplateTooltip")}
                        className="flex items-center gap-1 rounded-md px-2 py-1 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-danger-soft)] hover:text-[var(--mote-danger)]"
                      >
                        <Trash2 className="h-3 w-3" />
                        <span>{t("common.delete")}</span>
                      </button>
                    )}
                  </div>
                </div>
              </div>
            ))}
          </div>
        )}
      </SettingsSection>
    </div>
  );
}
