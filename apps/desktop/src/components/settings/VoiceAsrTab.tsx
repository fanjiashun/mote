import { useEffect, useState } from "react";
import {
  Activity,
  ChevronDown,
  Cloud,
  Download,
  Eye,
  EyeOff,
  Globe,
  HardDrive,
  PlugZap,
  RefreshCw,
  Trash2,
} from "lucide-react";
import { moteApi } from "@/lib/moteApi";
import { isImeComposing } from "@/lib/ime";
import {
  ASR_PROVIDER_PRESETS,
  detectAsrProviderId,
  getAsrProviderById,
  hasRemoteAsrConfig,
} from "@/lib/asrProviders";
import { useMoteStore, type SettingsTabId } from "@/store/useMoteStore";
import { useI18n, type TranslationKey } from "@/i18n";
import type {
  AsrHardwareCheck,
  AsrPreset,
  AsrPresetInfo,
  GlobalConfig,
} from "@/types/mote";
import {
  FieldGroup,
  SettingsSection,
  formatBytesMb,
  type CommitConfigPatch,
} from "./SettingsShared";

const ASR_LANGUAGE_OPTIONS: Array<{ value: string; labelKey: TranslationKey }> = [
  { value: "auto", labelKey: "settings.voice.langAuto" },
  { value: "zh", labelKey: "settings.voice.langZh" },
  { value: "en", labelKey: "settings.voice.langEn" },
  { value: "yue", labelKey: "settings.voice.langYue" },
  { value: "ja", labelKey: "settings.voice.langJa" },
  { value: "ko", labelKey: "settings.voice.langKo" },
];

interface VoiceAsrTabProps {
  config: GlobalConfig;
  commitPatch: CommitConfigPatch;
  onNavigateTab: (tab: SettingsTabId) => void;
}

