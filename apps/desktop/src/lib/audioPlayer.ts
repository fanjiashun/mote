import { useRef, useSyncExternalStore } from "react";

export const PLAYBACK_RATES = [1, 1.5, 2] as const;

const MAX_SAVED_POSITIONS = 200;
const MAX_SELECTED_RECORDINGS = 200;

export interface AudioTrackTarget {
  noteId: string;
  recordingId: string;
  audioUrl: string;
  fallbackDuration?: number;
}

export interface AudioPlaybackSnapshot {
  noteId: string | null;
  recordingId: string | null;
  audioUrl: string;
  playing: boolean;
  currentTime: number;
  duration: number;
  playbackRate: number;
  /** 记录每张卡片当前选中的录音 ID，确保卡片页与全屏放大视图保持一致 */
  selectedRecordingByNote: Record<string, string>;
}

interface SavedTrackPosition {
  currentTime: number;
  duration: number;
}

function trackKey(noteId: string, recordingId: string): string {
  return `${noteId}:${recordingId}`;
}

/**
 * 全局单例音频播放控制器：
 * - 整个应用共享唯一一个 HTMLAudioElement，解决卡片页与全屏专注页（FocusEditorModal）播放状态同步；
 * - 支持带 selector 的精准订阅（useAudioPlaybackSelector），避免任意卡片播放时触发所有无关录音卡 4Hz 重绘；
 * - 内置容量上限裁剪与 error 异常自愈。
 */
class GlobalAudioPlayer {
  private audio: HTMLAudioElement | null = null;
  private listeners = new Set<() => void>();
  private pendingSeek: number | null = null;
  private pendingAutoPlay = false;
  private lastHandledSeekNonce = -1;
  private savedPositions = new Map<string, SavedTrackPosition>();

  private snapshot: AudioPlaybackSnapshot = {
    noteId: null,
    recordingId: null,
    audioUrl: "",
    playing: false,
    currentTime: 0,
    duration: 0,
    playbackRate: PLAYBACK_RATES[0],
    selectedRecordingByNote: {},
  };

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  getSnapshot = (): AudioPlaybackSnapshot => {
    return this.snapshot;
  };

  private emit(): void {
    this.listeners.forEach((fn) => fn());
  }

