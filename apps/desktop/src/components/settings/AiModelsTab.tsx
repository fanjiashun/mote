import { useEffect, useState } from "react";
import {
  ChevronDown,
  Cpu,
  Download,
  Eye,
  EyeOff,
  FolderOpen,
  Globe,
  PlugZap,
  RefreshCw,
  Trash2,
} from "lucide-react";
import { moteApi, subscribeEvent } from "@/lib/moteApi";
import { isImeComposing } from "@/lib/ime";
import {
  LLM_PROVIDER_PRESETS,
  detectLlmProviderId,
  getLlmProviderById,
} from "@/lib/llmProviders";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n, type TranslationKey } from "@/i18n";
import type {
  EcosystemStatus,
  EmbeddingPreset,
  GlobalConfig,
  ModelDownloadProgress,
  ModelPresetsSnapshot,
} from "@/types/mote";
import {
  FieldGroup,
  SettingsSection,
  formatBytesMb,
  type CommitConfigPatch,
} from "./SettingsShared";

const MODEL_PRESETS: Array<{
  id: EmbeddingPreset;
  name?: string;
  nameKey?: TranslationKey;
  badgeKey: TranslationKey;
  size: string;
  descKey: TranslationKey;
}> = [
  {
    id: "embedding-gemma300m-q4",
    name: "EmbeddingGemma-300M (Q4)",
    badgeKey: "settings.ai.embedGemmaBadge",
    size: "~220MB · 2048 ctx",
    descKey: "settings.ai.embedGemmaDesc",
  },
  {
    id: "bge-small-zh-v15-int8",
    name: "bge-small-zh-v1.5 (INT8)",
    badgeKey: "settings.ai.embedBgeBadge",
    size: "~25MB · 512 ctx",
    descKey: "settings.ai.embedBgeDesc",
  },
  {
    id: "qwen3-embedding06b-q4",
    name: "Qwen3-Embedding-0.6B (Q4)",
    badgeKey: "settings.ai.embedQwenBadge",
    size: "~380MB · 32K ctx",
    descKey: "settings.ai.embedQwenDesc",
  },
  {
    id: "lexical-only",
    nameKey: "settings.ai.embedLexicalName",
    badgeKey: "settings.ai.embedLexicalBadge",
    size: "0MB · <5ms",
    descKey: "settings.ai.embedLexicalDesc",
  },
];

interface AiModelsTabProps {
  config: GlobalConfig;
  eco: EcosystemStatus | null;
  modelSnapshot: ModelPresetsSnapshot | null;
  onModelSnapshotChange: (snap: ModelPresetsSnapshot | null) => void;
  commitPatch: CommitConfigPatch;
}

