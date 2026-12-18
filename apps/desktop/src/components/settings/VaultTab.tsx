import { useEffect, useState } from "react";
import { ShieldCheck } from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { useI18n } from "@/i18n";
import { isImeComposing } from "@/lib/ime";
import type { EcosystemStatus, GlobalConfig } from "@/types/mote";
import {
  SettingListCard,
  SettingRow,
  SettingsSection,
  type CommitConfigPatch,
} from "./SettingsShared";
import { ClassificationRulesSection } from "./ClassificationRulesSection";

interface VaultTabProps {
  config: GlobalConfig;
  eco: EcosystemStatus | null;
  commitPatch: CommitConfigPatch;
}

export function VaultTab({ config, eco, commitPatch }: VaultTabProps) {
  const { t } = useI18n();
  const auditing = useMoteStore((s) => s.auditing);
  const startClassificationAudit = useMoteStore((s) => s.startClassificationAudit);

  const [vaultPath, setVaultPath] = useState(config.vault_path);
  const [trashDays, setTrashDays] = useState(String(config.trash_retention_days));
  const [activeDays, setActiveDays] = useState(String(config.active_topic_days));

  useEffect(() => {
    setVaultPath(config.vault_path);
  }, [config.vault_path]);

  useEffect(() => {
    setTrashDays(String(config.trash_retention_days));
  }, [config.trash_retention_days]);

  useEffect(() => {
    setActiveDays(String(config.active_topic_days));
  }, [config.active_topic_days]);

  const commitVaultPath = async () => {
    const next = vaultPath.trim();
    if (!next || next === config.vault_path) {
      setVaultPath(config.vault_path);
      return;
    }
    const ok = await commitPatch({ vault_path: next }, { refreshModels: true });
    if (!ok) {
      setVaultPath(config.vault_path);
    }
  };

  const commitTrashDays = async () => {
    const parsed = Math.min(365, Math.max(1, Math.round(Number(trashDays) || 30)));
    setTrashDays(String(parsed));
    if (parsed === config.trash_retention_days) return;
    const ok = await commitPatch({ trash_retention_days: parsed });
    if (!ok) {
      setTrashDays(String(config.trash_retention_days));
    }
  };

  const commitActiveDays = async () => {
    const parsed = Math.min(180, Math.max(7, Math.round(Number(activeDays) || 30)));
    setActiveDays(String(parsed));
    if (parsed === config.active_topic_days) return;
    const ok = await commitPatch({ active_topic_days: parsed });
    if (!ok) {
      setActiveDays(String(config.active_topic_days));
    }
  };

  const watcherActive = eco?.watcher_active !== false;

  return (
    <div className="space-y-6">
      <SettingsSection title={t("settings.vault.storageSection")}>
        <SettingListCard>
          <div className="space-y-2 px-4 py-3.5">
            <div>
              <div className="text-[13px] font-medium text-[var(--mote-text)]">
                {t("settings.general.vaultLabel")}
              </div>
              <p className="mt-0.5 text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
                {t("settings.general.vaultHint")}
              </p>
            </div>
            <input
              type="text"
              value={vaultPath}
              onChange={(e) => setVaultPath(e.target.value)}
              onBlur={() => void commitVaultPath()}
              onKeyDown={(e) => {
                if (isImeComposing(e)) return;
                if (e.key === "Enter") {
                  e.currentTarget.blur();
                } else if (e.key === "Escape") {
                  setVaultPath(config.vault_path);
                  e.currentTarget.blur();
                }
              }}
              className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] px-3 py-1.5 font-mono text-[12px] text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
            />
          </div>

          <SettingRow label={t("settings.eco.watcherTitle")}>
            <div className="inline-flex items-center gap-2 text-[12px]">
              <span
                className={`h-2 w-2 shrink-0 rounded-full ${
                  watcherActive
                    ? "bg-emerald-500"
                    : "bg-[var(--mote-text-muted)]/60"
                }`}
              />
              <span className="font-medium text-[var(--mote-text)]">
                {watcherActive
                  ? t("settings.eco.watcherRunning")
                  : t("settings.eco.watcherIdle")}
              </span>
            </div>
          </SettingRow>
        </SettingListCard>
      </SettingsSection>

      <SettingsSection title={t("settings.vault.lifecycleSection")}>
        <SettingListCard>
          <SettingRow
            label={t("settings.general.trashDaysLabel")}
            hint={t("settings.general.trashDaysHint")}
          >
            <div className="relative w-[108px]">
              <input
                type="number"
                min={1}
                max={365}
                value={trashDays}
                onChange={(e) => setTrashDays(e.target.value)}
                onBlur={() => void commitTrashDays()}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === "Enter") e.currentTarget.blur();
                }}
                className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] py-1.5 pl-3 pr-9 text-right text-[12.5px] tabular-nums text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
              <span className="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 text-[11.5px] text-[var(--mote-text-muted)]">
                {t("settings.vault.daysUnit")}
              </span>
            </div>
          </SettingRow>

          <SettingRow
            label={t("settings.general.activeDaysLabel")}
            hint={t("settings.general.activeDaysHint")}
          >
            <div className="relative w-[108px]">
              <input
                type="number"
                min={7}
                max={180}
                value={activeDays}
                onChange={(e) => setActiveDays(e.target.value)}
                onBlur={() => void commitActiveDays()}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === "Enter") e.currentTarget.blur();
                }}
                className="w-full rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-paper)] py-1.5 pl-3 pr-9 text-right text-[12.5px] tabular-nums text-[var(--mote-text)] focus:border-[var(--mote-accent)] focus:outline-none"
              />
              <span className="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 text-[11.5px] text-[var(--mote-text-muted)]">
                {t("settings.vault.daysUnit")}
              </span>
            </div>
          </SettingRow>
        </SettingListCard>
      </SettingsSection>

      <SettingsSection title={t("settings.vault.organizeSection")}>
        <SettingListCard>
          <SettingRow
            label={t("settings.ai.autoOrganizeTitle")}
            hint={t("settings.ai.autoOrganizeDesc")}
          >
            <button
              type="button"
              role="switch"
              aria-checked={config.auto_organize_enabled ?? true}
              onClick={() =>
                void commitPatch({
                  auto_organize_enabled: !(config.auto_organize_enabled ?? true),
                })
              }
              className={`relative h-5 w-9 shrink-0 rounded-full transition-colors ${
                config.auto_organize_enabled ?? true
                  ? "bg-[var(--mote-accent)]"
                  : "bg-[var(--mote-border-strong)]"
              }`}
            >
              <span
                className={`block h-4 w-4 rounded-full bg-white shadow-xs transition-transform duration-150 ${
                  config.auto_organize_enabled ?? true
                    ? "translate-x-[18px]"
                    : "translate-x-[2px]"
                }`}
              />
            </button>
          </SettingRow>

          <SettingRow
            label={t("audit.settingTitle")}
            hint={t("audit.settingDesc")}
            stackOnSmall
          >
            <button
              type="button"
              disabled={auditing}
              onClick={() => void startClassificationAudit()}
              className="flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--mote-accent)] px-3 py-1.5 text-[12px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-60"
            >
              <ShieldCheck className="h-3.5 w-3.5" />
              <span>
                {auditing ? t("audit.auditingShort") : t("audit.startNow")}
              </span>
            </button>
          </SettingRow>
        </SettingListCard>
      </SettingsSection>

      <ClassificationRulesSection config={config} commitPatch={commitPatch} />
    </div>
  );
}
