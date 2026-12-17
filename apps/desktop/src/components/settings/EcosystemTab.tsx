import { useEffect, useRef, useState } from "react";
import { AlertCircle, Check, CheckCircle2, Copy, Download } from "lucide-react";
import { moteApi } from "@/lib/moteApi";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import type { EcosystemStatus } from "@/types/mote";
import { FieldGroup } from "./SettingsShared";

interface EcosystemTabProps {
  eco: EcosystemStatus | null;
  onEcoChange: (next: EcosystemStatus | null) => void;
}

export function EcosystemTab({ eco, onEcoChange }: EcosystemTabProps) {
  const { t } = useI18n();
  const showNotice = useMoteStore((s) => s.showNotice);

  const [copiedMcp, setCopiedMcp] = useState(false);
  const [installingSkill, setInstallingSkill] = useState(false);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
    };
  }, []);

  const handleCopyMcp = async () => {
    const json = eco?.mcp_json ?? eco?.mcp_config_json ?? "";
    if (!json) return;
    try {
      await navigator.clipboard.writeText(json);
      setCopiedMcp(true);
      showNotice(t("settings.eco.copiedMcpNotice"));
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = setTimeout(() => {
        copiedTimerRef.current = null;
        setCopiedMcp(false);
      }, 1600);
    } catch {
      showNotice(t("ctx.copyFailed"));
    }
  };

  const handleInstallSkill = async () => {
    setInstallingSkill(true);
    try {
      const res = await moteApi.installSkill();
      const updated = await moteApi.getEcosystemStatus();
      onEcoChange(updated);
      showNotice(res.message ?? t("settings.eco.skillInstalledNotice"));
    } catch (err) {
      showNotice(err instanceof Error ? err.message : String(err));
    } finally {
      setInstallingSkill(false);
    }
  };

  return (
    <div className="space-y-5">
      <div className="rounded-xl border border-[var(--mote-border)] bg-[var(--mote-list)]/55 p-4">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            {eco?.cli_installed ? (
              <CheckCircle2 className="h-4 w-4 text-[var(--mote-accent)]" />
            ) : (
              <AlertCircle className="h-4 w-4 text-[var(--mote-text-muted)]" />
            )}
            <span className="font-medium text-[var(--mote-text)]">
              {t("settings.eco.cliTitle")}
            </span>
          </div>
          <span className="rounded-full bg-[var(--mote-paper)] px-2 py-0.5 text-[11px] text-[var(--mote-text-secondary)] ring-1 ring-[var(--mote-border)]">
            {eco?.cli_installed
              ? t("settings.eco.cliReady")
              : t("settings.eco.cliMissing")}
          </span>
        </div>
        <p className="mt-1.5 font-mono text-[11.5px] text-[var(--mote-text-muted)]">
          {eco?.cli_path || t("settings.eco.cliInstallHint")}
        </p>
      </div>

      <FieldGroup
        label={t("settings.eco.mcpLabel")}
        hint={t("settings.eco.mcpHint")}
      >
        <div className="relative rounded-xl border border-[var(--mote-border)] bg-[var(--mote-code-bg)] p-3.5">
          <pre className="mote-scroll overflow-x-auto font-mono text-[11.5px] leading-relaxed text-[var(--mote-text)]">
            {eco?.mcp_json ??
              eco?.mcp_config_json ??
              '{\n  "mcpServers": {\n    "mote": {\n      "command": "mote",\n      "args": ["mcp", "serve"]\n    }\n  }\n}'}
          </pre>
          <button
            type="button"
            onClick={() => void handleCopyMcp()}
            className="absolute right-2.5 top-2.5 flex items-center gap-1 rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] px-2.5 py-1 text-[11px] text-[var(--mote-text)] shadow-xs transition-colors hover:bg-[var(--mote-hover)]"
          >
            {copiedMcp ? (
              <Check className="h-3 w-3 text-[var(--mote-accent)]" />
            ) : (
              <Copy className="h-3 w-3" />
            )}
            <span>
              {copiedMcp ? t("common.copied") : t("settings.eco.copyOneClick")}
            </span>
          </button>
        </div>
      </FieldGroup>

      <div className="flex items-center justify-between gap-4 rounded-xl border border-[var(--mote-border)] bg-[var(--mote-list)]/55 p-4">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <span className="font-medium text-[var(--mote-text)]">
              {t("settings.eco.skillTitle")}
            </span>
            {eco?.skill_installed && (
              <span className="rounded bg-[var(--mote-accent-soft)] px-1.5 py-0.5 text-[10.5px] text-[var(--mote-accent)]">
                {t("settings.eco.skillInstalled")}
              </span>
            )}
          </div>
          <p className="mt-1 truncate font-mono text-[11px] text-[var(--mote-text-muted)]">
            {eco?.skill_paths?.[0] ||
              eco?.skill_path ||
              t("settings.eco.skillDesc")}
          </p>
        </div>
        <button
          type="button"
          disabled={installingSkill}
          onClick={() => void handleInstallSkill()}
          className="flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--mote-accent)] px-3 py-1.5 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-60"
        >
          <Download className="h-3.5 w-3.5" />
          <span>
            {installingSkill
              ? t("settings.eco.installing")
              : t("settings.eco.installOneClick")}
          </span>
        </button>
      </div>
    </div>
  );
}
