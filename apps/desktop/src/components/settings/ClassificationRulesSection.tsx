import { useEffect, useMemo, useRef, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  Info,
  Plus,
  Shield,
  Trash2,
} from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import { moteApi } from "@/lib/moteApi";
import type {
  ClassificationRules,
  GlobalConfig,
  KeywordRuleMode,
} from "@/types/mote";
import {
  SettingListCard,
  SettingRow,
  SettingsSection,
  type CommitConfigPatch,
} from "./SettingsShared";

interface ClassificationRulesSectionProps {
  config: GlobalConfig;
  commitPatch: CommitConfigPatch;
}

function ToggleSwitch({
  checked,
  onChange,
}: {
  checked: boolean;
  onChange: () => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      onClick={onChange}
      className={`relative h-5 w-9 shrink-0 rounded-full transition-colors ${
        checked ? "bg-[var(--mote-accent)]" : "bg-[var(--mote-border-strong)]"
      }`}
    >
      <span
        className={`block h-4 w-4 rounded-full bg-white shadow-xs transition-transform duration-150 ${
          checked ? "translate-x-[18px]" : "translate-x-[2px]"
        }`}
      />
    </button>
  );
}

export function ClassificationRulesSection({
  config,
  commitPatch,
}: ClassificationRulesSectionProps) {
  const { t } = useI18n();
  const taxonomy = useMoteStore((s) => s.taxonomy);
  const refreshAll = useMoteStore((s) => s.refreshAll);
  const showNotice = useMoteStore((s) => s.showNotice);

  const [rules, setRules] = useState<ClassificationRules>({
    stream_descriptions: {},
    keyword_rules: [],
  });
  const [loadingRules, setLoadingRules] = useState(true);
  const [savingRules, setSavingRules] = useState(false);

  const [selectedStream, setSelectedStream] = useState("");
  const [descDraft, setDescDraft] = useState("");
  const [markingManual, setMarkingManual] = useState(false);
  const descDirtyRef = useRef(false);
  const selectedStreamRef = useRef("");
  selectedStreamRef.current = selectedStream;

  const [kwInput, setKwInput] = useState("");
  const [kwMode, setKwMode] = useState<KeywordRuleMode>("include");
  const [kwTopic, setKwTopic] = useState("");

  const [showAdvancedPrompt, setShowAdvancedPrompt] = useState(false);
  const [customPrompt, setCustomPrompt] = useState(
    config.custom_classification_prompt ?? "",
  );

  useEffect(() => {
    setCustomPrompt(config.custom_classification_prompt ?? "");
  }, [config.custom_classification_prompt]);

  useEffect(() => {
    let active = true;
    moteApi
      .getClassificationRules()
      .then((res) => {
        if (active) {
          setRules(res);
          const curStream = selectedStreamRef.current;
          if (curStream && !descDirtyRef.current) {
            setDescDraft(res.stream_descriptions[curStream] ?? "");
          }
        }
      })
      .catch(() => {})
      .finally(() => {
        if (active) setLoadingRules(false);
      });
    return () => {
      active = false;
    };
  }, []);

  const allStreamNames = useMemo(() => {
    const names = new Set<string>();
    for (const s of config.pinned_streams ?? []) {
      if (s.trim()) names.add(s.trim());
    }
    for (const item of taxonomy?.active_topics ?? []) {
      names.add(item.name);
    }
    for (const item of taxonomy?.archived_topics ?? []) {
      names.add(item.name);
    }
    for (const k of Object.keys(rules.stream_descriptions)) {
      names.add(k);
    }
    return Array.from(names);
  }, [config.pinned_streams, taxonomy, rules.stream_descriptions]);

  useEffect(() => {
    if (loadingRules) return;
    if (!selectedStream && allStreamNames.length > 0) {
      const first = allStreamNames[0];
      setSelectedStream(first);
      descDirtyRef.current = false;
      setDescDraft(rules.stream_descriptions[first] ?? "");
    }
  }, [loadingRules, allStreamNames, selectedStream, rules.stream_descriptions]);

  const handleSelectStream = (name: string) => {
    setSelectedStream(name);
    descDirtyRef.current = false;
    setDescDraft(rules.stream_descriptions[name] ?? "");
  };

  const persistRules = async (next: ClassificationRules) => {
    setSavingRules(true);
    try {
      const saved = await moteApi.saveClassificationRules(next);
      setRules(saved);
      showNotice(t("rules.savedToast"));
    } catch (err) {
      showNotice(String(err));
    } finally {
      setSavingRules(false);
    }
  };

  const handleSaveDesc = async () => {
    if (savingRules) return;
    const topic = selectedStream.trim();
    if (!topic) return;
    const nextDescs = { ...rules.stream_descriptions };
    const cleanDesc = descDraft.trim();
    if (cleanDesc) {
      nextDescs[topic] = cleanDesc;
    } else {
      delete nextDescs[topic];
    }
    descDirtyRef.current = false;
    await persistRules({ ...rules, stream_descriptions: nextDescs });
  };

  const handleRemoveDesc = async (topic: string) => {
    if (savingRules) return;
    const nextDescs = { ...rules.stream_descriptions };
    delete nextDescs[topic];
    if (topic === selectedStream) {
      descDirtyRef.current = false;
      setDescDraft("");
    }
    await persistRules({ ...rules, stream_descriptions: nextDescs });
  };

  const handleMarkStreamManual = async () => {
    const topic = selectedStream.trim();
    if (!topic || markingManual) return;
    setMarkingManual(true);
    try {
      const res = await moteApi.markStreamSource(topic, "manual");
      await refreshAll(true);
      if (res.updated_notes > 0) {
        showNotice(
          t("rules.markedManualToast", {
            topic: res.topic,
            count: res.updated_notes,
          }),
        );
      } else {
        showNotice(t("rules.markedManualNoneToast", { topic: res.topic }));
      }
    } catch (err) {
      showNotice(String(err));
    } finally {
      setMarkingManual(false);
    }
  };

  const handleAddKeywordRule = async () => {
    if (savingRules) return;
    const kw = kwInput.trim();
    const topic = kwTopic.trim().replace(/^#+/, "").trim();
    if (!kw || !topic) return;
    const kwLower = kw.toLowerCase();
    const topicLower = topic.toLowerCase();
    const exists = rules.keyword_rules.some(
      (r) =>
        r.mode === kwMode &&
        r.keyword.trim().toLowerCase() === kwLower &&
        r.topic.trim().toLowerCase() === topicLower,
    );
    if (exists) {
      setKwInput("");
      setKwTopic("");
      return;
    }
    const nextRules = [
      ...rules.keyword_rules,
      {
        id: `kr-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`,
        keyword: kw,
        topic,
        mode: kwMode,
      },
    ];
    setKwInput("");
    setKwTopic("");
    await persistRules({ ...rules, keyword_rules: nextRules });
  };

  const handleDeleteKeywordRule = async (id: string) => {
    if (savingRules) return;
    const nextRules = rules.keyword_rules.filter((r) => r.id !== id);
    await persistRules({ ...rules, keyword_rules: nextRules });
  };

  const commitCustomPrompt = async () => {
    const next = customPrompt.trim();
    if (next === (config.custom_classification_prompt ?? "").trim()) return;
    await commitPatch({ custom_classification_prompt: next });
  };

  const shortMode = config.short_note_fallback_mode ?? "quick_notes";
  const descEntries = Object.entries(rules.stream_descriptions);

  return (
    <SettingsSection title={t("rules.sectionTitle")}>
      <div className="space-y-4">
        {/* 1. 简明工作原理说明 */}
        <div className="rounded-xl border border-[var(--mote-border)] bg-[var(--mote-paper)]/65 px-4 py-3">
          <div className="flex items-center gap-1.5 text-[12.5px] font-medium text-[var(--mote-text)]">
            <Info className="h-3.5 w-3.5 text-[var(--mote-accent)]" />
            <span>{t("rules.guideTitle")}</span>
          </div>
          <ol className="mt-2 list-decimal space-y-1 pl-4 text-[11.5px] leading-relaxed text-[var(--mote-text-secondary)]">
            <li>{t("rules.guide1")}</li>
            <li>{t("rules.guide2")}</li>
            <li>{t("rules.guide3")}</li>
            <li>{t("rules.guide4")}</li>
            <li>{t("rules.guide5")}</li>
          </ol>
        </div>

        {/* 2. 核心行为开关 */}
        <SettingListCard>
          <SettingRow
            label={t("rules.allowModifyManualTitle")}
            hint={t("rules.allowModifyManualDesc")}
          >
            <ToggleSwitch
              checked={Boolean(config.audit_allow_modify_manual)}
              onChange={() =>
                void commitPatch({
                  audit_allow_modify_manual: !config.audit_allow_modify_manual,
                })
              }
            />
          </SettingRow>

          <SettingRow
            label={t("rules.treatImportedAsManualTitle")}
            hint={t("rules.treatImportedAsManualDesc")}
          >
            <ToggleSwitch
              checked={Boolean(config.audit_treat_imported_as_manual)}
              onChange={() =>
                void commitPatch({
                  audit_treat_imported_as_manual:
                    !config.audit_treat_imported_as_manual,
                })
              }
            />
          </SettingRow>

          <SettingRow
            label={t("rules.autoCreateStreamTitle")}
            hint={t("rules.autoCreateStreamDesc")}
          >
            <ToggleSwitch
              checked={config.auto_create_stream_enabled ?? true}
              onChange={() =>
                void commitPatch({
                  auto_create_stream_enabled: !(
                    config.auto_create_stream_enabled ?? true
                  ),
                })
              }
            />
          </SettingRow>

          <SettingRow
            label={t("rules.splitMixedTitle")}
            hint={t("rules.splitMixedDesc")}
          >
            <ToggleSwitch
              checked={config.audit_split_mixed_streams ?? true}
              onChange={() =>
                void commitPatch({
                  audit_split_mixed_streams: !(
                    config.audit_split_mixed_streams ?? true
                  ),
                })
              }
            />
          </SettingRow>

          <SettingRow
            label={t("rules.shortFallbackTitle")}
            hint={t("rules.shortFallbackDesc")}
            stackOnSmall
          >
            <div className="inline-flex rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] p-0.5 text-[11.5px]">
              <button
                type="button"
                onClick={() =>
                  void commitPatch({ short_note_fallback_mode: "quick_notes" })
                }
                className={`rounded-md px-2.5 py-1 transition-colors ${
                  shortMode !== "uncategorized"
                    ? "bg-[var(--mote-accent)] font-medium text-white"
                    : "text-[var(--mote-text-secondary)] hover:text-[var(--mote-text)]"
                }`}
              >
                {t("rules.shortFallbackQuickNotes")}
              </button>
              <button
                type="button"
                onClick={() =>
                  void commitPatch({ short_note_fallback_mode: "uncategorized" })
                }
                className={`rounded-md px-2.5 py-1 transition-colors ${
                  shortMode === "uncategorized"
                    ? "bg-[var(--mote-accent)] font-medium text-white"
                    : "text-[var(--mote-text-secondary)] hover:text-[var(--mote-text)]"
                }`}
              >
                {t("rules.shortFallbackUncategorized")}
              </button>
            </div>
          </SettingRow>
        </SettingListCard>

        {/* 3. 瀑布流说明 & 按流标记手动来源 */}
        <SettingListCard>
          <div className="space-y-3 px-4 py-3.5">
            <div>
              <div className="text-[13px] font-medium text-[var(--mote-text)]">
                {t("rules.streamDescTitle")}
              </div>
              <p className="mt-0.5 text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
                {t("rules.streamDescHint")}
              </p>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <select
                value={selectedStream}
                onChange={(e) => handleSelectStream(e.target.value)}
                disabled={loadingRules || allStreamNames.length === 0}
                className="min-w-[160px] flex-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              >
                {allStreamNames.length === 0 ? (
                  <option value="">{t("rules.selectStreamPlaceholder")}</option>
                ) : (
                  allStreamNames.map((name) => (
                    <option key={name} value={name}>
                      #{name}
                    </option>
                  ))
                )}
              </select>

              <button
                type="button"
                disabled={!selectedStream || markingManual}
                onClick={() => void handleMarkStreamManual()}
                className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-[var(--mote-border-strong)] px-2.5 py-1.5 text-[11.5px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-50"
              >
                <Shield className="h-3.5 w-3.5 text-[var(--mote-accent)]" />
                <span>{t("rules.markAsManual")}</span>
              </button>
            </div>

            <div className="flex items-center gap-2">
              <input
                type="text"
                value={descDraft}
                onChange={(e) => {
                  descDirtyRef.current = true;
                  setDescDraft(e.target.value);
                }}
                placeholder={t("rules.streamDescPlaceholder")}
                disabled={!selectedStream}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void handleSaveDesc();
                  }
                }}
                className="min-w-0 flex-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-3 py-1.5 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
              <button
                type="button"
                disabled={!selectedStream || savingRules}
                onClick={() => void handleSaveDesc()}
                className="shrink-0 rounded-lg bg-[var(--mote-accent)] px-3 py-1.5 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-50"
              >
                {t("rules.saveDesc")}
              </button>
            </div>

            {descEntries.length > 0 && (
              <div className="space-y-1.5 pt-1">
                {descEntries.map(([topic, desc]) => (
                  <div
                    key={topic}
                    className="flex items-start justify-between gap-2 rounded-lg border border-[var(--mote-border)] bg-[var(--mote-paper)]/50 px-2.5 py-1.5 text-[11.5px]"
                  >
                    <div className="min-w-0">
                      <span className="font-medium text-[var(--mote-accent)]">
                        #{topic}
                      </span>
                      <span className="ml-2 text-[var(--mote-text-secondary)]">
                        {desc}
                      </span>
                    </div>
                    <button
                      type="button"
                      disabled={savingRules}
                      title={t("common.delete")}
                      aria-label={`${t("common.delete")} #${topic}`}
                      onClick={() => void handleRemoveDesc(topic)}
                      className="shrink-0 rounded p-0.5 text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-rose-500 disabled:opacity-45"
                    >
                      <Trash2 className="h-3 w-3" />
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>

          {/* 4. 确定性关键词规则 */}
          <div className="space-y-3 px-4 py-3.5">
            <div>
              <div className="text-[13px] font-medium text-[var(--mote-text)]">
                {t("rules.keywordRulesTitle")}
              </div>
              <p className="mt-0.5 text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
                {t("rules.keywordRulesHint")}
              </p>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <input
                type="text"
                value={kwInput}
                onChange={(e) => setKwInput(e.target.value)}
                placeholder={t("rules.keywordPlaceholder")}
                className="min-w-[130px] flex-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
              <select
                value={kwMode}
                onChange={(e) => setKwMode(e.target.value as KeywordRuleMode)}
                className="rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2 py-1.5 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              >
                <option value="include">{t("rules.modeInclude")}</option>
                <option value="exclude">{t("rules.modeExclude")}</option>
              </select>
              <input
                type="text"
                list="mote-rule-stream-suggestions"
                value={kwTopic}
                onChange={(e) => setKwTopic(e.target.value)}
                placeholder={t("rules.topicPlaceholder")}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void handleAddKeywordRule();
                  }
                }}
                className="min-w-[130px] flex-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1.5 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
              <datalist id="mote-rule-stream-suggestions">
                {allStreamNames.map((n) => (
                  <option key={n} value={n} />
                ))}
              </datalist>
              <button
                type="button"
                disabled={!kwInput.trim() || !kwTopic.trim() || savingRules}
                onClick={() => void handleAddKeywordRule()}
                className="inline-flex shrink-0 items-center gap-1 rounded-lg bg-[var(--mote-accent)] px-2.5 py-1.5 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-50"
              >
                <Plus className="h-3.5 w-3.5" />
                <span>{t("rules.addRule")}</span>
              </button>
            </div>

            {rules.keyword_rules.length > 0 && (
              <div className="space-y-1.5 pt-1">
                {rules.keyword_rules.map((r) => (
                  <div
                    key={r.id}
                    className="flex items-center justify-between gap-2 rounded-lg border border-[var(--mote-border)] bg-[var(--mote-paper)]/50 px-2.5 py-1.5 text-[11.5px]"
                  >
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="rounded bg-[var(--mote-hover)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--mote-text)]">
                        {r.keyword}
                      </span>
                      <span
                        className={`rounded px-1.5 py-0.5 text-[10.5px] font-medium ${
                          r.mode === "include"
                            ? "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                            : "bg-rose-500/10 text-rose-700 dark:text-rose-300"
                        }`}
                      >
                        {r.mode === "include"
                          ? t("rules.modeInclude")
                          : t("rules.modeExclude")}
                      </span>
                      <span className="font-medium text-[var(--mote-accent)]">
                        #{r.topic}
                      </span>
                    </div>
                    <button
                      type="button"
                      disabled={savingRules}
                      title={t("common.delete")}
                      aria-label={`${t("common.delete")} ${r.keyword}`}
                      onClick={() => void handleDeleteKeywordRule(r.id)}
                      className="shrink-0 rounded p-0.5 text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-rose-500 disabled:opacity-45"
                    >
                      <Trash2 className="h-3 w-3" />
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>

          {/* 5. 高级自定义偏好指令（折叠区） */}
          <div className="px-4 py-3">
            <button
              type="button"
              onClick={() => setShowAdvancedPrompt((v) => !v)}
              className="flex w-full items-center justify-between text-left text-[12px] font-medium text-[var(--mote-text-secondary)] hover:text-[var(--mote-text)]"
            >
              <span>{t("rules.advancedPromptTitle")}</span>
              {showAdvancedPrompt ? (
                <ChevronDown className="h-3.5 w-3.5" />
              ) : (
                <ChevronRight className="h-3.5 w-3.5" />
              )}
            </button>
            {showAdvancedPrompt && (
              <textarea
                rows={3}
                value={customPrompt}
                onChange={(e) => setCustomPrompt(e.target.value)}
                onBlur={() => void commitCustomPrompt()}
                placeholder={t("rules.advancedPromptPlaceholder")}
                className="mt-2 w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-3 py-2 text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
            )}
          </div>
        </SettingListCard>
      </div>
    </SettingsSection>
  );
}
