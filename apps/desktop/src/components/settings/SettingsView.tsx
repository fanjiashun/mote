import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowLeft, Check, PanelLeft } from "lucide-react";
import { hasUnignoredUpdate, useMoteStore } from "@/store/useMoteStore";
import { moteApi } from "@/lib/moteApi";
import { isImeComposing } from "@/lib/ime";
import { useI18n } from "@/i18n";
import type {
  EcosystemStatus,
  GlobalConfig,
  ModelPresetsSnapshot,
} from "@/types/mote";
import {
  SETTINGS_NAV_ITEMS,
  type CommitConfigPatch,
} from "./SettingsShared";
import { GeneralTab } from "./GeneralTab";
import { VaultTab } from "./VaultTab";
import { AiModelsTab } from "./AiModelsTab";
import { VoiceAsrTab } from "./VoiceAsrTab";
import { TemplatesTab } from "./TemplatesTab";
import { EcosystemTab } from "./EcosystemTab";
import { AboutTab } from "./AboutTab";

interface SettingsViewProps {
  sidebarVisible: boolean;
  canToggleSidebar: boolean;
}

export function SettingsView({
  sidebarVisible,
  canToggleSidebar,
}: SettingsViewProps) {
  const { t } = useI18n();
  const tab = useMoteStore((s) => s.settingsInitialTab);
  const setTab = useMoteStore((s) => s.setSettingsTab);
  const config = useMoteStore((s) => s.config);
  const updateState = useMoteStore((s) => s.updateState);
  const closeSettings = useMoteStore((s) => s.closeSettings);
  const patchConfig = useMoteStore((s) => s.patchConfig);
  const setSidebarOpen = useMoteStore((s) => s.setSidebarOpen);
  const refreshAsrPresetsSnapshot = useMoteStore(
    (s) => s.refreshAsrPresetsSnapshot,
  );
  const refreshTemplates = useMoteStore((s) => s.refreshTemplates);
  const showNotice = useMoteStore((s) => s.showNotice);

  const [eco, setEco] = useState<EcosystemStatus | null>(null);
  const [modelSnapshot, setModelSnapshot] =
    useState<ModelPresetsSnapshot | null>(null);
  const [saveState, setSaveState] = useState<"idle" | "saving" | "saved">(
    "idle",
  );
  const [editingTemplate, setEditingTemplate] = useState(false);

  const savedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const contentScrollRef = useRef<HTMLDivElement | null>(null);

  // 切换分类时回到内容顶部
  useEffect(() => {
    contentScrollRef.current?.scrollTo({ top: 0 });
  }, [tab]);

  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const refreshModelStatus = useCallback(async () => {
    try {
      const snap = await moteApi.getModelStatus();
      if (mountedRef.current) setModelSnapshot(snap);
    } catch {
      if (mountedRef.current) setModelSnapshot(null);
    }
  }, []);

  useEffect(() => {
    let active = true;
    void moteApi
      .getEcosystemStatus()
      .then((res) => {
        if (active) setEco(res);
      })
      .catch(() => {
        if (active) setEco(null);
      });
    void refreshModelStatus();
    void refreshAsrPresetsSnapshot();
    void refreshTemplates();
    return () => {
      active = false;
    };
  }, [refreshModelStatus, refreshAsrPresetsSnapshot, refreshTemplates]);

  useEffect(() => {
    return () => {
      if (savedTimerRef.current) clearTimeout(savedTimerRef.current);
    };
  }, []);

  // 按 Esc 返回笔记流（不在输入焦点、且未在编辑模板时）
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeComposing(e)) return;
      if (e.key !== "Escape") return;
      if (editingTemplate) return;
      const target = e.target as HTMLElement | null;
      const inField =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable);
      if (inField) return;
      e.preventDefault();
      closeSettings();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [closeSettings, editingTemplate]);

  const commitPatch: CommitConfigPatch = useCallback(
    async (patch: Partial<GlobalConfig>, opts?: { refreshModels?: boolean }) => {
      if (savedTimerRef.current) {
        clearTimeout(savedTimerRef.current);
        savedTimerRef.current = null;
      }
      setSaveState("saving");
      try {
        await patchConfig(patch);
        if (opts?.refreshModels) {
          await refreshModelStatus();
        }
        setSaveState("saved");
        savedTimerRef.current = setTimeout(() => {
          setSaveState("idle");
        }, 1800);
        return true;
      } catch (err) {
        setSaveState("idle");
        const msg =
          err instanceof Error
            ? err.message
            : typeof err === "string"
              ? err
              : t("settings.saveFailed");
        showNotice(msg);
        return false;
      }
    },
    [patchConfig, refreshModelStatus, showNotice, t],
  );

  if (!config) return null;

  const hasUpdateBadge = hasUnignoredUpdate(updateState, config);
  const activeNav =
    SETTINGS_NAV_ITEMS.find((item) => item.id === tab) ?? SETTINGS_NAV_ITEMS[0];

  return (
    <div
      className="flex min-h-0 flex-1 flex-col overflow-hidden bg-[var(--mote-paper)]"
      role="region"
      aria-label={t("settings.aria")}
    >
      {/* 顶栏（与 TitleBar 等高 42px，保留窗口拖拽、红绿灯留白与面包屑） */}
      <header
        data-tauri-drag-region
        className="relative z-20 flex h-[42px] shrink-0 select-none items-center justify-between gap-2 bg-[var(--mote-paper)] px-3"
      >
        <div
          className={`flex min-w-0 items-center gap-1.5 ${
            sidebarVisible ? "pl-0.5" : "pl-[72px]"
          }`}
          data-tauri-drag-region
        >
          {!sidebarVisible && canToggleSidebar && (
            <button
              type="button"
              onClick={() => setSidebarOpen(true)}
              title={t("sidebar.expand")}
              aria-label={t("sidebar.expand")}
              className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
            >
              <PanelLeft className="h-4 w-4" strokeWidth={1.7} />
            </button>
          )}

          <button
            type="button"
            onClick={closeSettings}
            title={t("settings.backToNotes")}
            className="flex h-7 items-center gap-1 rounded-lg px-2 text-[12.5px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <ArrowLeft className="h-3.5 w-3.5" strokeWidth={1.8} />
            <span>{t("settings.backToNotes")}</span>
          </button>

          <div className="mx-0.5 h-3.5 w-px bg-[var(--mote-border)]" />

          <div
            className="flex min-w-0 items-center gap-1.5 text-[13px]"
            data-tauri-drag-region
          >
            <span className="truncate text-[var(--mote-text-muted)]">
              {t("common.settings")}
            </span>
            <span className="text-[var(--mote-text-muted)]/60">/</span>
            <span className="truncate font-medium text-[var(--mote-text)]">
              {t(activeNav.labelKey)}
            </span>
          </div>
        </div>

        {/* 右侧：克制的自动保存反馈 */}
        <div className="flex shrink-0 items-center gap-2 pr-1 text-[11.5px]">
          {saveState === "saving" ? (
            <span className="text-[var(--mote-text-muted)]">
              {t("settings.autoSaving")}
            </span>
          ) : saveState === "saved" ? (
            <span className="inline-flex items-center gap-1 font-medium text-emerald-600 dark:text-emerald-400">
              <Check className="h-3 w-3" strokeWidth={2.2} />
              <span>{t("settings.autoSaved")}</span>
            </span>
          ) : (
            <span className="hidden text-[var(--mote-text-muted)]/80 sm:inline">
              {t("settings.autoSaveHint")}
            </span>
          )}
        </div>
      </header>

      {/* 无侧边栏兜底切换条（仅在侧边栏收起或窄屏隐藏时显示，宽屏有边栏时完全隐藏） */}
      {!sidebarVisible && (
        <div className="mote-scroll flex shrink-0 items-center gap-1 overflow-x-auto border-b border-[var(--mote-border)] bg-[var(--mote-list)]/45 px-3 py-2">
          {SETTINGS_NAV_ITEMS.map(({ id, labelKey, icon: Icon }) => {
            const active = tab === id;
            return (
              <button
                key={id}
                type="button"
                onClick={() => setTab(id)}
                className={`flex shrink-0 items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-[12px] transition-colors ${
                  active
                    ? "bg-[var(--mote-active)] font-medium text-[var(--mote-accent)]"
                    : "text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                }`}
              >
                <Icon className="h-3.5 w-3.5 shrink-0" />
                <span>{t(labelKey)}</span>
                {id === "about" && hasUpdateBadge && (
                  <span
                    className="h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--mote-accent)]"
                    aria-hidden="true"
                  />
                )}
              </button>
            );
          })}
        </div>
      )}

      {/* 纯净全宽内容区（彻底消除双侧边栏） */}
      <div
        ref={contentScrollRef}
        className="mote-scroll min-h-0 flex-1 overflow-y-auto"
      >
        <div className="mx-auto w-full max-w-[740px] px-7 py-6 pb-20 text-[13px]">
          {tab === "general" && (
            <GeneralTab config={config} commitPatch={commitPatch} />
          )}

          {tab === "vault" && (
            <VaultTab config={config} eco={eco} commitPatch={commitPatch} />
          )}

          {tab === "ai" && (
            <AiModelsTab
              config={config}
              eco={eco}
              modelSnapshot={modelSnapshot}
              onModelSnapshotChange={setModelSnapshot}
              commitPatch={commitPatch}
            />
          )}

          {tab === "voice" && (
            <VoiceAsrTab
              config={config}
              commitPatch={commitPatch}
              onNavigateTab={setTab}
            />
          )}

          {tab === "templates" && (
            <TemplatesTab
              config={config}
              commitPatch={commitPatch}
              onNavigateTab={setTab}
              onEditingChange={setEditingTemplate}
            />
          )}

          {tab === "ecosystem" && (
            <EcosystemTab eco={eco} onEcoChange={setEco} />
          )}

          {tab === "about" && (
            <AboutTab config={config} commitPatch={commitPatch} />
          )}
        </div>
      </div>
    </div>
  );
}
