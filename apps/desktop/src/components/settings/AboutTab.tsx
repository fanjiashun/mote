import { useEffect, useRef, useState } from "react";
import {
  AlertCircle,
  Check,
  CheckCircle2,
  Copy,
  Download,
  ExternalLink,
  RefreshCw,
  RotateCcw,
  Sparkles,
} from "lucide-react";
import { useI18n } from "@/i18n";
import { useMoteStore } from "@/store/useMoteStore";
import type { GlobalConfig } from "@/types/mote";
import {
  formatBytesMb,
  SettingListCard,
  SettingRow,
  SettingsSection,
  type CommitConfigPatch,
} from "./SettingsShared";

interface AboutTabProps {
  config: GlobalConfig;
  commitPatch: CommitConfigPatch;
}

function formatDateTime(iso: string | null | undefined, locale: string): string {
  if (!iso) return "";
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return iso;
  try {
    return new Intl.DateTimeFormat(locale, {
      year: "numeric",
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    }).format(new Date(ms));
  } catch {
    return new Date(ms).toLocaleString();
  }
}

function formatShortDate(iso: string | null | undefined, locale: string): string {
  if (!iso) return "";
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return iso;
  try {
    return new Intl.DateTimeFormat(locale, {
      year: "numeric",
      month: "short",
      day: "numeric",
    }).format(new Date(ms));
  } catch {
    return new Date(ms).toLocaleDateString();
  }
}

