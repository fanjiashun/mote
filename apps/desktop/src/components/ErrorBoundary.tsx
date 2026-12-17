import React from "react";
import { RotateCcw } from "lucide-react";

interface ErrorBoundaryProps {
  children: React.ReactNode;
  fallbackTitle?: string;
}

interface ErrorBoundaryState {
  error: Error | null;
}

/**
 * 应用顶层与子视图错误边界：拦截任意渲染/编辑器异常，防止整窗白屏卡死。
 */
export class ErrorBoundary extends React.Component<
  ErrorBoundaryProps,
  ErrorBoundaryState
> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  componentDidCatch(error: Error, info: React.ErrorInfo): void {
    console.error("[Mote ErrorBoundary]", error, info.componentStack);
  }

  private handleReset = () => {
    this.setState({ error: null });
  };

  private handleReload = () => {
    window.location.reload();
  };

  render() {
    if (this.state.error) {
      return (
        <div className="flex h-full w-full flex-col items-center justify-center bg-[var(--mote-paper)] px-6 text-center text-[var(--mote-text)]">
          <div className="max-w-md rounded-2xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface)] p-6 shadow-[var(--mote-shadow-subtle)]">
            <h2 className="text-[15px] font-semibold text-[var(--mote-text)]">
              {this.props.fallbackTitle ?? "界面渲染遇到异常"}
            </h2>
            <p className="mt-2 break-words font-mono text-[12px] leading-relaxed text-[var(--mote-text-muted)]">
              {this.state.error.message || "Unexpected rendering error"}
            </p>
            <div className="mt-4 flex items-center justify-center gap-2">
              <button
                type="button"
                onClick={this.handleReset}
                className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--mote-accent)] px-3 py-1.5 text-[12px] font-medium text-white transition-opacity hover:opacity-90"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                <span>尝试恢复</span>
              </button>
              <button
                type="button"
                onClick={this.handleReload}
                className="rounded-lg border border-[var(--mote-border-strong)] px-3 py-1.5 text-[12px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
              >
                重新加载
              </button>
            </div>
          </div>
        </div>
      );
    }

    return this.props.children;
  }
}
