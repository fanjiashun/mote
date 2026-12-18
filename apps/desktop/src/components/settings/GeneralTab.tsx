import { useEffect, useState } from "react";
import { ChevronDown } from "lucide-react";
import { useI18n, type LanguagePreference } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import type { GlobalConfig, ThemePreference } from "@/types/mote";
import {
  SettingListCard,
  SettingRow,
  SettingsSection,
  type CommitConfigPatch,
} from "./SettingsShared";

interface GeneralTabProps {
  config: GlobalConfig;
  commitPatch: CommitConfigPatch;
}

export function GeneralTab({ config, commitPatch }: GeneralTabProps) {
  const { t, language, setLanguage } = useI18n();

  const [quickCapture, setQuickCapture] = useState(
    config.quick_capture_shortcut ?? "Alt+Space",
  );
  const [quickSearch, setQuickSearch] = useState(
    config.quick_search_shortcut ?? "",
  );
  const effectiveStreamLimit = Math.min(20, Math.max(1, config.sidebar_stream_limit ?? 8));
  const [streamLimitDraft, setStreamLimitDraft] = useState(String(effectiveStreamLimit));
  const [shortcutsExpanded, setShortcutsExpanded] = useState(false);

  useEffect(() => {
    setQuickCapture(config.quick_capture_shortcut ?? "Alt+Space");
  }, [config.quick_capture_shortcut]);

  useEffect(() => {
    setQuickSearch(config.quick_search_shortcut ?? "");
  }, [config.quick_search_shortcut]);

  useEffect(() => {
    setStreamLimitDraft(String(effectiveStreamLimit));
  }, [effectiveStreamLimit]);

  const commitStreamLimit = async (rawValue: number | string) => {
    const num = typeof rawValue === "number" ? rawValue : Number(rawValue);
    const parsed = Math.min(20, Math.max(1, Math.round(Number.isFinite(num) && num > 0 ? num : 8)));
    setStreamLimitDraft(String(parsed));
    if (parsed === effectiveStreamLimit) return;
    const ok = await commitPatch({ sidebar_stream_limit: parsed });
    if (!ok) {
      setStreamLimitDraft(String(effectiveStreamLimit));
    }
  };

  const commitQuickCapture = async () => {
    const next = quickCapture.trim() || "Alt+Space";
    if (next === (config.quick_capture_shortcut ?? "Alt+Space")) {
      setQuickCapture(next);
      return;
    }
    const ok = await commitPatch({ quick_capture_shortcut: next });
    if (!ok) {
      setQuickCapture(config.quick_capture_shortcut ?? "Alt+Space");
    }
  };

  const commitQuickSearch = async () => {
    const next = quickSearch.trim() ? quickSearch.trim() : null;
    if (next === (config.quick_search_shortcut ?? null)) {
      setQuickSearch(next ?? "");
      return;
    }
    const ok = await commitPatch({ quick_search_shortcut: next });
    if (!ok) {
      setQuickSearch(config.quick_search_shortcut ?? "");
    }
  };

  return (
    <div className="space-y-6">
      <SettingsSection title={t("settings.general.appearanceSection")}>
        <SettingListCard>
          <SettingRow
            label={t("settings.general.themeLabel")}
            hint={t("settings.general.themeHint")}
            stackOnSmall
          >
            <div className="inline-flex rounded-lg bg-[var(--mote-hover)]/80 p-0.5">
              {(
                [
                  { id: "system", label: t("theme.followSystem") },
                  { id: "light", label: t("theme.light") },
                  { id: "dark", label: t("theme.dark") },
                ] as Array<{ id: ThemePreference; label: string }>
              ).map((opt) => {
                const active = (config.theme ?? "system") === opt.id;
                return (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => void commitPatch({ theme: opt.id })}
                    className={`rounded-md px-3 py-1 text-[12px] transition-colors ${
                      active
                        ? "bg-[var(--mote-surface-elevated)] font-medium text-[var(--mote-text)] shadow-xs"
                        : "text-[var(--mote-text-secondary)] hover:text-[var(--mote-text)]"
                    }`}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>
          </SettingRow>

          <SettingRow
            label={t("settings.general.languageLabel")}
            hint={t("settings.general.languageHint")}
            stackOnSmall
          >
            <div className="inline-flex rounded-lg bg-[var(--mote-hover)]/80 p-0.5">
              {(
                [
                  { id: "system", label: t("lang.system") },
                  { id: "zh", label: t("lang.zh") },
                  { id: "en", label: t("lang.en") },
                ] as Array<{ id: LanguagePreference; label: string }>
              ).map((opt) => {
                const active = language === opt.id;
                return (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => setLanguage(opt.id)}
                    className={`rounded-md px-3 py-1 text-[12px] transition-colors ${
                      active
                        ? "bg-[var(--mote-surface-elevated)] font-medium text-[var(--mote-text)] shadow-xs"
                        : "text-[var(--mote-text-secondary)] hover:text-[var(--mote-text)]"
                    }`}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>
          </SettingRow>

          <SettingRow
            label={t("settings.general.sidebarStreamsLabel")}
            hint={t("settings.general.sidebarStreamsHint")}
            stackOnSmall
          >
            <div className="flex flex-wrap items-center gap-2">
              <div className="inline-flex rounded-lg bg-[var(--mote-hover)]/80 p-0.5">
                {[5, 8, 12].map((preset) => {
                  const active = effectiveStreamLimit === preset;
                  return (
                    <button
                      key={preset}
                      type="button"
                      onClick={() => void commitStreamLimit(preset)}
                      className={`min-w-[36px] rounded-md px-2.5 py-1 text-[12px] tabular-nums transition-colors ${
                        active
                          ? "bg-[var(--mote-surface-elevated)] font-medium text-[var(--mote-text)] shadow-xs"
                          : "text-[var(--mote-text-secondary)] hover:text-[var(--mote-text)]"
                      }`}
                    >
                      {preset}
                    </button>
                  );
                })}
              </div>
              <div className="relative w-[88px]">
                <input
                  type="number"
                  min={1}
                  max={20}
                  aria-label={t("settings.general.sidebarStreamsCustom")}
                  placeholder={t("settings.general.sidebarStreamsCustom")}
                  value={streamLimitDraft}
                  onChange={(e) => setStreamLimitDraft(e.target.value)}
                  onBlur={() => void commitStreamLimit(streamLimitDraft)}
                  onKeyDown={(e) => {
                    if (isImeComposing(e)) return;
                    if (e.key === "Enter") {
                      e.currentTarget.blur();
                    } else if (e.key === "Escape") {
                      setStreamLimitDraft(String(effectiveStreamLimit));
                      e.currentTarget.blur();
                    }
                  }}
                  className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] py-1 pl-2.5 pr-7 text-right text-[12px] tabular-nums text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                />
                <span className="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 text-[11px] text-[var(--mote-text-muted)]">
                  {t("settings.general.sidebarStreamsUnit")}
                </span>
              </div>
            </div>
          </SettingRow>
        </SettingListCard>
      </SettingsSection>

      <SettingsSection title={t("settings.general.shortcutsSection")}>
        <SettingListCard>
          <SettingRow
            label={t("settings.shortcuts.quickCaptureLabel")}
            hint={t("settings.shortcuts.quickCaptureHint")}
            stackOnSmall
          >
            <input
              type="text"
              value={quickCapture}
              onChange={(e) => setQuickCapture(e.target.value)}
              onBlur={() => void commitQuickCapture()}
              onKeyDown={(e) => {
                if (isImeComposing(e)) return;
                if (e.key === "Enter") {
                  e.currentTarget.blur();
                } else if (e.key === "Escape") {
                  setQuickCapture(config.quick_capture_shortcut ?? "Alt+Space");
                  e.currentTarget.blur();
                }
              }}
              placeholder="Alt+Space"
              className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-3 py-1.5 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none sm:w-[190px]"
            />
          </SettingRow>

          <SettingRow
            label={t("settings.shortcuts.quickSearchLabel")}
            hint={t("settings.shortcuts.quickSearchHint")}
            stackOnSmall
          >
            <input
              type="text"
              value={quickSearch}
              onChange={(e) => setQuickSearch(e.target.value)}
              onBlur={() => void commitQuickSearch()}
              onKeyDown={(e) => {
                if (isImeComposing(e)) return;
                if (e.key === "Enter") {
                  e.currentTarget.blur();
                } else if (e.key === "Escape") {
                  setQuickSearch(config.quick_search_shortcut ?? "");
                  e.currentTarget.blur();
                }
              }}
              placeholder={t("settings.shortcuts.quickSearchPlaceholder")}
              className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-3 py-1.5 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none sm:w-[190px]"
            />
          </SettingRow>

          {/* 窗口内快捷键速查（默认折叠） */}
          <div>
            <button
              type="button"
              onClick={() => setShortcutsExpanded((v) => !v)}
              className="flex w-full items-center justify-between px-4 py-2.5 text-left text-[12.5px] font-medium text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)]/45 hover:text-[var(--mote-text)]"
            >
              <span>{t("settings.shortcuts.inWindowTitle")}</span>
              <ChevronDown
                className={`h-3.5 w-3.5 text-[var(--mote-text-muted)] transition-transform duration-150 ${
                  shortcutsExpanded ? "rotate-180" : ""
                }`}
              />
            </button>

            {shortcutsExpanded && (
              <div className="grid grid-cols-1 gap-x-6 gap-y-2 border-t border-[var(--mote-border)] bg-[var(--mote-list)]/40 px-4 py-3 text-[12px] sm:grid-cols-2">
                {[
                  [t("settings.shortcuts.newNote"), "⌘N"],
                  [t("settings.shortcuts.quickSearch"), "⌘K"],
                  [t("settings.shortcuts.toggleSidebar"), "⌘\\"],
                  [t("settings.shortcuts.backToAll"), "⌘0"],
                  [t("settings.shortcuts.openLens"), "/"],
                  [t("settings.shortcuts.moveToTrash"), "⌘⇧⌫"],
                  [t("settings.shortcuts.openSettings"), "⌘,"],
                ].map(([name, key]) => (
                  <div key={name} className="flex items-center justify-between">
                    <span className="text-[var(--mote-text-secondary)]">
                      {name}
                    </span>
                    <kbd className="rounded border border-[var(--mote-border)] bg-[var(--mote-paper)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--mote-text-muted)]">
                      {key}
                    </kbd>
                  </div>
                ))}
              </div>
            )}
          </div>
        </SettingListCard>
      </SettingsSection>
    </div>
  );
}
