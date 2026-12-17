import { lazy, Suspense, useEffect, useMemo } from "react";
import { LazyMotion, domAnimation } from "motion/react";
import { MainWindow } from "@/windows/MainWindow";
import { ErrorBoundary } from "@/components/ErrorBoundary";
import { applyThemeToDocument, useMoteStore } from "@/store/useMoteStore";
import { moteApi } from "@/lib/moteApi";
import type { ThemePreference } from "@/types/mote";

// 主窗口静态直出消除首屏二次 chunk 加载延迟；速记浮窗按需懒加载
const QuickCaptureWindow = lazy(() =>
  import("@/windows/QuickCaptureWindow").then((m) => ({
    default: m.QuickCaptureWindow,
  })),
);

export function App() {
  const windowKind = useMemo(() => {
    const params = new URLSearchParams(window.location.search);
    return params.get("window") === "quick-capture" ? "quick-capture" : "main";
  }, []);

  const configTheme = useMoteStore((s) => s.config?.theme);

  // 浅色暖白 / 深色炭灰双主题同步（主窗口与速记浮窗一致生效，支持 ?theme=dark|light 预览参数）
  useEffect(() => {
    let cancelled = false;
    const urlTheme = new URLSearchParams(window.location.search).get("theme");
    const forcedTheme =
      urlTheme === "dark" || urlTheme === "light" ? urlTheme : null;
    let activeTheme: ThemePreference = forcedTheme ?? configTheme ?? "system";
    applyThemeToDocument(activeTheme);

    if (windowKind === "quick-capture" && !configTheme && !forcedTheme) {
      void moteApi
        .getConfig()
        .then((cfg) => {
          if (cancelled) return;
          activeTheme = cfg.theme ?? "system";
          applyThemeToDocument(activeTheme);
        })
        .catch(() => {});
    }

    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => {
      if (activeTheme === "system") {
        applyThemeToDocument("system");
      }
    };
    mq.addEventListener("change", onChange);
    return () => {
      cancelled = true;
      mq.removeEventListener("change", onChange);
    };
  }, [configTheme, windowKind]);

  return (
    <ErrorBoundary>
      <LazyMotion features={domAnimation} strict>
        {windowKind === "quick-capture" ? (
          <Suspense fallback={null}>
            <QuickCaptureWindow />
          </Suspense>
        ) : (
          <MainWindow />
        )}
      </LazyMotion>
    </ErrorBoundary>
  );
}