export function AiModelsTab({
  config,
  eco,
  modelSnapshot,
  onModelSnapshotChange,
  commitPatch,
}: AiModelsTabProps) {
  const { t } = useI18n();
  const showNotice = useMoteStore((s) => s.showNotice);

  // LLM 本地表单态
  const [llmProviderId, setLlmProviderId] = useState<string>(() =>
    detectLlmProviderId(config.llm_base_url, config.llm_model),
  );
  const [llmBaseUrl, setLlmBaseUrl] = useState(config.llm_base_url ?? "");
  const [llmModel, setLlmModel] = useState(config.llm_model ?? "");
  const [llmApiKey, setLlmApiKey] = useState(config.llm_api_key ?? "");
  const [customModelInput, setCustomModelInput] = useState(() => {
    const detected = detectLlmProviderId(config.llm_base_url, config.llm_model);
    const preset = getLlmProviderById(detected);
    const saved = (config.llm_model ?? "").trim();
    return detected === "custom" || (Boolean(saved) && !preset.models.some((m) => m.id === saved));
  });
  const [editingPresetUrl, setEditingPresetUrl] = useState(false);
  const [showApiKey, setShowApiKey] = useState(false);
  const [fetchedModels, setFetchedModels] = useState<string[]>([]);
  const [fetchingModels, setFetchingModels] = useState(false);
  const [testingLlm, setTestingLlm] = useState(false);
  const [llmTestFeedback, setLlmTestFeedback] = useState<{
    ok: boolean;
    text: string;
  } | null>(null);

  // 本地向量模型下载/清理态
  const [downloadingPreset, setDownloadingPreset] =
    useState<EmbeddingPreset | null>(null);
  const [downloadProgress, setDownloadProgress] =
    useState<ModelDownloadProgress | null>(null);
  const [deletingPreset, setDeletingPreset] = useState<EmbeddingPreset | null>(
    null,
  );

  // Hugging Face 镜像源本地输入态
  const [hfEndpoint, setHfEndpoint] = useState(config.hf_endpoint ?? "");

  // 精确同步外部配置字段变更（避免冲掉无关编辑态）
  useEffect(() => {
    setLlmBaseUrl(config.llm_base_url ?? "");
  }, [config.llm_base_url]);

  useEffect(() => {
    setLlmModel(config.llm_model ?? "");
  }, [config.llm_model]);

  useEffect(() => {
    setLlmApiKey(config.llm_api_key ?? "");
  }, [config.llm_api_key]);

  useEffect(() => {
    setHfEndpoint(config.hf_endpoint ?? "");
  }, [config.hf_endpoint]);

  useEffect(() => {
    return subscribeEvent<ModelDownloadProgress>(
      "model-download-progress",
      (payload) => {
        setDownloadProgress(payload);
      },
    );
  }, []);

  const activeProvider = getLlmProviderById(llmProviderId);

  const mergedModelOptions = (() => {
    const map = new Map<string, string>();
    for (const m of activeProvider.models) {
      map.set(m.id, m.label ?? m.id);
    }
    for (const id of fetchedModels) {
      if (!map.has(id)) {
        map.set(id, id);
      }
    }
    return Array.from(map.entries()).map(([id, label]) => ({ id, label }));
  })();

  const handleSelectProvider = (providerId: string) => {
    const next = getLlmProviderById(providerId);
    setLlmProviderId(providerId);
    setFetchedModels([]);
    setLlmTestFeedback(null);
    setEditingPresetUrl(false);

    if (providerId === "none") {
      setCustomModelInput(false);
      setLlmBaseUrl("");
      setLlmModel("");
      setLlmApiKey("");
      void commitPatch({
        llm_base_url: null,
        llm_model: null,
        llm_api_key: null,
      });
      return;
    }

    if (providerId === "custom") {
      setCustomModelInput(true);
      const wasPreset = LLM_PROVIDER_PRESETS.some(
        (p) => p.baseUrl && p.baseUrl === (config.llm_base_url ?? ""),
      );
      const nextUrl = wasPreset ? "" : llmBaseUrl;
      const nextModel = wasPreset ? "" : llmModel;
      setLlmBaseUrl(nextUrl);
      setLlmModel(nextModel);
      if (wasPreset) {
        void commitPatch({
          llm_base_url: null,
          llm_model: null,
        });
      }
      return;
    }

    setCustomModelInput(false);
    const nextUrl = next.baseUrl;
    const nextModel = next.defaultModel || "";
    const nextKey = next.requiresApiKey ? llmApiKey : "";
    setLlmBaseUrl(nextUrl);
    setLlmModel(nextModel);
    if (!next.requiresApiKey) setLlmApiKey("");
    void commitPatch({
      llm_base_url: nextUrl || null,
      llm_model: nextModel || null,
      llm_api_key: next.requiresApiKey ? nextKey.trim() || null : null,
    });
  };

  const commitLlmField = async (
    field: "llm_base_url" | "llm_model" | "llm_api_key",
    raw: string,
  ) => {
    const next = raw.trim() || null;
    const current = (config[field] ?? "").trim() || null;
    if (next === current) return;
    await commitPatch({ [field]: next });
  };

  const flushLlmInputs = async () => {
    const baseUrl = (llmBaseUrl.trim() || activeProvider.baseUrl || "").trim();
    const model = llmModel.trim();
    const apiKey = activeProvider.requiresApiKey ? llmApiKey.trim() || null : null;
    const patch: Partial<GlobalConfig> = {};
    if ((baseUrl || null) !== (config.llm_base_url ?? null)) {
      patch.llm_base_url = baseUrl || null;
    }
    if ((model || null) !== (config.llm_model ?? null)) {
      patch.llm_model = model || null;
    }
    if (apiKey !== (config.llm_api_key ?? null)) {
      patch.llm_api_key = apiKey;
    }
    if (Object.keys(patch).length > 0) {
      await commitPatch(patch);
    }
    return { baseUrl, model, apiKey };
  };

  const handleFetchModels = async () => {
    if (fetchingModels) return;
    const { baseUrl, apiKey } = await flushLlmInputs();
    if (!baseUrl) {
      setLlmTestFeedback({ ok: false, text: t("settings.ai.enterBaseUrl") });
      return;
    }
    setFetchingModels(true);
    setLlmTestFeedback(null);
    try {
      const list = await moteApi.fetchLlmModels({ baseUrl, apiKey });
      if (list.length === 0) {
        setLlmTestFeedback({
          ok: false,
          text: t("settings.ai.noModelsFetched"),
        });
      } else {
        setFetchedModels(list);
        setCustomModelInput(false);
        if (!llmModel || !list.includes(llmModel)) {
          setLlmModel(list[0]);
          void commitPatch({ llm_model: list[0] });
        }
        setLlmTestFeedback({
          ok: true,
          text: t("settings.ai.syncedModels", { count: list.length }),
        });
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setLlmTestFeedback({ ok: false, text: msg });
    } finally {
      setFetchingModels(false);
    }
  };

  const handleTestLlm = async () => {
    if (testingLlm) return;
    const { baseUrl, model, apiKey } = await flushLlmInputs();
    if (!baseUrl || !model) {
      setLlmTestFeedback({
        ok: false,
        text: t("settings.ai.fillProviderAndModel"),
      });
      return;
    }
    setTestingLlm(true);
    setLlmTestFeedback(null);
    try {
      const res = await moteApi.testLlmConnection({
        baseUrl,
        apiKey,
        model,
      });
      setLlmTestFeedback({
        ok: res.ok,
        text: res.message || t("settings.ai.connSuccess", { ms: res.latency_ms }),
      });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setLlmTestFeedback({ ok: false, text: msg });
    } finally {
      setTestingLlm(false);
    }
  };

  const handleDownloadModel = async (preset: EmbeddingPreset) => {
    if (downloadingPreset) return;
    setDownloadingPreset(preset);
    setDownloadProgress({
      preset,
      model_id: preset,
      stage: "downloading",
      file_name: t("settings.ai.connectingRepo"),
      file_index: 0,
      total_files: 1,
      downloaded_bytes: 0,
      total_bytes: 1,
      percent: 2,
      message: t("settings.ai.connectingSource"),
    });
    try {
      const endpoint = hfEndpoint.trim() || null;
      const updated = await moteApi.downloadModel(preset, endpoint);
      onModelSnapshotChange(updated);
      const latestCfg = await moteApi.getConfig();
      useMoteStore.setState({ config: latestCfg });
      showNotice(t("settings.ai.embedDownloadedNotice"));
    } catch (err) {
      const msg =
        err instanceof Error
          ? err.message
          : typeof err === "string"
            ? err
            : t("settings.ai.embedDownloadFailed");
      showNotice(msg);
    } finally {
      setDownloadingPreset(null);
      setDownloadProgress(null);
    }
  };

  const handleDeleteModel = async (preset: EmbeddingPreset) => {
    if (deletingPreset || downloadingPreset) return;
    setDeletingPreset(preset);
    try {
      const updated = await moteApi.deleteModel(preset);
      onModelSnapshotChange(updated);
      showNotice(t("settings.ai.cacheCleared"));
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      showNotice(t("settings.ai.clearCacheFailed", { msg }));
    } finally {
      setDeletingPreset(null);
    }
  };

  const commitHfEndpoint = async (raw?: string) => {
    const target = (raw !== undefined ? raw : hfEndpoint).trim() || null;
    setHfEndpoint(target ?? "");
    if (target === (config.hf_endpoint ?? null)) return;
    await commitPatch({ hf_endpoint: target });
  };

  const isCnMirror = (config.hf_endpoint ?? "").trim() === "https://hf-mirror.com";
  const isOfficialMirror = !(config.hf_endpoint ?? "").trim();

  const status = modelSnapshot?.status;
  const isRealDense = Boolean(status?.is_dense_semantic);
  const isFallback = Boolean(status?.fallback_reason);

  return (
    <div className="space-y-7">
      {/* 1. 大语言模型（置顶：全局服务于归类摘要、⌘K 问答与会议纪要） */}
      <SettingsSection
        title={t("settings.ai.llmSection")}
        description={t("settings.ai.llmHint")}
      >
        <div className="space-y-2.5 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-list)]/45 p-4">
          <div className="flex items-center gap-2">
            <div className="relative flex-1">
              <select
                aria-label={t("settings.ai.providerAria")}
                value={llmProviderId}
                onChange={(e) => handleSelectProvider(e.target.value)}
                className="w-full appearance-none rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] py-1.5 pl-3 pr-8 text-[12.5px] font-medium text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              >
                <option value="none">{t("settings.ai.providerNone")}</option>
                <optgroup label={t("settings.ai.providerCloudGroup")}>
                  {LLM_PROVIDER_PRESETS.filter((p) => p.group === "cloud").map(
                    (p) => (
                      <option key={p.id} value={p.id}>
                        {p.name}
                      </option>
                    ),
                  )}
                </optgroup>
                <optgroup label={t("settings.ai.providerLocalGroup")}>
                  {LLM_PROVIDER_PRESETS.filter((p) => p.group === "local").map(
                    (p) => (
                      <option key={p.id} value={p.id}>
                        {p.name}
                      </option>
                    ),
                  )}
                </optgroup>
                <optgroup label={t("settings.ai.providerCustomGroup")}>
                  <option value="custom">
                    {t("settings.ai.providerCustomOption")}
                  </option>
                </optgroup>
              </select>
              <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--mote-text-muted)]" />
            </div>

            {llmProviderId !== "none" && (
              <button
                type="button"
                disabled={testingLlm}
                onClick={() => void handleTestLlm()}
                title={t("settings.ai.testConnTooltip")}
                className="flex shrink-0 items-center gap-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] px-2.5 py-1.5 text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-50"
              >
                <PlugZap
                  className={`h-3.5 w-3.5 ${testingLlm ? "animate-pulse text-[var(--mote-accent)]" : ""}`}
                />
                <span>
                  {testingLlm ? t("settings.ai.testing") : t("settings.ai.test")}
                </span>
              </button>
            )}
          </div>

          {llmProviderId !== "none" && (
            <>
              {(llmProviderId === "custom" || editingPresetUrl) && (
                <input
                  type="text"
                  value={llmBaseUrl}
                  onChange={(e) => {
                    setLlmTestFeedback(null);
                    setLlmBaseUrl(e.target.value);
                  }}
                  onBlur={() => void commitLlmField("llm_base_url", llmBaseUrl)}
                  onKeyDown={(e) => {
                    if (isImeComposing(e)) return;
                    if (e.key === "Enter") e.currentTarget.blur();
                  }}
                  placeholder={
                    activeProvider.baseUrlPlaceholder ??
                    t("settings.ai.baseUrlPlaceholder")
                  }
                  className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] px-3 py-1.5 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                />
              )}

              <div className="flex items-center gap-2">
                {!customModelInput && mergedModelOptions.length > 0 ? (
                  <div className="relative flex-1">
                    <select
                      aria-label={t("settings.ai.selectModelAria")}
                      value={
                        mergedModelOptions.some((m) => m.id === llmModel)
                          ? llmModel
                          : "__custom__"
                      }
                      onChange={(e) => {
                        setLlmTestFeedback(null);
                        if (e.target.value === "__custom__") {
                          setCustomModelInput(true);
                        } else {
                          const next = e.target.value;
                          setLlmModel(next);
                          void commitPatch({ llm_model: next || null });
                        }
                      }}
                      className="w-full appearance-none rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] py-1.5 pl-3 pr-8 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                    >
                      {mergedModelOptions.map((m) => (
                        <option key={m.id} value={m.id}>
                          {m.label}
                        </option>
                      ))}
                      <option value="__custom__">
                        {t("settings.ai.customModelOption")}
                      </option>
                    </select>
                    <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--mote-text-muted)]" />
                  </div>
                ) : (
                  <div className="flex flex-1 items-center gap-1.5">
                    <input
                      type="text"
                      value={llmModel}
                      onChange={(e) => {
                        setLlmTestFeedback(null);
                        setLlmModel(e.target.value);
                      }}
                      onBlur={() => void commitLlmField("llm_model", llmModel)}
                      onKeyDown={(e) => {
                        if (isImeComposing(e)) return;
                        if (e.key === "Enter") e.currentTarget.blur();
                      }}
                      placeholder={
                        activeProvider.modelPlaceholder ??
                        t("settings.ai.modelIdPlaceholder")
                      }
                      className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] px-3 py-1.5 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                    />
                    {mergedModelOptions.length > 0 && (
                      <button
                        type="button"
                        onClick={() => {
                          setCustomModelInput(false);
                          if (
                            !mergedModelOptions.some((m) => m.id === llmModel)
                          ) {
                            const fallback = mergedModelOptions[0].id;
                            setLlmModel(fallback);
                            void commitPatch({ llm_model: fallback });
                          }
                        }}
                        title={t("settings.ai.backToListTooltip")}
                        className="shrink-0 rounded-lg border border-[var(--mote-border)] px-2 py-1.5 text-[11px] text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                      >
                        {t("common.list")}
                      </button>
                    )}
                  </div>
                )}

                <button
                  type="button"
                  disabled={fetchingModels}
                  onClick={() => void handleFetchModels()}
                  title={t("settings.ai.fetchModelsTooltip")}
                  className="flex h-[32px] w-[32px] shrink-0 items-center justify-center rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-50"
                >
                  <RefreshCw
                    className={`h-3.5 w-3.5 ${fetchingModels ? "animate-spin text-[var(--mote-accent)]" : ""}`}
                  />
                </button>
              </div>

              {activeProvider.requiresApiKey && (
                <div className="relative">
                  <input
                    type={showApiKey ? "text" : "password"}
                    value={llmApiKey}
                    onChange={(e) => {
                      setLlmTestFeedback(null);
                      setLlmApiKey(e.target.value);
                    }}
                    onBlur={() => void commitLlmField("llm_api_key", llmApiKey)}
                    onKeyDown={(e) => {
                      if (isImeComposing(e)) return;
                      if (e.key === "Enter") e.currentTarget.blur();
                    }}
                    placeholder={activeProvider.apiKeyPlaceholder ?? "API Key"}
                    className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] py-1.5 pl-3 pr-9 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
                  />
                  <button
                    type="button"
                    onClick={() => setShowApiKey((v) => !v)}
                    title={
                      showApiKey
                        ? t("settings.ai.hideApiKey")
                        : t("settings.ai.showApiKey")
                    }
                    className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-1 text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
                  >
                    {showApiKey ? (
                      <EyeOff className="h-3.5 w-3.5" />
                    ) : (
                      <Eye className="h-3.5 w-3.5" />
                    )}
                  </button>
                </div>
              )}

              <div className="flex items-center justify-between gap-2 text-[11px]">
                {llmProviderId !== "custom" ? (
                  <div className="flex min-w-0 items-center gap-1.5 text-[var(--mote-text-muted)]">
                    <span className="truncate font-mono">
                      {llmBaseUrl || activeProvider.baseUrl}
                    </span>
                    <button
                      type="button"
                      onClick={() => setEditingPresetUrl((v) => !v)}
                      className="shrink-0 text-[var(--mote-accent)] hover:underline"
                    >
                      {editingPresetUrl
                        ? t("common.collapse")
                        : t("settings.ai.editUrl")}
                    </button>
                  </div>
                ) : (
                  <span className="text-[var(--mote-text-muted)]">
                    {t("settings.ai.protocolsHint")}
                  </span>
                )}

                {llmTestFeedback && (
                  <span
                    className={`shrink-0 truncate font-medium ${
                      llmTestFeedback.ok
                        ? "text-emerald-600 dark:text-emerald-400"
                        : "text-red-500"
                    }`}
                    title={llmTestFeedback.text}
                  >
                    {llmTestFeedback.ok ? "✓ " : "✕ "}
                    {llmTestFeedback.text.length > 42
                      ? `${llmTestFeedback.text.slice(0, 42)}…`
                      : llmTestFeedback.text}
                  </span>
                )}
              </div>
            </>
          )}
        </div>
      </SettingsSection>

      <div className="h-px bg-[var(--mote-border)]" />

      {/* 2. 本地语义搜索模型（Embedding） */}
      <SettingsSection
        title={t("settings.ai.embedSection")}
        description={t("settings.ai.embedHint")}
      >
        {/* 当前真实生效的语义引擎状态条 */}
        <div
          className={`rounded-xl border px-4 py-3 ${
            isRealDense
              ? "border-emerald-500/30 bg-emerald-500/[0.06]"
              : isFallback
                ? "border-amber-500/35 bg-amber-500/[0.06]"
                : "border-[var(--mote-border)] bg-[var(--mote-list)]/55"
          }`}
        >
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <span
                className={`h-2 w-2 shrink-0 rounded-full ${
                  isRealDense
                    ? "bg-emerald-500"
                    : isFallback
                      ? "bg-amber-500"
                      : "bg-[var(--mote-accent)]"
                }`}
              />
              <Cpu className="h-3.5 w-3.5 text-[var(--mote-text-secondary)]" />
              <span className="text-[12.5px] font-medium text-[var(--mote-text)]">
                {status?.active_engine === "local-onnx"
                  ? t("settings.ai.onnxRunning", {
                      model: status.active_model_id,
                    })
                  : status?.active_engine === "remote-http"
                    ? t("settings.ai.remoteRunning", {
                        model: status.active_model_id,
                      })
                    : t("settings.ai.lexicalRunning")}
              </span>
            </div>
            <span className="rounded-full bg-[var(--mote-paper)] px-2 py-0.5 text-[10.5px] text-[var(--mote-text-secondary)] ring-1 ring-[var(--mote-border)]">
              {isRealDense
                ? t("settings.ai.semanticEnabled")
                : t("settings.ai.needDownloadWeights")}
            </span>
          </div>
          <p className="mt-1 text-[11.5px] text-[var(--mote-text-muted)]">
            {status?.fallback_reason
              ? status.fallback_reason
              : isRealDense
                ? t("settings.ai.semanticDesc")
                : t("settings.ai.lexicalDesc")}
          </p>
        </div>

        <div className="space-y-2.5">
          {MODEL_PRESETS.map((preset) => {
            const active = config.embedding_preset === preset.id;
            const info = modelSnapshot?.presets.find(
              (p) => p.preset === preset.id,
            );
            const isLexical = preset.id === "lexical-only";
            const downloaded = isLexical ? true : Boolean(info?.downloaded);
            const isDownloadingThis = downloadingPreset === preset.id;
            const progress = isDownloadingThis ? downloadProgress : null;
            const pct = Math.max(0, Math.min(100, progress?.percent ?? 0));

            return (
              <div
                key={preset.id}
                onClick={() => {
                  if (preset.id !== config.embedding_preset) {
                    void commitPatch(
                      { embedding_preset: preset.id },
                      { refreshModels: true },
                    );
                  }
                }}
                role="button"
                tabIndex={0}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    if (preset.id !== config.embedding_preset) {
                      void commitPatch(
                        { embedding_preset: preset.id },
                        { refreshModels: true },
                      );
                    }
                  }
                }}
                className={`w-full cursor-pointer rounded-xl border p-3.5 text-left transition-colors ${
                  active
                    ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)]/50"
                    : "border-[var(--mote-border)] hover:bg-[var(--mote-hover)]"
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-medium text-[var(--mote-text)]">
                        {preset.nameKey ? t(preset.nameKey) : preset.name}
                      </span>
                      <span className="rounded-full bg-[var(--mote-paper)] px-2 py-0.5 text-[10.5px] text-[var(--mote-accent)] ring-1 ring-[var(--mote-border)]">
                        {t(preset.badgeKey)}
                      </span>
                    </div>
                    <div className="mt-0.5 flex items-center gap-2 text-[11px] text-[var(--mote-text-muted)]">
                      <span>{preset.size}</span>
                      <span>·</span>
                      {isDownloadingThis ? (
                        <span className="font-medium text-[var(--mote-accent)]">
                          {progress?.stage === "reindexing"
                            ? t("settings.ai.rebuildingVectors")
                            : t("voice.downloadingPct", {
                                pct: pct.toFixed(0),
                              })}
                        </span>
                      ) : isLexical ? (
                        <span className="text-emerald-600 dark:text-emerald-400">
                          {t("settings.ai.builtinReady")}
                        </span>
                      ) : downloaded ? (
                        <span className="font-medium text-emerald-600 dark:text-emerald-400">
                          {t("settings.ai.readySize", {
                            size: formatBytesMb(info?.local_size_bytes),
                          })}
                        </span>
                      ) : (
                        <span>{t("settings.ai.notDownloaded")}</span>
                      )}
                    </div>
                  </div>

                  {!isLexical && (
                    <div
                      className="flex shrink-0 items-center gap-1.5"
                      onClick={(e) => e.stopPropagation()}
                    >
                      {!downloaded ? (
                        <button
                          type="button"
                          disabled={Boolean(downloadingPreset)}
                          onClick={() => void handleDownloadModel(preset.id)}
                          className="flex items-center gap-1 rounded-lg bg-[var(--mote-accent)] px-2.5 py-1 text-[11.5px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-50"
                        >
                          <Download className="h-3 w-3" />
                          <span>
                            {isDownloadingThis
                              ? t("settings.ai.downloading")
                              : t("settings.ai.downloadAndEnable")}
                          </span>
                        </button>
                      ) : (
                        <button
                          type="button"
                          disabled={
                            deletingPreset === preset.id ||
                            Boolean(downloadingPreset)
                          }
                          onClick={() => void handleDeleteModel(preset.id)}
                          title={t("settings.ai.clearCacheTooltip")}
                          className="flex items-center gap-1 rounded-lg border border-[var(--mote-border)] bg-[var(--mote-paper)] px-2 py-1 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:border-red-400/50 hover:text-red-500 disabled:opacity-50"
                        >
                          <Trash2 className="h-3 w-3" />
                          <span>{t("settings.ai.clearCache")}</span>
                        </button>
                      )}
                    </div>
                  )}
                </div>

                <p className="mt-1.5 text-[11.5px] leading-relaxed text-[var(--mote-text-secondary)]">
                  {t(preset.descKey)}
                </p>

                {isDownloadingThis && progress && (
                  <div className="mt-2.5 space-y-1">
                    <div className="h-1.5 w-full overflow-hidden rounded-full bg-[var(--mote-border)]">
                      <div
                        className="h-full origin-left rounded-full bg-[var(--mote-accent)] transition-transform duration-150"
                        style={{
                          transform: `scaleX(${Math.max(0.03, pct / 100)})`,
                        }}
                      />
                    </div>
                    <div className="flex items-center justify-between font-mono text-[10.5px] text-[var(--mote-text-muted)]">
                      <span className="truncate">
                        {progress.message ||
                          `${progress.file_name} (${progress.file_index}/${progress.total_files})`}
                      </span>
                      <span className="shrink-0 tabular-nums">
                        {formatBytesMb(progress.downloaded_bytes)} /{" "}
                        {formatBytesMb(progress.total_bytes)}
                      </span>
                    </div>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      </SettingsSection>

      <div className="h-px bg-[var(--mote-border)]" />

      {/* 3. 本地模型下载源与缓存目录（向量 + 语音共享基础设施） */}
      <SettingsSection title={t("settings.ai.infraSection")}>
        <FieldGroup
          label={t("settings.ai.hfMirrorLabel")}
          hint={t("settings.ai.hfMirrorHint")}
        >
          <div className="flex items-center gap-2">
            <div className="relative flex-1">
              <Globe className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--mote-text-muted)]" />
              <input
                type="text"
                value={hfEndpoint}
                onChange={(e) => setHfEndpoint(e.target.value)}
                onBlur={() => void commitHfEndpoint()}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === "Enter") e.currentTarget.blur();
                }}
                placeholder={t("settings.ai.hfMirrorPlaceholder")}
                className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] py-1.5 pl-8 pr-3 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
            </div>
            <button
              type="button"
              onClick={() => void commitHfEndpoint("https://hf-mirror.com")}
              className={`shrink-0 rounded-lg border px-2.5 py-1.5 text-[11.5px] transition-colors ${
                isCnMirror
                  ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)] font-medium text-[var(--mote-accent)]"
                  : "border-[var(--mote-border-strong)] bg-[var(--mote-surface)] text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
              }`}
            >
              {t("settings.ai.cnMirror")}
            </button>
            <button
              type="button"
              onClick={() => void commitHfEndpoint("")}
              className={`shrink-0 rounded-lg border px-2.5 py-1.5 text-[11.5px] transition-colors ${
                isOfficialMirror
                  ? "border-[var(--mote-accent)] bg-[var(--mote-accent-soft)] font-medium text-[var(--mote-accent)]"
                  : "border-[var(--mote-border)] text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
              }`}
            >
              {t("settings.ai.officialMirror")}
            </button>
          </div>
        </FieldGroup>

        <div className="flex items-center justify-between gap-3 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-list)]/55 px-3.5 py-2.5 text-[12px]">
          <div className="flex shrink-0 items-center gap-2 text-[var(--mote-text-secondary)]">
            <FolderOpen className="h-3.5 w-3.5 text-[var(--mote-text-muted)]" />
            <span>{t("settings.eco.modelCacheTitle")}</span>
          </div>
          <span className="min-w-0 truncate font-mono text-[11.5px] text-[var(--mote-text)]">
            {eco?.models_dir ?? "~/.config/mote/models"}
          </span>
        </div>
      </SettingsSection>
    </div>
  );
}