export function VoiceAsrTab({
  config,
  commitPatch,
  onNavigateTab,
}: VoiceAsrTabProps) {
  const { t } = useI18n();
  const asrPresetsSnapshot = useMoteStore((s) => s.asrPresetsSnapshot);
  const asrDownloading = useMoteStore((s) => s.asrDownloading);
  const asrDownloadingPreset = useMoteStore((s) => s.asrDownloadingPreset);
  const asrDownloadProgress = useMoteStore((s) => s.asrDownloadProgress);
  const asrSmokeTestByPreset = useMoteStore((s) => s.asrSmokeTestByPreset);
  const refreshAsrPresetsSnapshot = useMoteStore(
    (s) => s.refreshAsrPresetsSnapshot,
  );
  const downloadAsrPreset = useMoteStore((s) => s.downloadAsrPreset);
  const deleteAsrPreset = useMoteStore((s) => s.deleteAsrPreset);
  const smokeTestAsrPreset = useMoteStore((s) => s.smokeTestAsrPreset);
  const showNotice = useMoteStore((s) => s.showNotice);

  const [deletingAsrPreset, setDeletingAsrPreset] = useState<AsrPreset | null>(
    null,
  );
  const [smokeTestingPreset, setSmokeTestingPreset] =
    useState<AsrPreset | null>(null);
  const [cautionConfirmPreset, setCautionConfirmPreset] =
    useState<AsrPreset | null>(null);
  const [refreshingHardware, setRefreshingHardware] = useState(false);

  // 云端 ASR 与公共热词输入态
  const [asrProviderId, setAsrProviderId] = useState<string>(() =>
    detectAsrProviderId(config.asr_api_base_url),
  );
  const [asrBaseUrl, setAsrBaseUrl] = useState(config.asr_api_base_url ?? "");
  const [asrApiKey, setAsrApiKey] = useState(config.asr_api_key ?? "");
  const [asrModel, setAsrModel] = useState(config.asr_api_model ?? "");
  const [hotwords, setHotwords] = useState(config.asr_api_prompt ?? "");
  const [asrCustomModelInput, setAsrCustomModelInput] = useState(() => {
    const detected = detectAsrProviderId(config.asr_api_base_url);
    const provider = getAsrProviderById(detected);
    const saved = (config.asr_api_model ?? "").trim();
    return (
      detected === "custom" ||
      (Boolean(saved) && !provider.models.some((m) => m.id === saved))
    );
  });
  const [showAsrApiKey, setShowAsrApiKey] = useState(false);
  const [testingAsrApi, setTestingAsrApi] = useState(false);
  const [asrApiTestFeedback, setAsrApiTestFeedback] = useState<{
    ok: boolean;
    text: string;
  } | null>(null);

  useEffect(() => {
    setAsrBaseUrl(config.asr_api_base_url ?? "");
  }, [config.asr_api_base_url]);

  useEffect(() => {
    setAsrApiKey(config.asr_api_key ?? "");
  }, [config.asr_api_key]);

  useEffect(() => {
    setAsrModel(config.asr_api_model ?? "");
  }, [config.asr_api_model]);

  useEffect(() => {
    setHotwords(config.asr_api_prompt ?? "");
  }, [config.asr_api_prompt]);

  const handleRefreshAsrSnapshot = async () => {
    if (refreshingHardware) return;
    setRefreshingHardware(true);
    try {
      await refreshAsrPresetsSnapshot();
    } finally {
      setRefreshingHardware(false);
    }
  };

  const handleDownloadAsrPreset = async (
    preset: AsrPreset,
    info?: AsrPresetInfo | null,
    force = false,
  ) => {
    if (asrDownloading) return;
    if (
      info?.hardware_check.level === "blocked" ||
      info?.hardware_check.can_download === false
    ) {
      showNotice(
        info.hardware_check.headline || t("settings.voice.hwUnsupportedNotice"),
      );
      return;
    }
    if (
      !force &&
      (info?.hardware_check.level === "caution" ||
        info?.hardware_check.requires_confirmation)
    ) {
      setCautionConfirmPreset(preset);
      return;
    }
    setCautionConfirmPreset(null);
    await downloadAsrPreset(preset, { force });
  };

  const handleDeleteAsrPreset = async (preset: AsrPreset) => {
    if (deletingAsrPreset || asrDownloading) return;
    setDeletingAsrPreset(preset);
    try {
      await deleteAsrPreset(preset);
    } finally {
      setDeletingAsrPreset(null);
    }
  };

  const handleSmokeTestAsrPreset = async (preset: AsrPreset) => {
    if (smokeTestingPreset || asrDownloading) return;
    setSmokeTestingPreset(preset);
    try {
      await smokeTestAsrPreset(preset);
    } finally {
      setSmokeTestingPreset(null);
    }
  };

  const handleRollbackHighPresetToLight = async () => {
    if (deletingAsrPreset || asrDownloading) return;
    setDeletingAsrPreset("fun-asr-nano-2512-int8");
    try {
      await deleteAsrPreset("fun-asr-nano-2512-int8");
      await commitPatch({ asr_preset: "sense-voice-small-int8" });
      showNotice(t("settings.voice.highFallbackNotice"));
    } finally {
      setDeletingAsrPreset(null);
    }
  };

  const handleSelectAsrProvider = (providerId: string) => {
    const provider = getAsrProviderById(providerId);
    setAsrProviderId(providerId);
    setAsrApiTestFeedback(null);
    if (providerId === "custom") {
      setAsrCustomModelInput(true);
      const wasBuiltin = ASR_PROVIDER_PRESETS.some(
        (p) => p.baseUrl && p.baseUrl === (config.asr_api_base_url ?? ""),
      );
      const nextUrl = wasBuiltin ? "" : asrBaseUrl;
      const nextModel = wasBuiltin ? "" : asrModel;
      setAsrBaseUrl(nextUrl);
      setAsrModel(nextModel);
      void commitPatch({
        asr_preset: "remote-api",
        asr_api_base_url: nextUrl.trim() || null,
        asr_api_model: nextModel.trim() || null,
      });
      return;
    }
    setAsrCustomModelInput(false);
    setAsrBaseUrl(provider.baseUrl);
    setAsrModel(provider.defaultModel);
    void commitPatch({
      asr_preset: "remote-api",
      asr_api_base_url: provider.baseUrl,
      asr_api_model: provider.defaultModel,
    });
  };

  const commitAsrField = async (
    field:
      | "asr_api_base_url"
      | "asr_api_key"
      | "asr_api_model"
      | "asr_api_prompt",
    raw: string,
  ) => {
    const next = raw.trim() || null;
    const current = (config[field] ?? "").trim() || null;
    if (next === current) return;
    await commitPatch({ [field]: next });
  };

  const handleTestAsrApi = async () => {
    if (testingAsrApi) return;
    const provider = getAsrProviderById(asrProviderId);
    const baseUrl = (asrBaseUrl.trim() || provider.baseUrl).trim();
    const model = asrModel.trim();
    const apiKey = asrApiKey.trim() || null;

    const patch: Partial<GlobalConfig> = {};
    if ((baseUrl || null) !== (config.asr_api_base_url ?? null)) {
      patch.asr_api_base_url = baseUrl || null;
    }
    if ((model || null) !== (config.asr_api_model ?? null)) {
      patch.asr_api_model = model || null;
    }
    if (apiKey !== (config.asr_api_key ?? null)) {
      patch.asr_api_key = apiKey;
    }
    if (Object.keys(patch).length > 0) {
      await commitPatch(patch);
    }

    if (!baseUrl || !model) {
      setAsrApiTestFeedback({
        ok: false,
        text: t("settings.voice.fillAsrUrlModel"),
      });
      return;
    }
    setTestingAsrApi(true);
    setAsrApiTestFeedback(null);
    try {
      const res = await moteApi.testAsrApiConnection({
        baseUrl,
        apiKey,
        model,
      });
      setAsrApiTestFeedback({
        ok: res.ok,
        text: res.ok
          ? `${res.message || t("settings.ai.connSuccessShort")} · ${res.latency_ms}ms`
          : res.message || t("settings.ai.connFailed"),
      });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setAsrApiTestFeedback({ ok: false, text: msg });
    } finally {
      setTestingAsrApi(false);
    }
  };

  const hw = asrPresetsSnapshot?.hardware;
  const memLabel = hw
    ? t("settings.voice.memoryLabel", {
        gb:
          hw.total_memory_gb % 1 === 0
            ? hw.total_memory_gb.toFixed(0)
            : hw.total_memory_gb.toFixed(1),
      })
    : t("settings.voice.detecting");
  const diskLabel = hw
    ? t("settings.voice.diskFree", {
        gb:
          hw.disk_free_gb >= 100
            ? hw.disk_free_gb.toFixed(0)
            : hw.disk_free_gb.toFixed(1),
      })
    : "";

  const activeAsrPreset: AsrPreset =
    config.asr_preset ?? "sense-voice-small-int8";
  const lightInfo = asrPresetsSnapshot?.presets.find(
    (p) => p.preset === "sense-voice-small-int8",
  );
  const highInfo = asrPresetsSnapshot?.presets.find(
    (p) => p.preset === "fun-asr-nano-2512-int8",
  );
  const lightDownloaded = Boolean(lightInfo?.downloaded);
  const highDownloaded = Boolean(highInfo?.downloaded);
  const lightDownloading =
    asrDownloading && asrDownloadingPreset === "sense-voice-small-int8";
  const highDownloading =
    asrDownloading && asrDownloadingPreset === "fun-asr-nano-2512-int8";
  const lightSmoke = asrSmokeTestByPreset["sense-voice-small-int8"];
  const highSmoke = asrSmokeTestByPreset["fun-asr-nano-2512-int8"];
  const remoteReady = hasRemoteAsrConfig({
    ...config,
    asr_api_base_url: asrBaseUrl || null,
    asr_api_model: asrModel || null,
  });
  const activeAsrProvider = getAsrProviderById(asrProviderId);
  const dlPct = Math.max(2, Math.min(100, asrDownloadProgress?.percent ?? 0));

  const trimmedMirror = (config.hf_endpoint ?? "").trim();
  const isOfficialMirror = !trimmedMirror;
  const isCnMirror = trimmedMirror === "https://hf-mirror.com";
  const isCustomMirror = !isOfficialMirror && !isCnMirror;

  const renderHardwareBadge = (check?: AsrHardwareCheck) => {
    if (!check) return null;
    if (check.level === "recommended") {
      return (
        <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/12 px-2 py-0.5 text-[10.5px] font-medium text-emerald-700 dark:text-emerald-300">
          <span className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
          <span>{t("settings.voice.tierRecommended")}</span>
        </span>
      );
    }
    if (check.level === "caution") {
      return (
        <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 text-[10.5px] font-medium text-amber-700 dark:text-amber-300">
          <span className="h-1.5 w-1.5 rounded-full bg-amber-500" />
          <span>{t("settings.voice.tierCaution")}</span>
        </span>
      );
    }
    return (
      <span className="inline-flex items-center gap-1 rounded-full bg-red-500/12 px-2 py-0.5 text-[10.5px] font-medium text-red-600 dark:text-red-400">
        <span className="h-1.5 w-1.5 rounded-full bg-red-500" />
        <span>{t("settings.voice.tierUnsupported")}</span>
      </span>
    );
  };

  return (
    <div className="space-y-6">
      {/* 顶部环境条：本机硬件概览 + 快捷下载镜像源切换 */}
      <div className="space-y-2 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-list)]/55 px-3.5 py-2.5 text-[11.5px]">
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2 text-[var(--mote-text-secondary)]">
            <HardDrive className="h-3.5 w-3.5 shrink-0 text-[var(--mote-text-muted)]" />
            <span className="truncate font-medium text-[var(--mote-text)]">
              {hw?.cpu_brand || hw?.arch || t("settings.voice.hwInfoFallback")}
            </span>
            {hw && (
              <>
                <span className="text-[var(--mote-text-muted)]">·</span>
                <span className="shrink-0 tabular-nums">{memLabel}</span>
                <span className="text-[var(--mote-text-muted)]">·</span>
                <span className="shrink-0 tabular-nums">{diskLabel}</span>
              </>
            )}
          </div>
          <button
            type="button"
            disabled={refreshingHardware}
            onClick={() => void handleRefreshAsrSnapshot()}
            title={t("settings.voice.refreshHwTooltip")}
            className="flex shrink-0 items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-50"
          >
            <RefreshCw
              className={`h-3 w-3 ${refreshingHardware ? "animate-spin" : ""}`}
            />
            <span>{t("common.refresh")}</span>
          </button>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-[var(--mote-border)]/70 pt-2">
          <div className="flex items-center gap-1.5 text-[var(--mote-text-muted)]">
            <Globe className="h-3 w-3 shrink-0" />
            <span>{t("settings.voice.mirrorQuickLabel")}</span>
          </div>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              onClick={() =>
                void commitPatch({ hf_endpoint: "https://hf-mirror.com" })
              }
              className={`rounded-md border px-2 py-0.5 text-[11px] transition-colors ${
                isCnMirror
                  ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)] font-medium text-[var(--mote-accent)]"
                  : "border-[var(--mote-border)] bg-[var(--mote-paper)] text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)]"
              }`}
            >
              {t("settings.ai.cnMirror")}
            </button>
            <button
              type="button"
              onClick={() => void commitPatch({ hf_endpoint: null })}
              className={`rounded-md border px-2 py-0.5 text-[11px] transition-colors ${
                isOfficialMirror
                  ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)] font-medium text-[var(--mote-accent)]"
                  : "border-[var(--mote-border)] bg-[var(--mote-paper)] text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)]"
              }`}
            >
              {t("settings.ai.officialMirror")}
            </button>
            {isCustomMirror && (
              <button
                type="button"
                onClick={() => onNavigateTab("ai")}
                title={trimmedMirror}
                className="rounded-md border border-[var(--mote-accent)] bg-[var(--mote-accent-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--mote-accent)]"
              >
                {t("settings.voice.mirrorQuickCustom")}
              </button>
            )}
          </div>
        </div>
      </div>

      {/* 三档语音识别引擎 */}
      <SettingsSection
        title={t("settings.voice.engineLabel")}
        description={t("settings.voice.engineHint")}
      >
        <div className="space-y-2.5">
          {/* 档位一：本地轻量极速档 */}
          <div
            role="button"
            tabIndex={0}
            onClick={() => {
              if (activeAsrPreset !== "sense-voice-small-int8") {
                void commitPatch({ asr_preset: "sense-voice-small-int8" });
              }
            }}
            onKeyDown={(e) => {
              if (isImeComposing(e)) return;
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                if (activeAsrPreset !== "sense-voice-small-int8") {
                  void commitPatch({ asr_preset: "sense-voice-small-int8" });
                }
              }
            }}
            className={`w-full cursor-pointer rounded-xl border p-3.5 text-left transition-colors ${
              activeAsrPreset === "sense-voice-small-int8"
                ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)]/50"
                : "border-[var(--mote-border)] hover:bg-[var(--mote-hover)]"
            }`}
          >
            <div className="flex items-start justify-between gap-2">
              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="font-medium text-[var(--mote-text)]">
                    {lightInfo?.display_name || "SenseVoice-Small (INT8)"}
                  </span>
                  <span className="rounded-full bg-[var(--mote-paper)] px-2 py-0.5 text-[10.5px] text-[var(--mote-accent)] ring-1 ring-[var(--mote-border)]">
                    {lightInfo?.badge || t("settings.voice.lightBadgeFallback")}
                  </span>
                </div>
                <div className="mt-0.5 flex flex-wrap items-center gap-2 text-[11px] text-[var(--mote-text-muted)]">
                  <span>~{lightInfo?.approx_size_mb ?? 230}MB</span>
                  <span>·</span>
                  {lightDownloading ? (
                    <span className="font-medium text-[var(--mote-accent)]">
                      {t("voice.downloadingPct", { pct: dlPct.toFixed(0) })}
                    </span>
                  ) : lightDownloaded ? (
                    <span className="font-medium text-emerald-600 dark:text-emerald-400">
                      {t("settings.ai.readySize", {
                        size: formatBytesMb(lightInfo?.local_size_bytes),
                      })}
                    </span>
                  ) : (
                    <span>{t("settings.ai.notDownloaded")}</span>
                  )}
                </div>
              </div>

              <div
                className="flex shrink-0 items-center gap-1.5"
                onClick={(e) => e.stopPropagation()}
              >
                {!lightDownloaded ? (
                  <button
                    type="button"
                    disabled={
                      asrDownloading ||
                      lightInfo?.hardware_check.level === "blocked"
                    }
                    onClick={() =>
                      void handleDownloadAsrPreset(
                        "sense-voice-small-int8",
                        lightInfo,
                      )
                    }
                    className="flex items-center gap-1 rounded-lg bg-[var(--mote-accent)] px-2.5 py-1 text-[11.5px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-45"
                  >
                    <Download className="h-3 w-3" />
                    <span>
                      {lightDownloading
                        ? t("settings.ai.downloading")
                        : t("settings.voice.downloadOneClick")}
                    </span>
                  </button>
                ) : (
                  <>
                    <button
                      type="button"
                      disabled={
                        smokeTestingPreset === "sense-voice-small-int8" ||
                        asrDownloading
                      }
                      onClick={() =>
                        void handleSmokeTestAsrPreset("sense-voice-small-int8")
                      }
                      title={t("settings.voice.smokeTestTooltip")}
                      className="flex items-center gap-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2 py-1 text-[11px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-50"
                    >
                      <Activity
                        className={`h-3 w-3 ${
                          smokeTestingPreset === "sense-voice-small-int8"
                            ? "animate-pulse text-[var(--mote-accent)]"
                            : ""
                        }`}
                      />
                      <span>
                        {smokeTestingPreset === "sense-voice-small-int8"
                          ? t("settings.voice.smokeTesting")
                          : t("settings.voice.smokeTest")}
                      </span>
                    </button>
                    <button
                      type="button"
                      disabled={
                        deletingAsrPreset === "sense-voice-small-int8" ||
                        asrDownloading
                      }
                      onClick={() =>
                        void handleDeleteAsrPreset("sense-voice-small-int8")
                      }
                      title={t("settings.voice.deleteCacheTooltip")}
                      className="flex items-center gap-1 rounded-lg border border-[var(--mote-border)] bg-[var(--mote-paper)] px-2 py-1 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:border-red-400/50 hover:text-red-500 disabled:opacity-50"
                    >
                      <Trash2 className="h-3 w-3" />
                      <span>
                        {deletingAsrPreset === "sense-voice-small-int8"
                          ? t("settings.voice.clearing")
                          : t("common.delete")}
                      </span>
                    </button>
                  </>
                )}
              </div>
            </div>

            <p className="mt-1.5 text-[11.5px] leading-relaxed text-[var(--mote-text-secondary)]">
              {lightInfo?.description || t("settings.voice.lightDescFallback")}
            </p>

            {lightDownloading && asrDownloadProgress && (
              <div className="mt-2.5 space-y-1">
                <div className="h-1.5 w-full overflow-hidden rounded-full bg-[var(--mote-border)]">
                  <div
                    className="h-full origin-left rounded-full bg-[var(--mote-accent)] transition-transform duration-150"
                    style={{ transform: `scaleX(${dlPct / 100})` }}
                  />
                </div>
                <div className="flex items-center justify-between font-mono text-[10.5px] text-[var(--mote-text-muted)]">
                  <span className="truncate">
                    {asrDownloadProgress.message ||
                      `${asrDownloadProgress.file_name} (${asrDownloadProgress.file_index}/${asrDownloadProgress.total_files})`}
                  </span>
                  <span className="shrink-0 tabular-nums">
                    {formatBytesMb(asrDownloadProgress.downloaded_bytes)} /{" "}
                    {formatBytesMb(asrDownloadProgress.total_bytes)}
                  </span>
                </div>
              </div>
            )}

            {lightSmoke && (
              <div
                onClick={(e) => e.stopPropagation()}
                className={`mt-2.5 flex flex-wrap items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5 text-[11px] ${
                  lightSmoke.ok
                    ? "border-emerald-500/25 bg-emerald-500/[0.06] text-emerald-700 dark:text-emerald-300"
                    : "border-red-500/30 bg-red-500/[0.07] text-red-600 dark:text-red-400"
                }`}
              >
                <span>
                  {lightSmoke.ok
                    ? t("settings.voice.smokePass", {
                        load: lightSmoke.load_ms,
                        infer: lightSmoke.infer_ms,
                        rtf: lightSmoke.rtf.toFixed(3),
                      })
                    : t("settings.voice.smokeFail", {
                        msg:
                          lightSmoke.message ||
                          t("settings.voice.modelLoadFailed"),
                      })}
                </span>
              </div>
            )}
          </div>

          {/* 档位二：本地高精度大模型档 */}
          <div
            role="button"
            tabIndex={0}
            onClick={() => {
              if (activeAsrPreset !== "fun-asr-nano-2512-int8") {
                void commitPatch({ asr_preset: "fun-asr-nano-2512-int8" });
              }
            }}
            onKeyDown={(e) => {
              if (isImeComposing(e)) return;
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                if (activeAsrPreset !== "fun-asr-nano-2512-int8") {
                  void commitPatch({ asr_preset: "fun-asr-nano-2512-int8" });
                }
              }
            }}
            className={`w-full cursor-pointer rounded-xl border p-3.5 text-left transition-colors ${
              activeAsrPreset === "fun-asr-nano-2512-int8"
                ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)]/50"
                : "border-[var(--mote-border)] hover:bg-[var(--mote-hover)]"
            }`}
          >
            <div className="flex items-start justify-between gap-2">
              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="font-medium text-[var(--mote-text)]">
                    {highInfo?.display_name || "Fun-ASR-Nano-2512 (INT8)"}
                  </span>
                  <span className="rounded-full bg-[var(--mote-paper)] px-2 py-0.5 text-[10.5px] text-[var(--mote-accent)] ring-1 ring-[var(--mote-border)]">
                    {highInfo?.badge || t("settings.voice.highBadgeFallback")}
                  </span>
                  {renderHardwareBadge(highInfo?.hardware_check)}
                </div>
                <div className="mt-0.5 flex flex-wrap items-center gap-2 text-[11px] text-[var(--mote-text-muted)]">
                  <span>~{highInfo?.approx_size_mb ?? 1020}MB</span>
                  <span>·</span>
                  {highDownloading ? (
                    <span className="font-medium text-[var(--mote-accent)]">
                      {t("voice.downloadingPct", { pct: dlPct.toFixed(0) })}
                    </span>
                  ) : highDownloaded ? (
                    <span className="font-medium text-emerald-600 dark:text-emerald-400">
                      {t("settings.ai.readySize", {
                        size: formatBytesMb(highInfo?.local_size_bytes),
                      })}
                    </span>
                  ) : (
                    <span>{t("settings.ai.notDownloaded")}</span>
                  )}
                </div>
              </div>

              <div
                className="flex shrink-0 items-center gap-1.5"
                onClick={(e) => e.stopPropagation()}
              >
                {!highDownloaded ? (
                  <button
                    type="button"
                    disabled={
                      asrDownloading ||
                      highInfo?.hardware_check.level === "blocked" ||
                      highInfo?.hardware_check.can_download === false
                    }
                    title={
                      highInfo?.hardware_check.level === "blocked"
                        ? highInfo.hardware_check.headline
                        : t("settings.voice.downloadAndTestTooltip")
                    }
                    onClick={() =>
                      void handleDownloadAsrPreset(
                        "fun-asr-nano-2512-int8",
                        highInfo,
                      )
                    }
                    className="flex items-center gap-1 rounded-lg bg-[var(--mote-accent)] px-2.5 py-1 text-[11.5px] font-medium text-white transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-40"
                  >
                    <Download className="h-3 w-3" />
                    <span>
                      {highDownloading
                        ? t("settings.ai.downloading")
                        : highInfo?.hardware_check.level === "blocked"
                          ? t("settings.voice.unsupportedShort")
                          : t("settings.voice.downloadAndTest")}
                    </span>
                  </button>
                ) : (
                  <>
                    <button
                      type="button"
                      disabled={
                        smokeTestingPreset === "fun-asr-nano-2512-int8" ||
                        asrDownloading
                      }
                      onClick={() =>
                        void handleSmokeTestAsrPreset("fun-asr-nano-2512-int8")
                      }
                      title={t("settings.voice.highSmokeTooltip")}
                      className="flex items-center gap-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2 py-1 text-[11px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-50"
                    >
                      <Activity
                        className={`h-3 w-3 ${
                          smokeTestingPreset === "fun-asr-nano-2512-int8"
                            ? "animate-pulse text-[var(--mote-accent)]"
                            : ""
                        }`}
                      />
                      <span>
                        {smokeTestingPreset === "fun-asr-nano-2512-int8"
                          ? t("settings.voice.smokeTesting")
                          : t("settings.voice.smokeTest")}
                      </span>
                    </button>
                    <button
                      type="button"
                      disabled={
                        deletingAsrPreset === "fun-asr-nano-2512-int8" ||
                        asrDownloading
                      }
                      onClick={() =>
                        void handleDeleteAsrPreset("fun-asr-nano-2512-int8")
                      }
                      title={t("settings.voice.deleteHighCacheTooltip")}
                      className="flex items-center gap-1 rounded-lg border border-[var(--mote-border)] bg-[var(--mote-paper)] px-2 py-1 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:border-red-400/50 hover:text-red-500 disabled:opacity-50"
                    >
                      <Trash2 className="h-3 w-3" />
                      <span>
                        {deletingAsrPreset === "fun-asr-nano-2512-int8"
                          ? t("settings.voice.clearing")
                          : t("common.delete")}
                      </span>
                    </button>
                  </>
                )}
              </div>
            </div>

            <p className="mt-1.5 text-[11.5px] leading-relaxed text-[var(--mote-text-secondary)]">
              {highInfo?.description || t("settings.voice.highDescFallback")}
            </p>

            {highInfo?.hardware_check && (
              <div
                className={`mt-2 rounded-lg border px-2.5 py-1.5 text-[11px] ${
                  highInfo.hardware_check.level === "recommended"
                    ? "border-emerald-500/20 bg-emerald-500/[0.04] text-[var(--mote-text-secondary)]"
                    : highInfo.hardware_check.level === "caution"
                      ? "border-amber-500/25 bg-amber-500/[0.06] text-amber-800 dark:text-amber-200"
                      : "border-red-500/25 bg-red-500/[0.06] text-red-700 dark:text-red-300"
                }`}
              >
                <div className="font-medium">
                  {highInfo.hardware_check.headline}
                </div>
                {highInfo.hardware_check.reasons.length > 0 && (
                  <ul className="mt-1 space-y-0.5 text-[10.5px] opacity-90">
                    {highInfo.hardware_check.reasons.map((reason, idx) => (
                      <li key={idx}>· {reason}</li>
                    ))}
                  </ul>
                )}
              </div>
            )}

            {cautionConfirmPreset === "fun-asr-nano-2512-int8" && (
              <div
                onClick={(e) => e.stopPropagation()}
                className="mt-2.5 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-500/35 bg-amber-500/[0.09] px-3 py-2 text-[11.5px]"
              >
                <span className="text-amber-800 dark:text-amber-200">
                  {t("settings.voice.highCautionConfirm")}
                </span>
                <div className="flex shrink-0 items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => setCautionConfirmPreset(null)}
                    className="rounded-md px-2 py-0.5 text-[11px] text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)]"
                  >
                    {t("common.cancel")}
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      void handleDownloadAsrPreset(
                        "fun-asr-nano-2512-int8",
                        highInfo,
                        true,
                      )
                    }
                    className="rounded-md bg-amber-600 px-2.5 py-0.5 text-[11px] font-medium text-white hover:bg-amber-700"
                  >
                    {t("settings.voice.confirmContinueDownload")}
                  </button>
                </div>
              </div>
            )}

            {highDownloading && asrDownloadProgress && (
              <div className="mt-2.5 space-y-1">
                <div className="h-1.5 w-full overflow-hidden rounded-full bg-[var(--mote-border)]">
                  <div
                    className="h-full origin-left rounded-full bg-[var(--mote-accent)] transition-transform duration-150"
                    style={{ transform: `scaleX(${dlPct / 100})` }}
                  />
                </div>
                <div className="flex items-center justify-between font-mono text-[10.5px] text-[var(--mote-text-muted)]">
                  <span className="truncate">
                    {asrDownloadProgress.message ||
                      `${asrDownloadProgress.file_name} (${asrDownloadProgress.file_index}/${asrDownloadProgress.total_files})`}
                  </span>
                  <span className="shrink-0 tabular-nums">
                    {formatBytesMb(asrDownloadProgress.downloaded_bytes)} /{" "}
                    {formatBytesMb(asrDownloadProgress.total_bytes)}
                  </span>
                </div>
              </div>
            )}

            {highSmoke && (
              <div
                onClick={(e) => e.stopPropagation()}
                className={`mt-2.5 flex flex-wrap items-center justify-between gap-2 rounded-lg border px-2.5 py-2 text-[11px] ${
                  highSmoke.ok
                    ? "border-emerald-500/25 bg-emerald-500/[0.06] text-emerald-700 dark:text-emerald-300"
                    : "border-red-500/30 bg-red-500/[0.08] text-red-600 dark:text-red-400"
                }`}
              >
                <div className="min-w-0 flex-1">
                  <div className="font-medium">
                    {highSmoke.ok
                      ? t("settings.voice.highSmokePass", {
                          load: highSmoke.load_ms,
                          infer: highSmoke.infer_ms,
                          rtf: highSmoke.rtf.toFixed(3),
                        })
                      : t("settings.voice.highSmokeFail", {
                          msg:
                            highSmoke.message ||
                            t("settings.voice.highInferFailed"),
                        })}
                  </div>
                  {highSmoke.ok && highSmoke.message && (
                    <div className="mt-0.5 text-[10.5px] opacity-85">
                      {highSmoke.message}
                    </div>
                  )}
                </div>
                {!highSmoke.ok && (
                  <button
                    type="button"
                    disabled={deletingAsrPreset === "fun-asr-nano-2512-int8"}
                    onClick={() => void handleRollbackHighPresetToLight()}
                    className="shrink-0 rounded-md bg-red-600 px-2.5 py-1 text-[11px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-50"
                  >
                    {t("settings.voice.deleteAndFallback")}
                  </button>
                )}
              </div>
            )}
          </div>

          {/* 档位三：第三方云端 ASR API */}
          <div
            role="button"
            tabIndex={0}
            onClick={() => {
              if (activeAsrPreset !== "remote-api") {
                void commitPatch({ asr_preset: "remote-api" });
              }
            }}
            onKeyDown={(e) => {
              if (isImeComposing(e)) return;
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                if (activeAsrPreset !== "remote-api") {
                  void commitPatch({ asr_preset: "remote-api" });
                }
              }
            }}
            className={`w-full cursor-pointer rounded-xl border p-3.5 text-left transition-colors ${
              activeAsrPreset === "remote-api"
                ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)]/45"
                : "border-[var(--mote-border)] hover:bg-[var(--mote-hover)]"
            }`}
          >
            <div className="flex items-start justify-between gap-2">
              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-1.5">
                  <Cloud className="h-3.5 w-3.5 text-[var(--mote-accent)]" />
                  <span className="font-medium text-[var(--mote-text)]">
                    {t("settings.voice.cloudTitle")}
                  </span>
                  <span className="rounded-full bg-[var(--mote-paper)] px-2 py-0.5 text-[10.5px] text-[var(--mote-accent)] ring-1 ring-[var(--mote-border)]">
                    {t("voice.openaiCompatible")}
                  </span>
                </div>
                <div className="mt-0.5 flex flex-wrap items-center gap-2 text-[11px] text-[var(--mote-text-muted)]">
                  <span>{t("settings.voice.zeroLocalModel")}</span>
                  <span>·</span>
                  {remoteReady ? (
                    <span className="font-medium text-emerald-600 dark:text-emerald-400">
                      {t("settings.voice.configuredModel", {
                        model: asrModel,
                      })}
                    </span>
                  ) : (
                    <span>{t("settings.voice.pendingConfigApi")}</span>
                  )}
                </div>
              </div>

              {activeAsrPreset !== "remote-api" && (
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    void commitPatch({ asr_preset: "remote-api" });
                  }}
                  className="shrink-0 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1 text-[11px] text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                >
                  {t("settings.voice.configApi")}
                </button>
              )}
            </div>

            <p className="mt-1.5 text-[11.5px] leading-relaxed text-[var(--mote-text-secondary)]">
              {t("settings.voice.cloudDesc")}
            </p>

            {activeAsrPreset === "remote-api" && (
              <div
                onClick={(e) => e.stopPropagation()}
                className="mt-3 space-y-2.5 border-t border-[var(--mote-border)] pt-3"
              >
                <div className="flex flex-wrap items-center gap-1.5">
                  {ASR_PROVIDER_PRESETS.map((provider) => {
                    const selected = asrProviderId === provider.id;
                    return (
                      <button
                        key={provider.id}
                        type="button"
                        onClick={() => handleSelectAsrProvider(provider.id)}
                        className={`rounded-full border px-2.5 py-1 text-[11.5px] transition-colors ${
                          selected
                            ? "border-[var(--mote-accent)] bg-[var(--mote-accent)] font-medium text-white"
                            : "border-[var(--mote-border-strong)] bg-[var(--mote-surface)] text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                        }`}
                      >
                        {provider.shortName}
                      </button>
                    );
                  })}
                </div>

                <div className="space-y-1">
                  <label className="text-[11px] text-[var(--mote-text-muted)]">
                    Base URL
                  </label>
                  <input
                    type="text"
                    value={asrBaseUrl}
                    onChange={(e) => {
                      setAsrApiTestFeedback(null);
                      setAsrBaseUrl(e.target.value);
                    }}
                    onBlur={() =>
                      void commitAsrField("asr_api_base_url", asrBaseUrl)
                    }
                    onKeyDown={(e) => {
                      if (isImeComposing(e)) return;
                      if (e.key === "Enter") e.currentTarget.blur();
                    }}
                    placeholder={
                      activeAsrProvider.baseUrlPlaceholder ??
                      activeAsrProvider.baseUrl
                    }
                    className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] px-3 py-1.5 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                  />
                </div>

                <div className="space-y-1">
                  <label className="text-[11px] text-[var(--mote-text-muted)]">
                    API Key
                  </label>
                  <div className="relative">
                    <input
                      type={showAsrApiKey ? "text" : "password"}
                      value={asrApiKey}
                      onChange={(e) => {
                        setAsrApiTestFeedback(null);
                        setAsrApiKey(e.target.value);
                      }}
                      onBlur={() =>
                        void commitAsrField("asr_api_key", asrApiKey)
                      }
                      onKeyDown={(e) => {
                        if (isImeComposing(e)) return;
                        if (e.key === "Enter") e.currentTarget.blur();
                      }}
                      placeholder={
                        activeAsrProvider.apiKeyPlaceholder ?? "API Key"
                      }
                      className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] py-1.5 pl-3 pr-9 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                    />
                    <button
                      type="button"
                      onClick={() => setShowAsrApiKey((v) => !v)}
                      title={
                        showAsrApiKey
                          ? t("settings.ai.hideApiKey")
                          : t("settings.ai.showApiKey")
                      }
                      className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-1 text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                    >
                      {showAsrApiKey ? (
                        <EyeOff className="h-3.5 w-3.5" />
                      ) : (
                        <Eye className="h-3.5 w-3.5" />
                      )}
                    </button>
                  </div>
                </div>

                <div className="space-y-1">
                  <label className="text-[11px] text-[var(--mote-text-muted)]">
                    {t("settings.voice.modelNameLabel")}
                  </label>
                  {!asrCustomModelInput &&
                  activeAsrProvider.models.length > 0 ? (
                    <div className="relative">
                      <select
                        aria-label={t("settings.voice.selectAsrModelAria")}
                        value={
                          activeAsrProvider.models.some(
                            (m) => m.id === asrModel,
                          )
                            ? asrModel
                            : "__custom__"
                        }
                        onChange={(e) => {
                          setAsrApiTestFeedback(null);
                          if (e.target.value === "__custom__") {
                            setAsrCustomModelInput(true);
                          } else {
                            const next = e.target.value;
                            setAsrModel(next);
                            void commitPatch({ asr_api_model: next || null });
                          }
                        }}
                        className="w-full appearance-none rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] py-1.5 pl-3 pr-8 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                      >
                        {activeAsrProvider.models.map((m) => (
                          <option key={m.id} value={m.id}>
                            {m.label ?? m.id}
                          </option>
                        ))}
                        <option value="__custom__">
                          {t("settings.ai.customModelOption")}
                        </option>
                      </select>
                      <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--mote-text-muted)]" />
                    </div>
                  ) : (
                    <div className="flex items-center gap-1.5">
                      <input
                        type="text"
                        value={asrModel}
                        onChange={(e) => {
                          setAsrApiTestFeedback(null);
                          setAsrModel(e.target.value);
                        }}
                        onBlur={() =>
                          void commitAsrField("asr_api_model", asrModel)
                        }
                        onKeyDown={(e) => {
                          if (isImeComposing(e)) return;
                          if (e.key === "Enter") e.currentTarget.blur();
                        }}
                        placeholder={
                          activeAsrProvider.modelPlaceholder ??
                          t("settings.voice.asrModelPlaceholder")
                        }
                        className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] px-3 py-1.5 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                      />
                      {activeAsrProvider.models.length > 0 && (
                        <button
                          type="button"
                          onClick={() => {
                            setAsrCustomModelInput(false);
                            if (
                              !activeAsrProvider.models.some(
                                (m) => m.id === asrModel,
                              )
                            ) {
                              setAsrModel(activeAsrProvider.defaultModel);
                              void commitPatch({
                                asr_api_model: activeAsrProvider.defaultModel,
                              });
                            }
                          }}
                          className="shrink-0 rounded-lg border border-[var(--mote-border)] px-2 py-1.5 text-[11px] text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                        >
                          {t("common.list")}
                        </button>
                      )}
                    </div>
                  )}
                </div>

                <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                  <button
                    type="button"
                    disabled={testingAsrApi}
                    onClick={() => void handleTestAsrApi()}
                    className="flex items-center gap-1.5 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] px-2.5 py-1.5 text-[11.5px] font-medium text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-50"
                  >
                    <PlugZap
                      className={`h-3.5 w-3.5 ${
                        testingAsrApi
                          ? "animate-pulse text-[var(--mote-accent)]"
                          : ""
                      }`}
                    />
                    <span>
                      {testingAsrApi
                        ? t("settings.voice.testingConnection")
                        : t("settings.voice.testConnection")}
                    </span>
                  </button>

                  {asrApiTestFeedback ? (
                    <span
                      className={`min-w-0 truncate text-[11.5px] font-medium ${
                        asrApiTestFeedback.ok
                          ? "text-emerald-600 dark:text-emerald-400"
                          : "text-red-500"
                      }`}
                      title={asrApiTestFeedback.text}
                    >
                      {asrApiTestFeedback.ok ? "✓ " : "✕ "}
                      {asrApiTestFeedback.text}
                    </span>
                  ) : (
                    <span className="text-[11px] text-[var(--mote-text-muted)]">
                      {activeAsrProvider.hint}
                    </span>
                  )}
                </div>
              </div>
            )}
          </div>

          {/* 仅录音模式轻入口 */}
          <div className="flex items-center justify-between px-1 text-[11.5px] text-[var(--mote-text-muted)]">
            <span>
              {activeAsrPreset === "disabled"
                ? t("settings.voice.disabledNoticeOn")
                : t("settings.voice.disabledNoticeOff")}
            </span>
            <button
              type="button"
              onClick={() =>
                void commitPatch({
                  asr_preset:
                    activeAsrPreset === "disabled"
                      ? "sense-voice-small-int8"
                      : "disabled",
                })
              }
              className="shrink-0 text-[var(--mote-accent)] hover:underline"
            >
              {activeAsrPreset === "disabled"
                ? t("settings.voice.restoreLight")
                : t("settings.voice.recordOnlyMode")}
            </button>
          </div>
        </div>
      </SettingsSection>

      <div className="h-px bg-[var(--mote-border)]" />

      {/* 公共识别参数：语言 + 专业热词（同时支持 Fun-ASR-Nano 本地高精度与云端 API） */}
      <SettingsSection title={t("settings.voice.paramsSection")}>
        <FieldGroup
          label={t("settings.voice.asrLangLabel")}
          hint={t("settings.voice.asrLangHint")}
        >
          <div className="relative max-w-[320px]">
            <select
              aria-label={t("settings.voice.asrLangLabel")}
              value={config.asr_language ?? "auto"}
              onChange={(e) =>
                void commitPatch({ asr_language: e.target.value })
              }
              className="w-full appearance-none rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] py-1.5 pl-3 pr-8 text-[12.5px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
            >
              {ASR_LANGUAGE_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {t(opt.labelKey)}
                </option>
              ))}
            </select>
            <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--mote-text-muted)]" />
          </div>
        </FieldGroup>

        <FieldGroup
          label={t("settings.voice.hotwordsLabel")}
          hint={
            activeAsrPreset === "sense-voice-small-int8"
              ? t("settings.voice.hotwordsLightNote")
              : t("settings.voice.hotwordsHint")
          }
        >
          <input
            type="text"
            value={hotwords}
            onChange={(e) => setHotwords(e.target.value)}
            onBlur={() => void commitAsrField("asr_api_prompt", hotwords)}
            onKeyDown={(e) => {
              if (isImeComposing(e)) return;
              if (e.key === "Enter") e.currentTarget.blur();
            }}
            placeholder={t("settings.voice.hotwordsPlaceholder")}
            className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] px-3 py-1.5 text-[12.5px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
          />
        </FieldGroup>
      </SettingsSection>
    </div>
  );
}