export function AboutTab({ config, commitPatch }: AboutTabProps) {
  const { t, locale } = useI18n();
  const appInfo = useMoteStore((s) => s.appInfo);
  const updateState = useMoteStore((s) => s.updateState);
  const activeRecording = useMoteStore((s) => s.activeRecording);
  const refreshAppInfo = useMoteStore((s) => s.refreshAppInfo);
  const checkForUpdates = useMoteStore((s) => s.checkForUpdates);
  const downloadUpdate = useMoteStore((s) => s.downloadUpdate);
  const installUpdateAndRestart = useMoteStore((s) => s.installUpdateAndRestart);
  const ignoreAvailableUpdate = useMoteStore((s) => s.ignoreAvailableUpdate);
  const openReleasePage = useMoteStore((s) => s.openReleasePage);
  const showNotice = useMoteStore((s) => s.showNotice);

  const [copiedInfo, setCopiedInfo] = useState(false);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    if (!appInfo) {
      void refreshAppInfo();
    }
  }, [appInfo, refreshAppInfo]);

  useEffect(() => {
    return () => {
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
    };
  }, []);

  const rawVersion =
    appInfo?.version?.trim() || updateState?.current_version?.trim() || "";
  const currentVersion = rawVersion || "—";
  const status = updateState?.status ?? "idle";
  const available = updateState?.available ?? null;
  const isChecking = status === "checking";
  const isDownloading = status === "downloading";
  const isReadyToInstall = status === "ready_to_install";
  const isInstalling = status === "installing";
  const isUpToDate = status === "up_to_date";
  const isError = status === "error";
  const hasAvailable = Boolean(
    available &&
      (status === "available" ||
        status === "downloading" ||
        status === "ready_to_install" ||
        status === "installing"),
  );

  const isIgnored = Boolean(
    available?.version &&
      config.ignored_update_version?.trim() === available.version.trim(),
  );

  const autoCheckEnabled = config.auto_check_updates !== false;
  const inAppReady = Boolean(appInfo?.in_app_update_ready);

  const handlePrimaryAction = async () => {
    if (isChecking || isDownloading || isInstalling) return;
    if (isReadyToInstall) {
      await installUpdateAndRestart();
      return;
    }
    if (status === "available" && available) {
      if (available.mode === "in_app") {
        await downloadUpdate();
      } else {
        await openReleasePage(available.download_url || available.release_url);
      }
      return;
    }
    await checkForUpdates(true);
  };

  const handleToggleIgnore = async () => {
    if (!available?.version) return;
    if (isIgnored) {
      await commitPatch({ ignored_update_version: null });
    } else {
      await ignoreAvailableUpdate(available.version);
    }
  };

  const handleCopyDiagnostics = async () => {
    const lines = [
      `Mote ${rawVersion ? `v${rawVersion}` : "(version pending)"}${appInfo?.is_dev ? " (dev)" : ""}`,
      `Platform: ${appInfo?.platform_label ?? "macOS"} (${appInfo?.os ?? "macos"}/${appInfo?.arch ?? "unknown"})`,
      ...(appInfo?.cli_version ? [`CLI: v${appInfo.cli_version}`] : []),
      `Updater: ${inAppReady ? "in-app (minisign)" : "github-releases"}`,
    ];
    try {
      await navigator.clipboard.writeText(lines.join("\n"));
      setCopiedInfo(true);
      showNotice(t("settings.about.copiedInfoNotice"));
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = setTimeout(() => {
        copiedTimerRef.current = null;
        setCopiedInfo(false);
      }, 1600);
    } catch {
      showNotice(t("ctx.copyFailed"));
    }
  };

  const primaryButtonLabel = (() => {
    if (isChecking) return t("settings.about.checking");
    if (isDownloading) {
      return typeof updateState?.progress_percent === "number"
        ? t("settings.about.downloading", { pct: updateState.progress_percent })
        : t("settings.about.downloadingShort");
    }
    if (isReadyToInstall) return t("settings.about.installAndRestart");
    if (isInstalling) return t("settings.about.installing");
    if (status === "available" && available) {
      return available.mode === "in_app"
        ? t("settings.about.downloadNow")
        : t("settings.about.openDownload");
    }
    return t("settings.about.checkNow");
  })();

  const isPrimaryAccent =
    isReadyToInstall || (status === "available" && Boolean(available));
  const isPrimaryDisabled =
    isChecking ||
    isDownloading ||
    isInstalling ||
    (isReadyToInstall && Boolean(activeRecording));

  const pct =
    typeof updateState?.progress_percent === "number"
      ? Math.max(0, Math.min(100, updateState.progress_percent))
      : null;

  return (
    <div className="space-y-6">
      {/* 顶部版本与更新状态卡片 */}
      <div className="overflow-hidden rounded-xl border border-[var(--mote-border)] bg-[var(--mote-surface)]">
        <div className="flex flex-col gap-4 p-5 sm:flex-row sm:items-center sm:justify-between">
          <div className="flex min-w-0 items-start gap-3.5">
            <div className="flex h-11 w-11 shrink-0 items-center justify-center rounded-xl border border-[var(--mote-border)] bg-[var(--mote-paper)] text-[17px] font-semibold tracking-tight text-[var(--mote-accent)] shadow-xs">
              M
            </div>
            <div className="min-w-0">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="text-[15px] font-semibold text-[var(--mote-text)]">
                  {appInfo?.name ?? "Mote"}
                </h3>
                <span className="rounded-md bg-[var(--mote-hover)] px-1.5 py-0.5 font-mono text-[11.5px] font-medium text-[var(--mote-text)]">
                  {rawVersion ? `v${rawVersion}` : currentVersion}
                </span>
                {appInfo?.is_dev && (
                  <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-[10.5px] font-medium text-amber-700 dark:text-amber-300">
                    {t("settings.about.devBadge")}
                  </span>
                )}
              </div>
              <p className="mt-1 text-[12px] text-[var(--mote-text-secondary)]">
                {t("settings.about.tagline")}
              </p>
              <div className="mt-2 flex flex-wrap items-center gap-x-2.5 gap-y-1 font-mono text-[11px] text-[var(--mote-text-muted)]">
                <span>{appInfo?.platform_label ?? "macOS"}</span>
                {appInfo?.cli_version && (
                  <>
                    <span className="opacity-40">·</span>
                    <span>
                      {t("settings.about.cliVersion", {
                        version: appInfo.cli_version,
                      })}
                    </span>
                  </>
                )}
                <span className="opacity-40">·</span>
                <span>
                  {updateState?.last_checked_at
                    ? t("settings.about.lastChecked", {
                        time: formatDateTime(updateState.last_checked_at, locale),
                      })
                    : t("settings.about.neverChecked")}
                </span>
              </div>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              disabled={isPrimaryDisabled}
              onClick={() => void handlePrimaryAction()}
              className={`inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-[12px] font-medium transition-colors disabled:opacity-55 ${
                isPrimaryAccent
                  ? "bg-[var(--mote-accent)] text-white hover:opacity-90"
                  : "border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] text-[var(--mote-text)] hover:bg-[var(--mote-hover)]"
              }`}
            >
              {isChecking || isInstalling ? (
                <RefreshCw className="h-3.5 w-3.5 animate-spin" />
              ) : isReadyToInstall ? (
                <RotateCcw className="h-3.5 w-3.5" />
              ) : status === "available" && available ? (
                available.mode === "in_app" ? (
                  <Download className="h-3.5 w-3.5" />
                ) : (
                  <ExternalLink className="h-3.5 w-3.5" />
                )
              ) : (
                <RefreshCw className="h-3.5 w-3.5" />
              )}
              <span>{primaryButtonLabel}</span>
            </button>
          </div>
        </div>

        {/* 已是最新状态条 */}
        {isUpToDate && (
          <div className="flex items-center justify-between gap-2 border-t border-[var(--mote-border)] bg-emerald-500/[0.06] px-5 py-2.5 text-[12px] text-emerald-700 dark:text-emerald-400">
            <span className="flex items-center gap-1.5">
              <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
              <span>
                {t("settings.about.upToDate", { version: currentVersion })}
              </span>
            </span>
          </div>
        )}

        {/* 检查或下载错误状态条 */}
        {isError && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-[var(--mote-border)] bg-amber-500/[0.08] px-5 py-3 text-[12px] text-amber-800 dark:text-amber-300">
            <span className="flex min-w-0 items-start gap-2">
              <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span className="break-words">
                {updateState?.error || t("settings.about.checkFailedFallback")}
              </span>
            </span>
            <button
              type="button"
              onClick={() => void openReleasePage(appInfo?.releases_url)}
              className="inline-flex shrink-0 items-center gap-1 rounded-md border border-amber-500/30 bg-[var(--mote-paper)]/80 px-2.5 py-1 text-[11.5px] font-medium text-amber-800 transition-colors hover:bg-[var(--mote-paper)] dark:text-amber-200"
            >
              <span>{t("settings.about.viewReleasePage")}</span>
              <ExternalLink className="h-3 w-3" />
            </button>
          </div>
        )}

        {/* 发现新版本 / 下载中 / 待安装 详情区 */}
        {hasAvailable && available && (
          <div className="space-y-3 border-t border-[var(--mote-border)] bg-[var(--mote-list)]/45 px-5 py-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <Sparkles className="h-3.5 w-3.5 text-[var(--mote-accent)]" />
                <span className="text-[13px] font-medium text-[var(--mote-text)]">
                  {isReadyToInstall
                    ? t("settings.about.readyToInstallTitle", {
                        version: available.version,
                      })
                    : t("settings.about.availableTitle", {
                        version: available.version,
                      })}
                </span>
                {isIgnored && (
                  <span className="rounded bg-[var(--mote-hover)] px-1.5 py-0.5 text-[10.5px] text-[var(--mote-text-muted)]">
                    {t("settings.about.ignoredBadge")}
                  </span>
                )}
              </div>
              <div className="flex items-center gap-2 font-mono text-[11px] text-[var(--mote-text-muted)]">
                {available.pub_date && (
                  <span>{formatShortDate(available.pub_date, locale)}</span>
                )}
                {available.asset_size ? (
                  <>
                    <span className="opacity-40">·</span>
                    <span>{formatBytesMb(available.asset_size)}</span>
                  </>
                ) : null}
              </div>
            </div>

            {isReadyToInstall && (
              <p className="text-[12px] text-[var(--mote-text-secondary)]">
                {t("settings.about.readyToInstallHint")}
              </p>
            )}

            {isReadyToInstall && activeRecording && (
              <div className="flex items-center gap-2 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-[12px] text-amber-800 dark:text-amber-300">
                <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                <span>{t("settings.about.recordingBlocksInstall")}</span>
              </div>
            )}

            {isDownloading && (
              <div className="space-y-1.5">
                <div className="h-1.5 w-full overflow-hidden rounded-full bg-[var(--mote-hover)]">
                  <div
                    className="h-full rounded-full bg-[var(--mote-accent)] transition-[width] duration-150"
                    style={{ width: `${pct ?? 18}%` }}
                  />
                </div>
                <div className="flex items-center justify-between font-mono text-[11px] text-[var(--mote-text-muted)]">
                  <span>
                    {formatBytesMb(updateState?.downloaded_bytes ?? 0)}
                    {updateState?.total_bytes
                      ? ` / ${formatBytesMb(updateState.total_bytes)}`
                      : ""}
                  </span>
                  {pct !== null && <span>{pct}%</span>}
                </div>
              </div>
            )}

            <div className="rounded-lg border border-[var(--mote-border)] bg-[var(--mote-paper)] p-3">
              <div className="mb-1.5 text-[11px] font-medium uppercase tracking-wide text-[var(--mote-text-muted)]">
                {t("settings.about.releaseNotes")}
              </div>
              <div className="mote-scroll max-h-44 overflow-y-auto whitespace-pre-wrap text-[12px] leading-relaxed text-[var(--mote-text-secondary)]">
                {available.notes?.trim() || t("settings.about.noReleaseNotes")}
              </div>
            </div>

            {available.mode === "external_release" && (
              <p className="text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
                {t("settings.about.externalModeHint")}
              </p>
            )}

            <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
              <button
                type="button"
                onClick={() => void openReleasePage(available.release_url)}
                className="inline-flex items-center gap-1 text-[12px] text-[var(--mote-accent)] hover:underline"
              >
                <span>{t("settings.about.viewReleasePage")}</span>
                <ExternalLink className="h-3 w-3" />
              </button>

              <div className="flex items-center gap-2">
                {!isDownloading && !isInstalling && (
                  <button
                    type="button"
                    onClick={() => void handleToggleIgnore()}
                    className="rounded-md px-2 py-1 text-[11.5px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                  >
                    {isIgnored
                      ? t("settings.about.unignoreVersion")
                      : t("settings.about.ignoreVersion")}
                  </button>
                )}
                {!isChecking && !isDownloading && !isInstalling && (
                  <button
                    type="button"
                    onClick={() => void checkForUpdates(true)}
                    className="rounded-md px-2 py-1 text-[11.5px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                  >
                    {t("common.refresh")}
                  </button>
                )}
              </div>
            </div>
          </div>
        )}
      </div>

      {/* 更新偏好 */}
      <SettingsSection title={t("settings.about.preferencesSection")}>
        <SettingListCard>
          <SettingRow
            label={t("settings.about.autoCheckLabel")}
            hint={t("settings.about.autoCheckHint")}
          >
            <button
              type="button"
              role="switch"
              aria-checked={autoCheckEnabled}
              onClick={() =>
                void commitPatch({ auto_check_updates: !autoCheckEnabled })
              }
              className={`relative h-5 w-9 shrink-0 rounded-full transition-colors ${
                autoCheckEnabled
                  ? "bg-[var(--mote-accent)]"
                  : "bg-[var(--mote-border-strong)]"
              }`}
            >
              <span
                className={`block h-4 w-4 rounded-full bg-white shadow-xs transition-transform duration-150 ${
                  autoCheckEnabled ? "translate-x-[18px]" : "translate-x-[2px]"
                }`}
              />
            </button>
          </SettingRow>

          <SettingRow
            label={t("settings.about.channelLabel")}
            hint={
              inAppReady
                ? t("settings.about.channelInApp")
                : t("settings.about.channelExternal")
            }
            stackOnSmall
          >
            <span className="inline-flex items-center rounded-full border border-[var(--mote-border)] bg-[var(--mote-paper)] px-2.5 py-0.5 text-[11px] font-medium text-[var(--mote-text-secondary)]">
              {inAppReady
                ? t("settings.about.channelStatusReady")
                : t("settings.about.channelStatusExternal")}
            </span>
          </SettingRow>
        </SettingListCard>
      </SettingsSection>

      {/* 关于与资源链接 */}
      <SettingsSection title={t("settings.about.resourcesSection")}>
        <SettingListCard>
          <SettingRow
            label={t("settings.about.repoLabel")}
            hint={t("settings.about.repoHint")}
          >
            <button
              type="button"
              onClick={() => void openReleasePage(appInfo?.repository_url)}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1 text-[12px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
            >
              <span>{t("settings.about.openLink")}</span>
              <ExternalLink className="h-3 w-3 text-[var(--mote-text-muted)]" />
            </button>
          </SettingRow>

          <SettingRow
            label={t("settings.about.releasesLabel")}
            hint={t("settings.about.releasesHint")}
          >
            <button
              type="button"
              onClick={() => void openReleasePage(appInfo?.releases_url)}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1 text-[12px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
            >
              <span>{t("settings.about.openLink")}</span>
              <ExternalLink className="h-3 w-3 text-[var(--mote-text-muted)]" />
            </button>
          </SettingRow>

          <SettingRow
            label={t("settings.about.diagnosticsLabel")}
            hint={t("settings.about.diagnosticsHint")}
          >
            <button
              type="button"
              onClick={() => void handleCopyDiagnostics()}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-2.5 py-1 text-[12px] text-[var(--mote-text)] transition-colors hover:bg-[var(--mote-hover)]"
            >
              {copiedInfo ? (
                <Check className="h-3 w-3 text-[var(--mote-accent)]" />
              ) : (
                <Copy className="h-3 w-3 text-[var(--mote-text-muted)]" />
              )}
              <span>
                {copiedInfo
                  ? t("common.copied")
                  : t("settings.about.copyInfo")}
              </span>
            </button>
          </SettingRow>
        </SettingListCard>
      </SettingsSection>
    </div>
  );
}