  private updateSnapshot(patch: Partial<AudioPlaybackSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...patch };
    this.emit();
  }

  private ensureAudio(): HTMLAudioElement | null {
    if (typeof window === "undefined" || typeof Audio === "undefined") {
      return null;
    }
    if (this.audio) return this.audio;

    const el = new Audio();
    el.preload = "metadata";

    el.addEventListener("loadedmetadata", () => {
      const nextDuration =
        Number.isFinite(el.duration) && el.duration > 0
          ? el.duration
          : this.snapshot.duration;
      el.playbackRate = this.snapshot.playbackRate;

      let nextTime = el.currentTime;
      if (this.pendingSeek !== null) {
        const clamped =
          nextDuration > 0
            ? Math.min(Math.max(0, this.pendingSeek), nextDuration)
            : Math.max(0, this.pendingSeek);
        this.pendingSeek = null;
        el.currentTime = clamped;
        nextTime = clamped;
      }

      this.rememberCurrentPosition(nextTime, nextDuration);
      this.updateSnapshot({
        duration: nextDuration,
        currentTime: nextTime,
      });

      if (this.pendingAutoPlay) {
        this.pendingAutoPlay = false;
        void el.play().catch(() => {
          this.updateSnapshot({ playing: false });
        });
      }
    });

    el.addEventListener("timeupdate", () => {
      const t = Number.isFinite(el.currentTime) ? el.currentTime : 0;
      const d =
        Number.isFinite(el.duration) && el.duration > 0
          ? el.duration
          : this.snapshot.duration;
      this.rememberCurrentPosition(t, d);
      if (
        Math.abs(t - this.snapshot.currentTime) >= 0.05 ||
        Math.abs(d - this.snapshot.duration) >= 0.1
      ) {
        this.updateSnapshot({ currentTime: t, duration: d });
      }
    });

    el.addEventListener("play", () => {
      el.playbackRate = this.snapshot.playbackRate;
      this.updateSnapshot({ playing: true });
    });

    el.addEventListener("pause", () => {
      this.updateSnapshot({ playing: false });
    });

    el.addEventListener("ended", () => {
      this.rememberCurrentPosition(0, this.snapshot.duration);
      this.updateSnapshot({ playing: false, currentTime: 0 });
    });

    el.addEventListener("error", () => {
      this.pendingSeek = null;
      this.pendingAutoPlay = false;
      if (this.snapshot.playing) {
        this.updateSnapshot({ playing: false });
      }
    });

    this.audio = el;
    return el;
  }

  private rememberCurrentPosition(currentTime: number, duration: number): void {
    const { noteId, recordingId } = this.snapshot;
    if (!noteId || !recordingId) return;
    const key = trackKey(noteId, recordingId);
    // 维护 LRU 顺序并限制最大容量
    if (this.savedPositions.has(key)) {
      this.savedPositions.delete(key);
    }
    this.savedPositions.set(key, { currentTime, duration });
    if (this.savedPositions.size > MAX_SAVED_POSITIONS) {
      const oldest = this.savedPositions.keys().next().value;
      if (oldest !== undefined) {
        this.savedPositions.delete(oldest);
      }
    }
  }

  private nextSelectedRecordingMap(
    noteId: string,
    recordingId: string,
  ): Record<string, string> {
    const prev = this.snapshot.selectedRecordingByNote;
    const keys = Object.keys(prev);
    if (keys.length < MAX_SELECTED_RECORDINGS || noteId in prev) {
      return { ...prev, [noteId]: recordingId };
    }
    const trimmed: Record<string, string> = {};
    const keepStart = keys.length - MAX_SELECTED_RECORDINGS + 1;
    for (let i = keepStart; i < keys.length; i += 1) {
      const k = keys[i];
      trimmed[k] = prev[k];
    }
    trimmed[noteId] = recordingId;
    return trimmed;
  }

  getSavedPosition(noteId: string, recordingId: string): SavedTrackPosition | null {
    return this.savedPositions.get(trackKey(noteId, recordingId)) ?? null;
  }

  setSelectedRecording(noteId: string, recordingId: string): void {
    if (this.snapshot.selectedRecordingByNote[noteId] === recordingId) return;
    this.updateSnapshot({
      selectedRecordingByNote: this.nextSelectedRecordingMap(noteId, recordingId),
    });
  }

  isActiveTrack(noteId: string, recordingId: string): boolean {
    return (
      this.snapshot.noteId === noteId && this.snapshot.recordingId === recordingId
    );
  }

  private loadTrack(target: AudioTrackTarget, startAt?: number): HTMLAudioElement | null {
    const el = this.ensureAudio();
    if (!el || !target.audioUrl) return null;

    const sameTrack =
      this.snapshot.noteId === target.noteId &&
      this.snapshot.recordingId === target.recordingId &&
      this.snapshot.audioUrl === target.audioUrl;

    if (sameTrack) {
      return el;
    }

    if (this.snapshot.noteId && this.snapshot.recordingId) {
      this.rememberCurrentPosition(this.snapshot.currentTime, this.snapshot.duration);
    }
    el.pause();

    const saved = this.savedPositions.get(trackKey(target.noteId, target.recordingId));
    const initialTime =
      startAt !== undefined ? Math.max(0, startAt) : (saved?.currentTime ?? 0);
    const initialDuration = Math.max(
      saved?.duration ?? 0,
      target.fallbackDuration ?? 0,
    );

    this.pendingSeek = initialTime > 0 ? initialTime : null;
    this.pendingAutoPlay = false;

    el.src = target.audioUrl;
    el.playbackRate = this.snapshot.playbackRate;
    el.load();

    this.updateSnapshot({
      noteId: target.noteId,
      recordingId: target.recordingId,
      audioUrl: target.audioUrl,
      playing: false,
      currentTime: initialTime,
      duration: initialDuration,
      selectedRecordingByNote: this.nextSelectedRecordingMap(
        target.noteId,
        target.recordingId,
      ),
    });

    return el;
  }

  async togglePlay(target: AudioTrackTarget): Promise<"ok" | "unavailable" | "failed"> {
    if (!target.audioUrl) return "unavailable";
    const sameTrack =
      this.snapshot.noteId === target.noteId &&
      this.snapshot.recordingId === target.recordingId &&
      this.snapshot.audioUrl === target.audioUrl;

    const el = this.loadTrack(target);
    if (!el) return "unavailable";

    if (sameTrack && !el.paused) {
      this.pendingAutoPlay = false;
      el.pause();
      return "ok";
    }

    el.playbackRate = this.snapshot.playbackRate;
    if (el.readyState >= 1 && this.pendingSeek !== null) {
      const clamped =
        Number.isFinite(el.duration) && el.duration > 0
          ? Math.min(this.pendingSeek, el.duration)
          : this.pendingSeek;
      this.pendingSeek = null;
      el.currentTime = clamped;
    }

    try {
      await el.play();
      return "ok";
    } catch {
      if (el.readyState < 1) {
        this.pendingAutoPlay = true;
        return "ok";
      }
      return "failed";
    }
  }

  seekTo(
    target: AudioTrackTarget,
    seconds: number,
    autoPlay = false,
  ): "ok" | "unavailable" {
    if (!target.audioUrl) return "unavailable";
    const safeSec = Math.max(0, Number.isFinite(seconds) ? seconds : 0);
    const sameTrack =
      this.snapshot.noteId === target.noteId &&
      this.snapshot.recordingId === target.recordingId &&
      this.snapshot.audioUrl === target.audioUrl;

    const el = this.loadTrack(target, safeSec);
    if (!el) return "unavailable";

    if (sameTrack && el.readyState >= 1) {
      const clamped =
        Number.isFinite(el.duration) && el.duration > 0
          ? Math.min(safeSec, el.duration)
          : safeSec;
      this.pendingSeek = null;
      el.currentTime = clamped;
      this.rememberCurrentPosition(clamped, el.duration || this.snapshot.duration);
      this.updateSnapshot({ currentTime: clamped });
      if (autoPlay) {
        el.playbackRate = this.snapshot.playbackRate;
        void el.play().catch(() => {});
      }
    } else {
      this.pendingSeek = safeSec;
      this.pendingAutoPlay = autoPlay;
      this.rememberCurrentPosition(safeSec, this.snapshot.duration);
      this.updateSnapshot({ currentTime: safeSec });
      if (autoPlay && el.readyState >= 1) {
        el.playbackRate = this.snapshot.playbackRate;
        void el.play().catch(() => {});
      }
    }

    return "ok";
  }

  handleExternalSeek(nonce: number, target: AudioTrackTarget, seconds: number): void {
    if (nonce <= this.lastHandledSeekNonce) return;
    this.lastHandledSeekNonce = nonce;
    this.seekTo(target, seconds, true);
  }

  cyclePlaybackRate(): number {
    const idx = PLAYBACK_RATES.indexOf(
      this.snapshot.playbackRate as (typeof PLAYBACK_RATES)[number],
    );
    const nextRate = PLAYBACK_RATES[(idx + 1) % PLAYBACK_RATES.length];
    if (this.audio) {
      this.audio.playbackRate = nextRate;
    }
    this.updateSnapshot({ playbackRate: nextRate });
    return nextRate;
  }

  pause(): void {
    this.pendingAutoPlay = false;
    if (this.audio && !this.audio.paused) {
      this.audio.pause();
    }
  }

  stopIfMatching(noteId: string, recordingId: string): void {
    this.savedPositions.delete(trackKey(noteId, recordingId));
    if (
      this.snapshot.noteId === noteId &&
      this.snapshot.recordingId === recordingId
    ) {
      this.resetPlayback();
    }
  }

  stopIfNote(noteId: string): void {
    for (const key of Array.from(this.savedPositions.keys())) {
      if (key.startsWith(`${noteId}:`)) {
        this.savedPositions.delete(key);
      }
    }
    if (noteId in this.snapshot.selectedRecordingByNote) {
      const nextMap = { ...this.snapshot.selectedRecordingByNote };
      delete nextMap[noteId];
      this.snapshot = { ...this.snapshot, selectedRecordingByNote: nextMap };
    }
    if (this.snapshot.noteId === noteId) {
      this.resetPlayback();
    } else {
      this.emit();
    }
  }

  private resetPlayback(): void {
    this.pendingSeek = null;
    this.pendingAutoPlay = false;
    if (this.audio) {
      this.audio.pause();
      this.audio.removeAttribute("src");
      this.audio.load();
    }
    this.updateSnapshot({
      noteId: null,
      recordingId: null,
      audioUrl: "",
      playing: false,
      currentTime: 0,
      duration: 0,
    });
  }
}

export const audioPlayer = new GlobalAudioPlayer();

export function useAudioPlayback(): AudioPlaybackSnapshot {
  return useSyncExternalStore(audioPlayer.subscribe, audioPlayer.getSnapshot);
}

/**
 * 精准按卡片/字段订阅音频状态，避免其它卡片播放时的 timeupdate 引发无关组件重渲染。
 */
export function useAudioPlaybackSelector<T>(
  selector: (snapshot: AudioPlaybackSnapshot) => T,
  isEqual: (a: T, b: T) => boolean = Object.is,
): T {
  const prevRef = useRef<{ has: boolean; value: T }>({
    has: false,
    value: undefined as T,
  });

  const getSelection = (): T => {
    const next = selector(audioPlayer.getSnapshot());
    if (prevRef.current.has && isEqual(prevRef.current.value, next)) {
      return prevRef.current.value;
    }
    prevRef.current = { has: true, value: next };
    return next;
  };

  return useSyncExternalStore(audioPlayer.subscribe, getSelection, getSelection);
}
