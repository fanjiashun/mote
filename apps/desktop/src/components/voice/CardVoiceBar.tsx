import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Play,
  Pause,
  Square,
  FileText,
  Sparkles,
  Copy,
  Check,
  Trash2,
  ChevronDown,
  ChevronUp,
  Download,
  Headphones,
  Loader2,
  Settings,
  Mic,
  Volume2,
  RefreshCw,
  Cloud,
  Cpu,
} from "lucide-react";
import { useMoteStore } from "@/store/useMoteStore";
import { translate, useI18n } from "@/i18n";
import { moteApi, resolveAudioUrl } from "@/lib/moteApi";
import { hasRemoteAsrConfig } from "@/lib/asrProviders";
import { audioPlayer, useAudioPlaybackSelector } from "@/lib/audioPlayer";
import type {
  AsrPreset,
  AudioTrack,
  RecordingMeta,
  TranscriptResponse,
  TranscriptSegment,
} from "@/types/mote";

interface CardVoiceBarProps {
  noteId: string;
  hasAudio?: boolean;
  expectedCount?: number;
  recordings?: RecordingMeta[];
  variant?: "card" | "focus";
  readOnly?: boolean;
}

export function formatDuration(totalSecs: number): string {
  const safe = Math.max(0, Math.floor(Number.isFinite(totalSecs) ? totalSecs : 0));
  const hrs = Math.floor(safe / 3600);
  const mins = Math.floor((safe % 3600) / 60);
  const secs = safe % 60;
  if (hrs > 0) {
    return `${String(hrs).padStart(2, "0")}:${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
  }
  return `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
}

export function formatMsTimestamp(ms: number): string {
  return formatDuration(Math.floor(Math.max(0, ms) / 1000));
}

function trackMeta(track: AudioTrack): { label: string; badgeClass: string; bubbleClass: string } {
  if (track === "me") {
    return {
      label: translate("voice.trackMe"),
      badgeClass:
        "bg-[var(--mote-accent-soft)] text-[var(--mote-accent)] border border-[var(--mote-accent)]/20",
      bubbleClass: "bg-[var(--mote-accent-soft)]/35",
    };
  }
  if (track === "other") {
    return {
      label: translate("voice.trackOther"),
      badgeClass:
        "bg-amber-500/12 text-amber-700 dark:text-amber-300 border border-amber-500/20",
      bubbleClass: "bg-amber-500/[0.05]",
    };
  }
  return {
    label: translate("voice.trackMixed"),
    badgeClass:
      "bg-[var(--mote-hover)] text-[var(--mote-text-secondary)] border border-[var(--mote-border)]",
    bubbleClass: "bg-[var(--mote-hover)]/60",
  };
}

function asrPresetDisplayName(preset: AsrPreset): string {
  switch (preset) {
    case "sense-voice-small-int8":
      return translate("voice.presetLight");
    case "fun-asr-nano-2512-int8":
      return translate("voice.presetHigh");
    case "remote-api":
      return translate("voice.presetRemote");
    case "disabled":
      return translate("voice.presetDisabled");
  }
}

const stopBubble = (e: React.SyntheticEvent) => {
  e.stopPropagation();
};

/**
 * 卡片内嵌极简语音条：
 * - 严格拆分「录制态」「流式纪要态」「播放回听态」三颗独立子组件，非活跃卡 0 订阅高频状态；
 * - 音频 URL 直接由 audio_rel_path + vaultPath 本地拼装，逐字稿改为展开抽屉或显式操作时按需懒加载。
 */
export const CardVoiceBar = React.memo(function CardVoiceBar({
  noteId,
  hasAudio = false,
  expectedCount = 0,
  recordings: propRecordings,
  variant = "card",
  readOnly = false,
}: CardVoiceBarProps) {
  const isRecordingThis = useMoteStore((s) => s.activeRecording?.note_id === noteId);
  const isGeneratingThis = useMoteStore((s) => s.generatingSummary?.noteId === noteId);
  const cachedRecordings = useMoteStore((s) => s.noteRecordingsByNoteId[noteId]);

  const recordings = useMemo(() => {
    if (propRecordings && propRecordings.length > 0) return propRecordings;
    return cachedRecordings ?? [];
  }, [propRecordings, cachedRecordings]);

  // 仅当标记有录音但本地缺少 recordings 元数据时才补拉一次列表
  useEffect(() => {
    if (isRecordingThis || !hasAudio) return;
    if (recordings.length === 0) {
      void useMoteStore.getState().loadNoteRecordings(noteId, true);
    } else if (expectedCount > 0 && recordings.length < expectedCount) {
      void useMoteStore.getState().loadNoteRecordings(noteId, true);
    }
  }, [hasAudio, isRecordingThis, noteId, recordings.length, expectedCount]);

  if (isRecordingThis) {
    return <ActiveRecordingBar variant={variant} />;
  }

  if (!hasAudio && recordings.length === 0 && !isGeneratingThis) {
    return null;
  }

  return (
    <PlaybackVoiceBar
      noteId={noteId}
      recordings={recordings}
      variant={variant}
      readOnly={readOnly}
      isGeneratingThis={isGeneratingThis}
    />
  );
});

// ============================================================================
// 一、录制中独立子组件（仅正在录制的唯一一张卡挂载，隔离 5Hz 电平与实时转写订阅）
// ============================================================================

const ActiveRecordingBar = React.memo(function ActiveRecordingBar({
  variant,
}: {
  variant: "card" | "focus";
}) {
  const { t } = useI18n();
  const config = useMoteStore((s) => s.config);
  const activeRecording = useMoteStore((s) => s.activeRecording);
  const recordingLevels = useMoteStore((s) => s.recordingLevels);
  const liveSegments = useMoteStore((s) => s.liveSegments);
  const asrPresetsSnapshot = useMoteStore((s) => s.asrPresetsSnapshot);
  const asrDownloading = useMoteStore((s) => s.asrDownloading);
  const asrDownloadProgress = useMoteStore((s) => s.asrDownloadProgress);

  const [liveDrawerOpen, setLiveDrawerOpen] = useState(true);
  const liveScrollRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!liveDrawerOpen) return;
    const el = liveScrollRef.current;
    if (!el) return;
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 64;
    if (nearBottom) {
      el.scrollTop = el.scrollHeight;
    }
  }, [liveDrawerOpen, liveSegments.length]);

  if (!activeRecording) return null;

  const activeAsrPreset: AsrPreset =
    config?.asr_preset ?? asrPresetsSnapshot?.active_preset ?? "sense-voice-small-int8";
  const remoteAsrConfigured = Boolean(
    asrPresetsSnapshot?.remote_configured || hasRemoteAsrConfig(config),
  );
  const isPaused = activeRecording.status === "paused";
  const isStopping = activeRecording.status === "stopping";
  const micScale = Math.min(1, Math.max(0.06, recordingLevels.mic_level * 2.2));
  const sysScale = Math.min(1, Math.max(0.06, recordingLevels.system_level * 2.2));
  const elapsedSecs = Math.max(
    activeRecording.elapsed_secs,
    recordingLevels.elapsed_secs,
  );
  const dlPct = Math.max(2, Math.min(100, asrDownloadProgress?.percent ?? 0));
  const isRemoteActive = activeAsrPreset === "remote-api";
  const isHighActive = activeAsrPreset === "fun-asr-nano-2512-int8";
  const isDisabledActive = activeAsrPreset === "disabled";
  const effectiveModelReady =
    activeRecording.model_ready || (isRemoteActive && remoteAsrConfigured);

  return (
    <div
      onClick={stopBubble}
      onMouseDown={stopBubble}
      className={`rounded-xl border border-[var(--mote-danger)]/28 bg-[var(--mote-surface)] transition-colors ${
        variant === "focus" ? "mb-5" : "mb-3"
      }`}
    >
      <div className="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
        <div className="flex min-w-0 flex-wrap items-center gap-2.5">
          <div className="flex items-center gap-1.5">
            <span
              className={`h-2 w-2 shrink-0 rounded-full ${
                isPaused ? "bg-amber-500" : "anim-breathe bg-[var(--mote-danger)]"
              }`}
            />
            <span className="text-[12px] font-medium text-[var(--mote-text)]">
              {isStopping
                ? t("voice.statusSaving")
                : isPaused
                  ? t("voice.statusPaused")
                  : t("voice.statusRecording")}
            </span>
            <span className="font-mono text-[12px] tabular-nums text-[var(--mote-text-secondary)]">
              {formatDuration(elapsedSecs)}
            </span>
            {isRemoteActive && remoteAsrConfigured && (
              <span className="inline-flex items-center gap-1 rounded-full bg-[var(--mote-accent-soft)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--mote-accent)]">
                <Cloud className="h-2.5 w-2.5" />
                <span>{t("voice.badgeCloudLive")}</span>
              </span>
            )}
            {isHighActive && effectiveModelReady && (
              <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/12 px-1.5 py-0.5 text-[10px] font-medium text-emerald-700 dark:text-emerald-300">
                <Cpu className="h-2.5 w-2.5" />
                <span>{t("voice.badgeHighOffline")}</span>
              </span>
            )}
          </div>

          <div className="flex items-center gap-2.5 text-[11px] text-[var(--mote-text-muted)]">
            {activeRecording.capture_mic && (
              <div className="flex items-center gap-1" title={t("voice.micTrackTooltip")}>
                <Mic className="h-3 w-3 text-[var(--mote-accent)]" />
                <span>{t("voice.trackMe")}</span>
                <div className="h-1.5 w-10 overflow-hidden rounded-full bg-[var(--mote-border)]">
                  <div
                    className="h-full origin-left rounded-full bg-[var(--mote-accent)] transition-transform duration-100"
                    style={{ transform: `scaleX(${isPaused ? 0.05 : micScale})` }}
                  />
                </div>
              </div>
            )}

            {activeRecording.capture_system && (
              <div className="flex items-center gap-1" title={t("voice.sysTrackTooltip")}>
                <Volume2 className="h-3 w-3 text-amber-600 dark:text-amber-400" />
                <span>{t("voice.meeting")}</span>
                <div className="h-1.5 w-10 overflow-hidden rounded-full bg-[var(--mote-border)]">
                  <div
                    className="h-full origin-left rounded-full bg-amber-500/85 transition-transform duration-100"
                    style={{ transform: `scaleX(${isPaused ? 0.05 : sysScale})` }}
                  />
                </div>
              </div>
            )}

            {activeRecording.capture_mic && activeRecording.capture_system && (
              <span
                title={t("voice.headphonesTooltip")}
                className="hidden items-center gap-1 rounded-full bg-[var(--mote-hover)] px-1.5 py-0.5 text-[10.5px] text-[var(--mote-text-muted)] sm:inline-flex"
              >
                <Headphones className="h-2.5 w-2.5" />
                <span>{t("voice.headphonesHint")}</span>
              </span>
            )}
          </div>
        </div>

        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => setLiveDrawerOpen((o) => !o)}
            className="flex items-center gap-1 rounded-lg px-2 py-1 text-[11.5px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          >
            <FileText className="h-3 w-3" />
            <span>{t("voice.liveTranscript")}</span>
            {liveSegments.length > 0 && (
              <span className="rounded-full bg-[var(--mote-accent-soft)] px-1.5 text-[10px] tabular-nums text-[var(--mote-accent)]">
                {liveSegments.length}
              </span>
            )}
            {liveDrawerOpen ? (
              <ChevronUp className="h-3 w-3 opacity-60" />
            ) : (
              <ChevronDown className="h-3 w-3 opacity-60" />
            )}
          </button>

          <button
            type="button"
            disabled={isStopping}
            onClick={() =>
              void (isPaused
                ? useMoteStore.getState().resumeRecording()
                : useMoteStore.getState().pauseRecording())
            }
            title={isPaused ? t("voice.resumeTooltip") : t("voice.pauseTooltip")}
            className="flex h-6 w-6 items-center justify-center rounded-lg border border-[var(--mote-border-strong)] bg-[var(--mote-card-fresh)] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-40"
          >
            {isPaused ? (
              <Play className="h-3 w-3 fill-current" />
            ) : (
              <Pause className="h-3 w-3 fill-current" />
            )}
          </button>

          <button
            type="button"
            disabled={isStopping}
            onClick={() => void useMoteStore.getState().stopRecording()}
            className="flex items-center gap-1 rounded-lg bg-[var(--mote-danger)] px-2.5 py-1 text-[11.5px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-50"
          >
            {isStopping ? (
              <Loader2 className="h-3 w-3 animate-spin" />
            ) : (
              <Square className="h-2.5 w-2.5 fill-current" />
            )}
            <span>{isStopping ? t("voice.stopping") : t("voice.stop")}</span>
          </button>
        </div>
      </div>

      {!effectiveModelReady && !isDisabledActive && (
        <div className="border-t border-[var(--mote-border)] bg-[var(--mote-list)]/65 px-3 py-2">
          {isRemoteActive ? (
            <div className="flex flex-wrap items-center justify-between gap-2 text-[11.5px]">
              <span className="text-[var(--mote-text-secondary)]">
                {t("voice.cloudNotConfiguredBanner")}
              </span>
              <button
                type="button"
                onClick={() => useMoteStore.getState().openSettings("voice")}
                className="flex shrink-0 items-center gap-1 rounded-md bg-[var(--mote-accent)] px-2.5 py-1 text-[11px] font-medium text-white transition-opacity hover:opacity-90"
              >
                <Settings className="h-3 w-3" />
                <span>{t("voice.goConfigCloud")}</span>
              </button>
            </div>
          ) : isHighActive ? (
            <div className="flex flex-wrap items-center justify-between gap-2 text-[11.5px]">
              <span className="text-[var(--mote-text-secondary)]">
                {t("voice.highNotDownloadedBanner")}
              </span>
              <button
                type="button"
                onClick={() => useMoteStore.getState().openSettings("voice")}
                className="flex shrink-0 items-center gap-1 rounded-md bg-[var(--mote-accent)] px-2.5 py-1 text-[11px] font-medium text-white transition-opacity hover:opacity-90"
              >
                <Settings className="h-3 w-3" />
                <span>{t("voice.goDownloadSettings")}</span>
              </button>
            </div>
          ) : (
            <>
              <div className="flex flex-wrap items-center justify-between gap-2 text-[11.5px]">
                <span className="text-[var(--mote-text-secondary)]">
                  {t("voice.lightNotDownloadedBanner")}
                </span>
                <button
                  type="button"
                  disabled={asrDownloading}
                  onClick={() => void useMoteStore.getState().downloadAsrModel()}
                  className="flex shrink-0 items-center gap-1 rounded-md bg-[var(--mote-accent)] px-2.5 py-1 text-[11px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-55"
                >
                  <Download className="h-3 w-3" />
                  <span>
                    {asrDownloading
                      ? t("voice.downloadingPct", { pct: dlPct.toFixed(0) })
                      : t("voice.downloadOfflineModel")}
                  </span>
                </button>
              </div>
              {asrDownloading && asrDownloadProgress && (
                <div className="mt-1.5 space-y-1">
                  <div className="h-1 w-full overflow-hidden rounded-full bg-[var(--mote-border)]">
                    <div
                      className="h-full origin-left rounded-full bg-[var(--mote-accent)] transition-transform duration-150"
                      style={{ transform: `scaleX(${dlPct / 100})` }}
                    />
                  </div>
                  <div className="flex items-center justify-between font-mono text-[10px] text-[var(--mote-text-muted)]">
                    <span className="truncate">
                      {asrDownloadProgress.message || asrDownloadProgress.file_name}
                    </span>
                    <span className="tabular-nums">{dlPct.toFixed(0)}%</span>
                  </div>
                </div>
              )}
            </>
          )}
        </div>
      )}

      {liveDrawerOpen && (
        <div
          ref={liveScrollRef}
          className="mote-scroll max-h-44 overflow-y-auto border-t border-[var(--mote-border)] px-3 py-2.5"
        >
          {liveSegments.length === 0 ? (
            <div className="py-2 text-[11.5px] text-[var(--mote-text-muted)]">
              {isDisabledActive
                ? t("voice.liveHintDisabled")
                : effectiveModelReady
                  ? isRemoteActive
                    ? t("voice.liveHintCloud", {
                        model: config?.asr_api_model || t("voice.openaiCompatible"),
                      })
                    : isHighActive
                      ? t("voice.liveHintHigh")
                      : t("voice.liveHintLight")
                  : t("voice.liveHintPending")}
            </div>
          ) : (
            <div className="space-y-1.5">
              {liveSegments.map((seg, idx) => (
                <TranscriptSegmentRow key={`${seg.start_ms}-${idx}`} seg={seg} />
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
});

// ============================================================================
// 二、流式纪要打字机预览独立子组件（隔离 30~60Hz delta 订阅，绝不波及无关卡）
// ============================================================================

const SummaryGeneratingPanel = React.memo(function SummaryGeneratingPanel() {
  const { t } = useI18n();
  const generatingSummary = useMoteStore((s) => s.generatingSummary);
  const templates = useMoteStore((s) => s.templates);
  const summaryPreviewRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const el = summaryPreviewRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  }, [generatingSummary?.preview]);

  if (!generatingSummary) return null;

  const generatingTemplateName =
    templates.find((tpl) => tpl.id === generatingSummary.templateId)?.name ??
    t("voice.meetingSummaryFallback");

  return (
    <div className="border-t border-[var(--mote-accent)]/25 bg-[var(--mote-accent-soft)]/25 px-3 py-2.5">
      <div className="mb-1.5 flex items-center gap-1.5 text-[11.5px] font-medium text-[var(--mote-accent)]">
        <span className="anim-breathe h-1.5 w-1.5 rounded-full bg-[var(--mote-accent)]" />
        <span>
          {t("voice.generatingSummaryHeader", { name: generatingTemplateName })}
        </span>
      </div>
      <div
        ref={summaryPreviewRef}
        className="mote-scroll max-h-44 overflow-y-auto whitespace-pre-wrap rounded-lg bg-[var(--mote-card-fresh)]/85 px-3 py-2 text-[12.5px] leading-relaxed text-[var(--mote-text)]"
      >
        {generatingSummary.preview || t("voice.generatingSummaryPlaceholder")}
      </div>
    </div>
  );
});

// ============================================================================
// 三、已录制状态独立子组件（selector 精准订阅 + 逐字稿按需懒加载）
// ============================================================================

interface CardPlaybackSlice {
  selectedRecId: string | null;
  playingRecIdForThisNote: string | null;
  isActiveNote: boolean;
  playing: boolean;
  currentTime: number;
  duration: number;
  playbackRate: number;
}

function playbackSliceEqual(a: CardPlaybackSlice, b: CardPlaybackSlice): boolean {
  return (
    a.selectedRecId === b.selectedRecId &&
    a.playingRecIdForThisNote === b.playingRecIdForThisNote &&
    a.isActiveNote === b.isActiveNote &&
    a.playing === b.playing &&
    a.currentTime === b.currentTime &&
    a.duration === b.duration &&
    a.playbackRate === b.playbackRate
  );
}

const PlaybackVoiceBar = React.memo(function PlaybackVoiceBar({
  noteId,
  recordings,
  variant,
  readOnly,
  isGeneratingThis,
}: {
  noteId: string;
  recordings: RecordingMeta[];
  variant: "card" | "focus";
  readOnly: boolean;
  isGeneratingThis: boolean;
}) {
  const { t } = useI18n();
  const vaultPath = useMoteStore((s) => s.vaultPath);
  const config = useMoteStore((s) => s.config);
  const templates = useMoteStore((s) => s.templates);
  const audioSeekTarget = useMoteStore((s) =>
    s.audioSeekTarget?.noteId === noteId ? s.audioSeekTarget : null,
  );
  const asrPresetsSnapshot = useMoteStore((s) => s.asrPresetsSnapshot);

  // 仅当本卡为活跃音轨时才响应 currentTime/duration/playing 变化，彻底隔离其它卡 4Hz timeupdate 重绘
  const playbackSlice = useAudioPlaybackSelector<CardPlaybackSlice>(
    (snap) => {
      const isThisNote = snap.noteId === noteId;
      return {
        selectedRecId: snap.selectedRecordingByNote[noteId] ?? null,
        playingRecIdForThisNote: isThisNote ? snap.recordingId : null,
        isActiveNote: isThisNote,
        playing: isThisNote ? snap.playing : false,
        currentTime: isThisNote ? snap.currentTime : 0,
        duration: isThisNote ? snap.duration : 0,
        playbackRate: snap.playbackRate,
      };
    },
    playbackSliceEqual,
  );

  const currentRecording = useMemo(() => {
    if (recordings.length === 0) return null;
    if (playbackSlice.selectedRecId) {
      const matched = recordings.find((r) => r.id === playbackSlice.selectedRecId);
      if (matched) return matched;
    }
    if (playbackSlice.playingRecIdForThisNote) {
      const playingMatch = recordings.find(
        (r) => r.id === playbackSlice.playingRecIdForThisNote,
      );
      if (playingMatch) return playingMatch;
    }
    return recordings[recordings.length - 1];
  }, [recordings, playbackSlice.selectedRecId, playbackSlice.playingRecIdForThisNote]);

  const currentRecId = currentRecording?.id ?? null;
  const retranscribingPreset = useMoteStore((s) =>
    currentRecId ? (s.retranscribingByRecording[`${noteId}:${currentRecId}`] ?? null) : null,
  );
  const isRetranscribingThis = Boolean(retranscribingPreset);

  const [transcriptData, setTranscriptData] = useState<TranscriptResponse | null>(null);
  const [loadingTranscript, setLoadingTranscript] = useState(false);
  const [transcriptOpen, setTranscriptOpen] = useState(false);
  const [templateMenuOpen, setTemplateMenuOpen] = useState(false);
  const [retranscribeMenuOpen, setRetranscribeMenuOpen] = useState(false);
  const [retranscribedBanner, setRetranscribedBanner] = useState(false);
  const [copiedTranscript, setCopiedTranscript] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [deletingRec, setDeletingRec] = useState(false);

  const templateMenuRef = useRef<HTMLDivElement | null>(null);
  const retranscribeMenuRef = useRef<HTMLDivElement | null>(null);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const loadedTranscriptKeyRef = useRef<string | null>(null);

  useEffect(() => {
    return () => {
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
    };
  }, []);

  // 切换录音段时清空旧逐字稿缓存状态（不立刻读盘，等用户展开抽屉再按需加载）
  useEffect(() => {
    loadedTranscriptKeyRef.current = null;
    setTranscriptData(null);
    setConfirmDelete(false);
    setRetranscribedBanner(false);
  }, [
    noteId,
    currentRecording?.id,
    currentRecording?.audio_rel_path,
    currentRecording?.transcript_rel_path,
  ]);

  // 仅当用户真正展开逐字稿抽屉时才发起磁盘 I/O 拉取逐字稿（滚动 100 张录音卡 0 逐字稿 I/O）
  useEffect(() => {
    if (!transcriptOpen || !currentRecording) return;
    const key = `${noteId}:${currentRecording.id}`;
    if (loadedTranscriptKeyRef.current === key && transcriptData) return;

    let cancelled = false;
    setLoadingTranscript(true);
    void moteApi
      .getNoteTranscript({ noteId, recordingId: currentRecording.id })
      .then((res) => {
        if (!cancelled) {
          loadedTranscriptKeyRef.current = key;
          setTranscriptData(res);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setTranscriptData(null);
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingTranscript(false);
      });

    return () => {
      cancelled = true;
    };
  }, [transcriptOpen, noteId, currentRecording, transcriptData]);

  // 点击外部关闭下拉菜单
  useEffect(() => {
    if (!templateMenuOpen && !retranscribeMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (
        templateMenuOpen &&
        templateMenuRef.current &&
        !templateMenuRef.current.contains(e.target as Node)
      ) {
        setTemplateMenuOpen(false);
      }
      if (
        retranscribeMenuOpen &&
        retranscribeMenuRef.current &&
        !retranscribeMenuRef.current.contains(e.target as Node)
      ) {
        setRetranscribeMenuOpen(false);
      }
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [templateMenuOpen, retranscribeMenuOpen]);

  const audioUrl = useMemo(() => {
    if (!currentRecording) return "";
    if (transcriptData?.audio_abs_path) {
      return resolveAudioUrl(transcriptData.audio_abs_path, vaultPath);
    }
    return resolveAudioUrl(currentRecording.audio_rel_path, vaultPath);
  }, [currentRecording, transcriptData?.audio_abs_path, vaultPath]);

  // 响应外部（SafeMarkdownPreview 时间戳徽章）跳转播放请求
  useEffect(() => {
    if (!audioSeekTarget || !currentRecording || !audioUrl) return;
    audioPlayer.handleExternalSeek(
      audioSeekTarget.nonce,
      {
        noteId,
        recordingId: currentRecording.id,
        audioUrl,
        fallbackDuration: currentRecording.duration_secs || 0,
      },
      audioSeekTarget.seconds,
    );
  }, [audioSeekTarget, noteId, currentRecording, audioUrl]);

  const isActiveTrack = Boolean(
    currentRecording &&
      playbackSlice.isActiveNote &&
      playbackSlice.playingRecIdForThisNote === currentRecording.id,
  );
  const savedPos =
    !isActiveTrack && currentRecording
      ? audioPlayer.getSavedPosition(noteId, currentRecording.id)
      : null;
  const playing = isActiveTrack && playbackSlice.playing;
  const currentTime = isActiveTrack
    ? playbackSlice.currentTime
    : (savedPos?.currentTime ?? 0);
  const duration = isActiveTrack
    ? playbackSlice.duration
    : (savedPos?.duration ?? currentRecording?.duration_secs ?? 0);
  const playbackRate = playbackSlice.playbackRate;

  const seekToSeconds = useCallback(
    (sec: number, autoPlay = true) => {
      if (!currentRecording || !audioUrl) {
        useMoteStore.getState().showNotice(t("voice.audioNotReadyBrowser"));
        return;
      }
      audioPlayer.seekTo(
        {
          noteId,
          recordingId: currentRecording.id,
          audioUrl,
          fallbackDuration: currentRecording.duration_secs || 0,
        },
        sec,
        autoPlay,
      );
    },
    [currentRecording, audioUrl, noteId, t],
  );

  const togglePlay = () => {
    if (!currentRecording || !audioUrl) {
      useMoteStore.getState().showNotice(t("voice.audioNotReady"));
      return;
    }
    void audioPlayer
      .togglePlay({
        noteId,
        recordingId: currentRecording.id,
        audioUrl,
        fallbackDuration: currentRecording.duration_secs || 0,
      })
      .then((res) => {
        if (res === "failed") {
          useMoteStore.getState().showNotice(t("voice.playFailed"));
        }
      });
  };

  const handleCopyTranscript = async () => {
    if (!transcriptData) return;
    const text =
      transcriptData.raw_markdown.trim() ||
      transcriptData.segments
        .map((s) => `[${formatMsTimestamp(s.start_ms)}] [${trackMeta(s.track).label}] ${s.text}`)
        .join("\n");
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      setCopiedTranscript(true);
      useMoteStore.getState().showNotice(t("voice.copiedTranscript"));
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = setTimeout(() => {
        copiedTimerRef.current = null;
        setCopiedTranscript(false);
      }, 1600);
    } catch {
      useMoteStore.getState().showNotice(t("ctx.copyFailed"));
    }
  };

  const handleDeleteRecording = async () => {
    if (!currentRecording || deletingRec) return;
    setDeletingRec(true);
    try {
      await useMoteStore.getState().deleteRecording(noteId, currentRecording.id);
      setConfirmDelete(false);
      setTranscriptOpen(false);
    } finally {
      setDeletingRec(false);
    }
  };

  const handleRetranscribe = async (preset: AsrPreset) => {
    if (!currentRecording || isRetranscribingThis) return;
    setRetranscribeMenuOpen(false);
    setRetranscribedBanner(false);
    const updated = await useMoteStore.getState().retranscribeRecording({
      noteId,
      recordingId: currentRecording.id,
      presetOverride: preset,
    });
    if (updated) {
      loadedTranscriptKeyRef.current = `${noteId}:${currentRecording.id}`;
      setTranscriptData(updated);
      setRetranscribedBanner(true);
    }
  };

  const hasLlmConfigured = Boolean(
    config?.llm_base_url?.trim() && config?.llm_model?.trim(),
  );
  const remoteAsrConfigured = Boolean(
    asrPresetsSnapshot?.remote_configured || hasRemoteAsrConfig(config),
  );
  const lightAsrDownloaded = Boolean(
    asrPresetsSnapshot?.presets.find((p) => p.preset === "sense-voice-small-int8")
      ?.downloaded,
  );
  const highAsrDownloaded = Boolean(
    asrPresetsSnapshot?.presets.find((p) => p.preset === "fun-asr-nano-2512-int8")
      ?.downloaded,
  );

  const totalDuration = duration > 0 ? duration : (currentRecording?.duration_secs ?? 0);
  const progressPct = totalDuration > 0 ? Math.min(100, (currentTime / totalDuration) * 100) : 0;
  const usedTemplate = currentRecording?.template_id
    ? templates.find((tpl) => tpl.id === currentRecording.template_id)
    : null;

  return (
    <div
      onClick={stopBubble}
      onMouseDown={stopBubble}
      className={`rounded-xl border border-[var(--mote-border)] bg-[var(--mote-list)]/60 transition-colors ${
        variant === "focus" ? "mb-5" : "mb-3"
      }`}
    >
      {recordings.length > 1 && (
        <div className="flex items-center gap-1.5 overflow-x-auto border-b border-[var(--mote-border)] px-3 py-1.5 no-scrollbar">
          {recordings.map((rec, idx) => {
            const selected = rec.id === currentRecording?.id;
            return (
              <button
                key={rec.id}
                type="button"
                onClick={() => audioPlayer.setSelectedRecording(noteId, rec.id)}
                className={`shrink-0 rounded-md px-2 py-0.5 text-[11px] tabular-nums transition-colors ${
                  selected
                    ? "bg-[var(--mote-active)] font-medium text-[var(--mote-accent)]"
                    : "text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
                }`}
              >
                {t("voice.recordingLabel", {
                  index: idx + 1,
                  duration: formatDuration(rec.duration_secs),
                })}
              </button>
            );
          })}
        </div>
      )}

      <div className="flex flex-wrap items-center gap-2 px-3 py-2">
        <button
          type="button"
          onClick={togglePlay}
          title={playing ? t("voice.pausePlayback") : t("voice.playRecording")}
          className="flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-[var(--mote-accent)] text-white transition-opacity hover:opacity-90"
        >
          {playing ? (
            <Pause className="h-3.5 w-3.5 fill-current" />
          ) : (
            <Play className="ml-0.5 h-3.5 w-3.5 fill-current" />
          )}
        </button>

        <div className="flex min-w-[120px] flex-1 items-center gap-2">
          <span className="w-10 shrink-0 text-right font-mono text-[11px] tabular-nums text-[var(--mote-text-secondary)]">
            {formatDuration(currentTime)}
          </span>
          <div className="relative flex flex-1 items-center">
            <div className="h-1 w-full overflow-hidden rounded-full bg-[var(--mote-border-strong)]/60">
              <div
                className="h-full origin-left rounded-full bg-[var(--mote-accent)]"
                style={{ width: `${progressPct}%` }}
              />
            </div>
            <input
              type="range"
              aria-label={t("voice.audioProgressAria")}
              min={0}
              max={Math.max(1, totalDuration)}
              step={0.1}
              value={Math.min(currentTime, Math.max(1, totalDuration))}
              onChange={(e) => {
                const next = Number(e.target.value);
                seekToSeconds(next, playing);
              }}
              className="absolute inset-0 h-4 w-full cursor-pointer opacity-0"
            />
          </div>
          <span className="w-10 shrink-0 font-mono text-[11px] tabular-nums text-[var(--mote-text-muted)]">
            {formatDuration(totalDuration)}
          </span>
        </div>

        <button
          type="button"
          onClick={() => audioPlayer.cyclePlaybackRate()}
          title={t("voice.playbackSpeedTooltip")}
          className="rounded-md px-1.5 py-0.5 font-mono text-[11px] tabular-nums text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
        >
          {playbackRate}x
        </button>

        <button
          type="button"
          onClick={() => setTranscriptOpen((o) => !o)}
          className={`flex items-center gap-1 rounded-lg px-2 py-1 text-[11.5px] transition-colors ${
            transcriptOpen
              ? "bg-[var(--mote-active)] text-[var(--mote-accent)]"
              : "text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
          }`}
        >
          <FileText className="h-3 w-3" />
          <span>{t("voice.transcript")}</span>
          {transcriptData && transcriptData.segments.length > 0 && (
            <span className="text-[10.5px] tabular-nums opacity-75">
              ({transcriptData.segments.length})
            </span>
          )}
        </button>

        {!readOnly && currentRecording && (
          <div ref={retranscribeMenuRef} className="relative">
            <button
              type="button"
              disabled={isRetranscribingThis}
              onClick={() => {
                setTemplateMenuOpen(false);
                if (!asrPresetsSnapshot) {
                  void useMoteStore.getState().refreshAsrPresetsSnapshot();
                }
                setRetranscribeMenuOpen((o) => !o);
              }}
              title={t("voice.retranscribeTooltip")}
              className={`flex items-center gap-1 rounded-lg px-2 py-1 text-[11.5px] transition-colors disabled:opacity-60 ${
                retranscribeMenuOpen
                  ? "bg-[var(--mote-active)] text-[var(--mote-accent)]"
                  : "text-[var(--mote-text-secondary)] hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)]"
              }`}
            >
              {isRetranscribingThis ? (
                <Loader2 className="h-3 w-3 animate-spin text-[var(--mote-accent)]" />
              ) : (
                <RefreshCw className="h-3 w-3" />
              )}
              <span>
                {isRetranscribingThis ? t("voice.retranscribing") : t("voice.retranscribe")}
              </span>
              {!isRetranscribingThis && <ChevronDown className="h-3 w-3 opacity-65" />}
            </button>

            {retranscribeMenuOpen && (
              <div className="anim-qc-enter absolute right-0 top-8 z-40 w-64 overflow-hidden rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] shadow-[var(--mote-shadow-float)]">
                <div className="border-b border-[var(--mote-border)] px-3 py-2">
                  <div className="text-[11.5px] font-medium text-[var(--mote-text)]">
                    {t("voice.chooseEngineTitle")}
                  </div>
                  <div className="mt-0.5 text-[10.5px] text-[var(--mote-text-muted)]">
                    {t("voice.chooseEngineSubtitle")}
                  </div>
                </div>

                <div className="space-y-0.5 p-1.5">
                  <button
                    type="button"
                    onClick={() => {
                      if (!lightAsrDownloaded) {
                        setRetranscribeMenuOpen(false);
                        useMoteStore.getState().showNotice(t("voice.lightNotReadyNotice"));
                        useMoteStore.getState().openSettings("voice");
                        return;
                      }
                      void handleRetranscribe("sense-voice-small-int8");
                    }}
                    className={`w-full rounded-lg px-2.5 py-2 text-left transition-colors ${
                      lightAsrDownloaded
                        ? "hover:bg-[var(--mote-hover)]"
                        : "opacity-60 hover:bg-[var(--mote-hover)]/60"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-[12px] font-medium text-[var(--mote-text)]">
                        {t("voice.retranscribeLight")}
                      </span>
                      {!lightAsrDownloaded && (
                        <span className="shrink-0 rounded bg-[var(--mote-hover)] px-1.5 py-0.5 text-[10px] text-[var(--mote-text-muted)]">
                          {t("voice.goDownload")}
                        </span>
                      )}
                    </div>
                    <div className="mt-0.5 text-[10.5px] text-[var(--mote-text-muted)]">
                      {lightAsrDownloaded
                        ? t("voice.lightReadyDesc")
                        : t("voice.lightMissingDesc")}
                    </div>
                  </button>

                  <button
                    type="button"
                    onClick={() => {
                      if (!highAsrDownloaded) {
                        setRetranscribeMenuOpen(false);
                        useMoteStore.getState().showNotice(t("voice.highNotReadyNotice"));
                        useMoteStore.getState().openSettings("voice");
                        return;
                      }
                      void handleRetranscribe("fun-asr-nano-2512-int8");
                    }}
                    className={`w-full rounded-lg px-2.5 py-2 text-left transition-colors ${
                      highAsrDownloaded
                        ? "hover:bg-[var(--mote-hover)]"
                        : "opacity-60 hover:bg-[var(--mote-hover)]/60"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-[12px] font-medium text-[var(--mote-text)]">
                        {t("voice.retranscribeHigh")}
                      </span>
                      {!highAsrDownloaded && (
                        <span className="shrink-0 rounded bg-[var(--mote-hover)] px-1.5 py-0.5 text-[10px] text-[var(--mote-text-muted)]">
                          {t("voice.goDownload")}
                        </span>
                      )}
                    </div>
                    <div className="mt-0.5 text-[10.5px] text-[var(--mote-text-muted)]">
                      {highAsrDownloaded
                        ? t("voice.highReadyDesc")
                        : t("voice.highMissingDesc")}
                    </div>
                  </button>

                  <button
                    type="button"
                    onClick={() => {
                      if (!remoteAsrConfigured) {
                        setRetranscribeMenuOpen(false);
                        useMoteStore.getState().showNotice(t("voice.cloudNotReadyNotice"));
                        useMoteStore.getState().openSettings("voice");
                        return;
                      }
                      void handleRetranscribe("remote-api");
                    }}
                    className={`w-full rounded-lg px-2.5 py-2 text-left transition-colors ${
                      remoteAsrConfigured
                        ? "hover:bg-[var(--mote-hover)]"
                        : "opacity-60 hover:bg-[var(--mote-hover)]/60"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-[12px] font-medium text-[var(--mote-text)]">
                        {t("voice.retranscribeCloud")}
                      </span>
                      {!remoteAsrConfigured && (
                        <span className="shrink-0 rounded bg-[var(--mote-hover)] px-1.5 py-0.5 text-[10px] text-[var(--mote-text-muted)]">
                          {t("voice.goConfig")}
                        </span>
                      )}
                    </div>
                    <div className="mt-0.5 truncate text-[10.5px] text-[var(--mote-text-muted)]">
                      {remoteAsrConfigured
                        ? `${config?.asr_api_model || t("voice.openaiCompatibleApi")}`
                        : t("voice.cloudMissingDesc")}
                    </div>
                  </button>
                </div>
              </div>
            )}
          </div>
        )}

        {!readOnly && currentRecording && (
          <div ref={templateMenuRef} className="relative">
            <button
              type="button"
              disabled={isGeneratingThis}
              onClick={() => {
                if (templates.length === 0) {
                  void useMoteStore.getState().refreshTemplates();
                }
                setTemplateMenuOpen((o) => !o);
              }}
              className="flex items-center gap-1 rounded-lg border border-[var(--mote-accent)]/30 bg-[var(--mote-accent-soft)] px-2.5 py-1 text-[11.5px] font-medium text-[var(--mote-accent)] transition-colors hover:bg-[var(--mote-accent)] hover:text-white disabled:opacity-55"
            >
              {isGeneratingThis ? (
                <Loader2 className="h-3 w-3 animate-spin" />
              ) : (
                <Sparkles className="h-3 w-3" />
              )}
              <span>
                {isGeneratingThis
                  ? t("voice.summarizing")
                  : usedTemplate
                    ? t("voice.regenerateSummary")
                    : t("voice.generateSummary")}
              </span>
              <ChevronDown className="h-3 w-3 opacity-75" />
            </button>

            {templateMenuOpen && (
              <div className="anim-qc-enter absolute right-0 top-8 z-40 w-72 overflow-hidden rounded-xl border border-[var(--mote-border-strong)] bg-[var(--mote-surface-elevated)] shadow-[var(--mote-shadow-float)]">
                <div className="border-b border-[var(--mote-border)] px-3 py-2">
                  <div className="text-[11.5px] font-medium text-[var(--mote-text)]">
                    {usedTemplate
                      ? t("voice.lastUsedTemplate", { name: usedTemplate.name })
                      : t("voice.chooseTemplate")}
                  </div>
                  <div className="mt-0.5 text-[10.5px] text-[var(--mote-text-muted)]">
                    {t("voice.templateKeepNotesHint")}
                  </div>
                </div>

                {!hasLlmConfigured && (
                  <div className="flex items-center justify-between gap-2 border-b border-amber-500/20 bg-amber-500/[0.08] px-3 py-2 text-[11px]">
                    <span className="text-amber-700 dark:text-amber-300">
                      {t("voice.llmRequiredHint")}
                    </span>
                    <button
                      type="button"
                      onClick={() => {
                        setTemplateMenuOpen(false);
                        useMoteStore.getState().openSettings("ai");
                      }}
                      className="flex shrink-0 items-center gap-1 rounded-md bg-[var(--mote-surface)] px-2 py-0.5 font-medium text-[var(--mote-accent)] ring-1 ring-[var(--mote-border)] hover:bg-[var(--mote-hover)]"
                    >
                      <Settings className="h-2.5 w-2.5" />
                      <span>{t("voice.goConfig")}</span>
                    </button>
                  </div>
                )}

                <div className="mote-scroll max-h-60 overflow-y-auto p-1.5">
                  {templates.length === 0 ? (
                    <div className="px-2 py-3 text-center text-[11.5px] text-[var(--mote-text-muted)]">
                      {t("voice.loadingTemplates")}
                    </div>
                  ) : (
                    templates.map((tpl) => {
                      const isUsed = currentRecording.template_id === tpl.id;
                      return (
                        <button
                          key={tpl.id}
                          type="button"
                          onClick={() => {
                            setTemplateMenuOpen(false);
                            if (!hasLlmConfigured) {
                              useMoteStore.getState().showNotice(t("voice.needLlmNotice"));
                              useMoteStore.getState().openSettings("ai");
                              return;
                            }
                            void useMoteStore.getState().generateSummary({
                              noteId,
                              recordingId: currentRecording.id,
                              templateId: tpl.id,
                              applyMode: "replace-summary-block",
                            });
                          }}
                          className="w-full rounded-lg px-2.5 py-2 text-left transition-colors hover:bg-[var(--mote-hover)]"
                        >
                          <div className="flex items-center justify-between gap-2">
                            <span className="text-[12px] font-medium text-[var(--mote-text)]">
                              {tpl.name}
                            </span>
                            <div className="flex items-center gap-1">
                              {isUsed && (
                                <span className="rounded bg-[var(--mote-accent-soft)] px-1.5 py-0.5 text-[10px] text-[var(--mote-accent)]">
                                  {t("voice.usedBadge")}
                                </span>
                              )}
                              <span className="rounded bg-[var(--mote-hover)] px-1.5 py-0.5 text-[10px] text-[var(--mote-text-muted)]">
                                {tpl.category}
                              </span>
                            </div>
                          </div>
                          {tpl.description && (
                            <p className="mt-0.5 line-clamp-2 text-[11px] leading-relaxed text-[var(--mote-text-muted)]">
                              {tpl.description}
                            </p>
                          )}
                        </button>
                      );
                    })
                  )}
                </div>

                <div className="border-t border-[var(--mote-border)] px-3 py-1.5 text-right">
                  <button
                    type="button"
                    onClick={() => {
                      setTemplateMenuOpen(false);
                      useMoteStore.getState().openSettings("templates");
                    }}
                    className="text-[11px] text-[var(--mote-text-muted)] hover:text-[var(--mote-accent)]"
                  >
                    {t("voice.manageTemplates")}
                  </button>
                </div>
              </div>
            )}
          </div>
        )}
      </div>

      {isRetranscribingThis && retranscribingPreset && (
        <div className="flex items-center justify-between gap-2 border-t border-[var(--mote-border)] bg-[var(--mote-accent-soft)]/25 px-3 py-2 text-[11.5px]">
          <div className="flex items-center gap-2 text-[var(--mote-accent)]">
            <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin" />
            <span>
              {t("voice.retranscribingNotice", {
                preset: asrPresetDisplayName(retranscribingPreset),
              })}
            </span>
          </div>
        </div>
      )}

      {!isRetranscribingThis && retranscribedBanner && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-emerald-500/20 bg-emerald-500/[0.06] px-3 py-1.5 text-[11.5px]">
          <span className="text-emerald-700 dark:text-emerald-300">
            {t("voice.retranscribedDone")}
          </span>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => {
                setTranscriptOpen(true);
                setRetranscribedBanner(false);
              }}
              className="text-[11px] font-medium text-[var(--mote-accent)] hover:underline"
            >
              {t("voice.viewTranscript")}
            </button>
            <button
              type="button"
              onClick={() => setRetranscribedBanner(false)}
              className="text-[11px] text-[var(--mote-text-muted)] hover:text-[var(--mote-text)]"
            >
              {t("common.gotIt")}
            </button>
          </div>
        </div>
      )}

      {isGeneratingThis && <SummaryGeneratingPanel />}

      {transcriptOpen && (
        <div className="border-t border-[var(--mote-border)] px-3 py-2.5">
          <div className="mb-2 flex items-center justify-between gap-2">
            <div className="flex items-center gap-1.5 text-[11px] text-[var(--mote-text-muted)]">
              <span>{t("voice.rawTranscript")}</span>
              {currentRecording?.dual_track && (
                <span className="rounded bg-[var(--mote-hover)] px-1.5 py-0.5 text-[10px]">
                  {t("voice.dualTrack")}
                </span>
              )}
              <span>{t("voice.clickTimestampHint")}</span>
            </div>
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                disabled={!transcriptData || transcriptData.segments.length === 0}
                onClick={() => void handleCopyTranscript()}
                className="flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] text-[var(--mote-text-secondary)] transition-colors hover:bg-[var(--mote-hover)] hover:text-[var(--mote-text)] disabled:opacity-40"
              >
                {copiedTranscript ? (
                  <Check className="h-3 w-3 text-emerald-600" />
                ) : (
                  <Copy className="h-3 w-3" />
                )}
                <span>{copiedTranscript ? t("common.copied") : t("common.copy")}</span>
              </button>

              {!readOnly &&
                currentRecording &&
                (confirmDelete ? (
                  <div className="flex items-center gap-1">
                    <button
                      type="button"
                      disabled={deletingRec}
                      onClick={() => void handleDeleteRecording()}
                      className="rounded-md bg-[var(--mote-danger)] px-2 py-0.5 text-[11px] text-white hover:opacity-90 disabled:opacity-50"
                    >
                      {deletingRec ? t("common.deleting") : t("common.confirmDelete")}
                    </button>
                    <button
                      type="button"
                      onClick={() => setConfirmDelete(false)}
                      className="rounded-md px-1.5 py-0.5 text-[11px] text-[var(--mote-text-muted)] hover:bg-[var(--mote-hover)]"
                    >
                      {t("common.cancel")}
                    </button>
                  </div>
                ) : (
                  <button
                    type="button"
                    onClick={() => setConfirmDelete(true)}
                    title={t("voice.deleteRecordingTooltip")}
                    className="flex items-center gap-0.5 rounded-md px-1.5 py-0.5 text-[11px] text-[var(--mote-text-muted)] transition-colors hover:bg-[var(--mote-danger-soft)] hover:text-[var(--mote-danger)]"
                  >
                    <Trash2 className="h-3 w-3" />
                    <span>{t("common.delete")}</span>
                  </button>
                ))}
            </div>
          </div>

          <div className="mote-scroll max-h-52 overflow-y-auto">
            {loadingTranscript ? (
              <div className="py-3 text-center text-[11.5px] text-[var(--mote-text-muted)]">
                {t("voice.loadingTranscript")}
              </div>
            ) : !transcriptData || transcriptData.segments.length === 0 ? (
              <div className="py-2 text-[11.5px] text-[var(--mote-text-muted)]">
                {t("voice.emptyTranscript")}
              </div>
            ) : (
              <div className="space-y-1.5">
                {transcriptData.segments.map((seg, idx) => (
                  <TranscriptSegmentRow
                    key={`${seg.start_ms}-${idx}`}
                    seg={seg}
                    onSeek={(sec) => seekToSeconds(sec)}
                  />
                ))}
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
});

function TranscriptSegmentRow({
  seg,
  onSeek,
}: {
  seg: TranscriptSegment;
  onSeek?: (seconds: number) => void;
}) {
  const meta = trackMeta(seg.track);
  const tsLabel = formatMsTimestamp(seg.start_ms);
  const startSec = Math.floor(seg.start_ms / 1000);

  return (
    <div
      className={`flex items-start gap-2 rounded-lg px-2 py-1.5 text-[12.5px] leading-relaxed ${meta.bubbleClass}`}
    >
      {onSeek ? (
        <button
          type="button"
          onClick={() => onSeek(startSec)}
          title={translate("voice.jumpToTime", { time: tsLabel })}
          className="mt-0.5 shrink-0 rounded bg-[var(--mote-card-fresh)]/80 px-1.5 py-0.5 font-mono text-[10.5px] tabular-nums text-[var(--mote-accent)] ring-1 ring-[var(--mote-border)] transition-colors hover:bg-[var(--mote-accent)] hover:text-white"
        >
          {tsLabel}
        </button>
      ) : (
        <span className="mt-0.5 shrink-0 font-mono text-[10.5px] tabular-nums text-[var(--mote-text-muted)]">
          [{tsLabel}]
        </span>
      )}
      <span
        className={`mt-0.5 shrink-0 rounded px-1.5 py-0.2 text-[10.5px] font-medium ${meta.badgeClass}`}
      >
        {meta.label}
      </span>
      <span className="min-w-0 flex-1 break-words text-[var(--mote-text)]">
        {seg.text}
      </span>
    </div>
  );
}
