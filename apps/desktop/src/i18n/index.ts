import { useCallback, useSyncExternalStore } from "react";
import { zh, type TranslationKey } from "@/i18n/zh";
import { en } from "@/i18n/en";
import type { LanguagePreference, Locale } from "@/i18n/types";

export type { LanguagePreference, Locale, TranslationKey };

const STORAGE_KEY = "mote.language";

const dictionaries: Record<Locale, Record<TranslationKey, string>> = {
  zh,
  en,
};

function readStoredPreference(): LanguagePreference {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (raw === "zh" || raw === "en" || raw === "system") {
      return raw;
    }
  } catch {
    // 忽略无存储权限场景
  }
  return "system";
}

export function resolveLocale(pref: LanguagePreference): Locale {
  if (pref === "zh" || pref === "en") return pref;
  if (typeof navigator !== "undefined") {
    const lang = (navigator.language || "").toLowerCase();
    if (lang.startsWith("zh")) return "zh";
    if (lang) return "en";
  }
  return "zh";
}

let currentPreference: LanguagePreference =
  typeof window !== "undefined" ? readStoredPreference() : "system";
const listeners = new Set<() => void>();

function applyDocumentLang(pref: LanguagePreference) {
  if (typeof document === "undefined") return;
  const locale = resolveLocale(pref);
  document.documentElement.lang = locale === "zh" ? "zh-CN" : "en";
}

if (typeof window !== "undefined") {
  applyDocumentLang(currentPreference);
  window.addEventListener("storage", (e) => {
    if (e.key !== STORAGE_KEY) return;
    const next = readStoredPreference();
    if (next !== currentPreference) {
      currentPreference = next;
      applyDocumentLang(next);
      listeners.forEach((fn) => fn());
    }
  });
}

export function getLanguagePreference(): LanguagePreference {
  return currentPreference;
}

export function getCurrentLocale(): Locale {
  return resolveLocale(currentPreference);
}

export function setLanguagePreference(pref: LanguagePreference): void {
  currentPreference = pref;
  try {
    window.localStorage.setItem(STORAGE_KEY, pref);
  } catch {
    // 忽略存储异常
  }
  applyDocumentLang(pref);
  listeners.forEach((fn) => fn());
}

function subscribe(cb: () => void): () => void {
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
  };
}

export function translate(
  key: TranslationKey,
  vars?: Record<string, string | number>,
  locale: Locale = getCurrentLocale(),
): string {
  const dict = dictionaries[locale] ?? zh;
  let text = dict[key] ?? zh[key] ?? key;
  if (vars) {
    for (const [k, v] of Object.entries(vars)) {
      text = text.replaceAll(`{${k}}`, String(v));
    }
  }
  return text;
}

export function useI18n() {
  const language = useSyncExternalStore(
    subscribe,
    getLanguagePreference,
    () => "system" as LanguagePreference,
  );
  const locale = resolveLocale(language);

  const t = useCallback(
    (key: TranslationKey, vars?: Record<string, string | number>) =>
      translate(key, vars, locale),
    [locale],
  );

  return {
    t,
    locale,
    language,
    setLanguage: setLanguagePreference,
  };
}

// 模块级复用 Intl.DateTimeFormat 实例，避免万级笔记构建日分组时重复构造（10x~50x 提速）
const EN_MONTH_DAY_FORMATTER = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
});
const EN_MONTH_DAY_YEAR_FORMATTER = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
  year: "numeric",
});

export interface DayKeyBoundaries {
  currentYear: number;
  todayKey: string;
  yestKey: string;
}

export function getDayKeyBoundaries(now: Date = new Date()): DayKeyBoundaries {
  const currentYear = now.getFullYear();
  const todayKey = `${currentYear}-${String(now.getMonth() + 1).padStart(2, "0")}-${String(now.getDate()).padStart(2, "0")}`;
  const yest = new Date(now.getTime() - 24 * 60 * 60 * 1000);
  const yestKey = `${yest.getFullYear()}-${String(yest.getMonth() + 1).padStart(2, "0")}-${String(yest.getDate()).padStart(2, "0")}`;
  return { currentYear, todayKey, yestKey };
}

export function formatDayHeaderLabel(
  iso: string,
  locale: Locale,
  boundaries?: DayKeyBoundaries,
): { key: string; label: string } {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) {
    return { key: "unknown", label: translate("main.earlier", undefined, locale) };
  }
  const y = d.getFullYear();
  const mVal = d.getMonth() + 1;
  const day = d.getDate();
  const key = `${y}-${String(mVal).padStart(2, "0")}-${String(day).padStart(2, "0")}`;

  const { currentYear, todayKey, yestKey } = boundaries ?? getDayKeyBoundaries();

  if (key === todayKey) {
    return { key, label: translate("main.today", undefined, locale) };
  }
  if (key === yestKey) {
    return { key, label: translate("main.yesterday", undefined, locale) };
  }
  if (locale === "en") {
    const label =
      y !== currentYear
        ? EN_MONTH_DAY_YEAR_FORMATTER.format(d)
        : EN_MONTH_DAY_FORMATTER.format(d);
    return { key, label };
  }
  if (y === currentYear) return { key, label: `${mVal}月${day}日` };
  return { key, label: `${y}年${mVal}月${day}日` };
}
