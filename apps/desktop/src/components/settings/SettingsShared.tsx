import type { ReactNode } from "react";
import {
  FileText,
  FolderArchive,
  Info,
  Mic,
  SlidersHorizontal,
  Sparkles,
  Terminal,
} from "lucide-react";
import type { SettingsTabId } from "@/store/useMoteStore";
import type { TranslationKey } from "@/i18n";
import type { GlobalConfig } from "@/types/mote";

export type CommitConfigPatch = (
  patch: Partial<GlobalConfig>,
  opts?: { refreshModels?: boolean },
) => Promise<boolean>;

export interface SettingsNavItem {
  id: SettingsTabId;
  labelKey: TranslationKey;
  icon: typeof SlidersHorizontal;
  group: "basics" | "intelligence" | "integration" | "about";
}

export const SETTINGS_NAV_ITEMS: SettingsNavItem[] = [
  {
    id: "general",
    labelKey: "settings.tab.general",
    icon: SlidersHorizontal,
    group: "basics",
  },
  {
    id: "vault",
    labelKey: "settings.tab.vault",
    icon: FolderArchive,
    group: "basics",
  },
  {
    id: "ai",
    labelKey: "settings.tab.ai",
    icon: Sparkles,
    group: "intelligence",
  },
  {
    id: "voice",
    labelKey: "settings.tab.voice",
    icon: Mic,
    group: "intelligence",
  },
  {
    id: "templates",
    labelKey: "settings.tab.templates",
    icon: FileText,
    group: "intelligence",
  },
  {
    id: "ecosystem",
    labelKey: "settings.tab.ecosystem",
    icon: Terminal,
    group: "integration",
  },
  {
    id: "about",
    labelKey: "settings.tab.about",
    icon: Info,
    group: "about",
  },
];

export function SettingsSection({
  title,
  description,
  action,
  children,
}: {
  title: string;
  description?: string;
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className="space-y-3">
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <h4 className="text-[13px] font-semibold text-[var(--mote-text)]">
            {title}
          </h4>
          {description && (
            <p className="mt-0.5 text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
              {description}
            </p>
          )}
        </div>
        {action && <div className="shrink-0">{action}</div>}
      </div>
      <div className="space-y-3.5">{children}</div>
    </section>
  );
}

/** 参考 macOS / Magpie 风格的圆角列表卡片容器（行间 1px 细分隔线） */
export function SettingListCard({ children }: { children: ReactNode }) {
  return (
    <div className="divide-y divide-[var(--mote-border)] rounded-xl border border-[var(--mote-border)] bg-[var(--mote-surface)]">
      {children}
    </div>
  );
}

/** 左标题与说明 + 右控件的舒展设置行 */
export function SettingRow({
  label,
  hint,
  children,
  stackOnSmall = false,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
  stackOnSmall?: boolean;
}) {
  return (
    <div
      className={`flex gap-3 px-4 py-3 ${
        stackOnSmall
          ? "flex-col sm:flex-row sm:items-center sm:justify-between"
          : "items-center justify-between"
      }`}
    >
      <div className="min-w-0 flex-1 pr-2">
        <div className="text-[13px] font-medium text-[var(--mote-text)]">
          {label}
        </div>
        {hint && (
          <p className="mt-0.5 text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
            {hint}
          </p>
        )}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

export function FieldGroup({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <div className="text-[12.5px] font-medium text-[var(--mote-text)]">
        {label}
      </div>
      {children}
      {hint && (
        <p className="text-[11.5px] leading-relaxed text-[var(--mote-text-muted)]">
          {hint}
        </p>
      )}
    </div>
  );
}

export function formatBytesMb(bytes?: number | null): string {
  if (!bytes || bytes <= 0) return "0 MB";
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
