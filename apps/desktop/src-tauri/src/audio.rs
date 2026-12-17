use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use crossbeam_channel::{bounded, Receiver, Sender};
use mote_core::config::{AsrPreset, GlobalConfig};
use mote_core::frontmatter::validate_note_id;
use mote_core::local_asr::{
    dedup_dual_track_segments, format_transcript_markdown, LocalAsrManager, SileroVadStream,
    VadConfig, VadSegment,
};
use mote_core::model::{AudioTrack, RecordingMeta, TranscriptSegment};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

pub const TARGET_SAMPLE_RATE: u32 = 16_000;
const CHANNELS: u16 = 2; // L = [我] (麦克风), R = [对方] (系统音频)
const BITS_PER_SAMPLE: u16 = 16;

// ============================================================================
// 对外 DTO（与前端 moteApi.ts / useMoteStore.ts 契约严格一致）
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct AudioPermissionStatus {
    /// "authorized" | "denied" | "not_determined" | "restricted"
    pub mic_status: String,
    pub system_audio_supported: bool,
    pub macos_version: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveRecordingState {
    pub recording_id: String,
    pub note_id: String,
    /// "recording" | "paused" | "stopping"
    pub status: String,
    pub started_at: String,
    pub elapsed_secs: u64,
    pub capture_mic: bool,
    pub capture_system: bool,
    pub model_ready: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordingLevelEvent {
    pub recording_id: String,
    pub note_id: String,
    pub mic_level: f32,
    pub system_level: f32,
    pub elapsed_secs: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordingSegmentEvent {
    pub recording_id: String,
    pub note_id: String,
    pub segment: TranscriptSegment,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordingErrorEvent {
    pub recording_id: String,
    pub note_id: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MeetingSummaryDeltaEvent {
    pub note_id: String,
    pub recording_id: String,
    pub template_id: String,
    pub delta: String,
    pub done: bool,
}

// ============================================================================
// macOS Swift 原生音频采集桥接 FFI
// ============================================================================

#[cfg(target_os = "macos")]
type NativeAudioCallback =
    extern "C" fn(track: i32, samples: *const f32, frame_count: i32, user_data: *mut c_void);

#[cfg(target_os = "macos")]
extern "C" {
    fn mote_audio_check_permissions(
        mic_status_out: *mut i32,
        system_supported_out: *mut i32,
        version_buf: *mut c_char,
        version_buf_len: i32,
    );

    fn mote_audio_request_mic_permission() -> i32;

    fn mote_audio_start_capture(
        capture_mic: bool,
        capture_system: bool,
        callback: Option<NativeAudioCallback>,
        user_data: *mut c_void,
        err_buf: *mut c_char,
        err_buf_len: i32,
    ) -> i32;

    fn mote_audio_stop_capture();
}

/// 采样块：由 Swift 回调非阻塞推入 Rust 通道
struct AudioChunk {
    track: AudioTrack,
    samples: Vec<f32>,
}

/// 透传给 C 回调的上下文（在停止原生采集后由 NativeCaptureHandle Drop 安全释放）
#[cfg(target_os = "macos")]
struct NativeCallbackContext {
    tx: Sender<AudioChunk>,
    paused: Arc<AtomicBool>,
    dropped_chunks: Arc<AtomicU64>,
}

#[cfg(target_os = "macos")]
extern "C" fn on_native_audio_samples(
    track_code: i32,
    samples: *const f32,
    frame_count: i32,
    user_data: *mut c_void,
) {
    if samples.is_null() || frame_count <= 0 || user_data.is_null() {
        return;
    }
    let ctx = unsafe { &*(user_data as *const NativeCallbackContext) };
    if ctx.paused.load(Ordering::Relaxed) {
        return;
    }
    let slice = unsafe { std::slice::from_raw_parts(samples, frame_count as usize) };
    let track = match track_code {
        0 => AudioTrack::Me,
        1 => AudioTrack::Other,
        _ => AudioTrack::Mixed,
    };
    // 使用 try_send 绝对不阻塞 Core Audio 实时音频线程；丢包时累加计数用于监控诊断
    if ctx
        .tx
        .try_send(AudioChunk {
            track,
            samples: slice.to_vec(),
        })
        .is_err()
    {
        ctx.dropped_chunks.fetch_add(1, Ordering::Relaxed);
    }
}

/// RAII 句柄：保证 Drop 时先同步关闭 Swift 回调门控、停止原生采集并排空队列，再释放回调上下文
struct NativeCaptureHandle {
    #[cfg(target_os = "macos")]
    ctx_ptr: *mut NativeCallbackContext,
}

#[cfg(target_os = "macos")]
unsafe impl Send for NativeCaptureHandle {}

impl Drop for NativeCaptureHandle {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        unsafe {
            mote_audio_stop_capture();
            if !self.ctx_ptr.is_null() {
                let _ = Box::from_raw(self.ctx_ptr);
                self.ctx_ptr = std::ptr::null_mut();
            }
        }
    }
}

/// 在获取录音互斥锁之前提前完成麦克风权限弹窗等待（最长可能阻塞 30s），
/// 彻底避免持锁导致主线程或状态查询被阻塞。
pub fn preflight_mic_permission(capture_mic: bool) -> Result<(), String> {
    if !capture_mic {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let status = unsafe { mote_audio_request_mic_permission() };
        if status != 1 {
            return Err(
                "未获得麦克风访问权限，请在「系统设置 → 隐私与安全性 → 麦克风」中允许 Mote"
                    .to_string(),
            );
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("当前仅支持在 macOS 14.2+ 上使用原生音频录制".to_string())
    }
}

/// 查询当前系统的麦克风权限与系统音频采集能力
pub fn check_audio_permissions() -> AudioPermissionStatus {
    #[cfg(target_os = "macos")]
    {
        let mut mic_code: i32 = 0;
        let mut sys_supported: i32 = 0;
        let mut ver_buf = [0 as c_char; 64];
        unsafe {
            mote_audio_check_permissions(
                &mut mic_code,
                &mut sys_supported,
                ver_buf.as_mut_ptr(),
                ver_buf.len() as i32,
            );
        }
        let macos_version = unsafe { CStr::from_ptr(ver_buf.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_string();
        let mic_status = match mic_code {
            1 => "authorized",
            2 => "denied",
            3 => "restricted",
            _ => "not_determined",
        }
        .to_string();
        let system_audio_supported = sys_supported != 0;

        let hint = if mic_status == "denied" || mic_status == "restricted" {
            Some("请在「系统设置 → 隐私与安全性 → 麦克风」中允许 Mote 访问麦克风。".to_string())
        } else if !system_audio_supported {
            Some("系统音频双轨采集需要 macOS 14.2 及以上版本，当前仅支持麦克风单轨录制。".to_string())
        } else {
            None
        };

        AudioPermissionStatus {
            mic_status,
            system_audio_supported,
            macos_version,
            hint,
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        AudioPermissionStatus {
            mic_status: "denied".to_string(),
            system_audio_supported: false,
            macos_version: String::new(),
            hint: Some("当前仅支持在 macOS 14.2+ 上使用原生音频录制。".to_string()),
        }
    }
}

#[cfg(target_os = "macos")]
fn start_native_capture(
    capture_mic: bool,
    capture_system: bool,
    tx: Sender<AudioChunk>,
    paused: Arc<AtomicBool>,
    dropped_chunks: Arc<AtomicU64>,
) -> Result<(NativeCaptureHandle, bool, Option<String>), String> {
    let ctx = Box::new(NativeCallbackContext {
        tx,
        paused,
        dropped_chunks,
    });
    let ctx_ptr = Box::into_raw(ctx);
    let mut err_buf = [0 as c_char; 512];

    let code = unsafe {
        mote_audio_start_capture(
            capture_mic,
            capture_system,
            Some(on_native_audio_samples),
            ctx_ptr as *mut c_void,
            err_buf.as_mut_ptr(),
            err_buf.len() as i32,
        )
    };

    let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
        .to_string_lossy()
        .trim()
        .to_string();

    if code == 0 {
        Ok((NativeCaptureHandle { ctx_ptr }, capture_system, None))
    } else if code == 1 {
        let warning = if msg.is_empty() {
            "系统音频采集未就绪，已自动降级为仅录制麦克风".to_string()
        } else {
            msg
        };
        Ok((NativeCaptureHandle { ctx_ptr }, false, Some(warning)))
    } else {
        unsafe {
            let _ = Box::from_raw(ctx_ptr);
        }
        Err(if msg.is_empty() {
            format!("启动原生音频采集失败 (code={})", code)
        } else {
            msg
        })
    }
}

#[cfg(not(target_os = "macos"))]
fn start_native_capture(
    _capture_mic: bool,
    _capture_system: bool,
    _tx: Sender<AudioChunk>,
    _paused: Arc<AtomicBool>,
    _dropped_chunks: Arc<AtomicU64>,
) -> Result<(NativeCaptureHandle, bool, Option<String>), String> {
    Err("当前仅支持在 macOS 14.2+ 上使用原生音频录制".to_string())
}

// ============================================================================
// 抗崩溃 16kHz 立体声 16-bit PCM WAV 写入器（L=[我], R=[对方]）
// ============================================================================

pub struct StereoWavWriter {
    writer: BufWriter<File>,
    scratch_bytes: Vec<u8>,
    data_bytes: u64,
    frames_since_flush: u64,
}

impl StereoWavWriter {
    pub fn create(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建录音目录失败: {}", e))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .map_err(|e| format!("创建临时 WAV 文件失败: {}", e))?;

        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let header = build_wav_header(0);
        writer
            .write_all(&header)
            .map_err(|e| format!("写入 WAV 头失败: {}", e))?;
        writer
            .flush()
            .map_err(|e| format!("刷新 WAV 初始头失败: {}", e))?;

        Ok(Self {
            writer,
            scratch_bytes: Vec::with_capacity(16 * 1024),
            data_bytes: 0,
            frames_since_flush: 0,
        })
    }

    /// 写入一批立体声帧 (left = [我], right = [对方])，全程复用内部字节缓冲与 BufWriter
    pub fn write_stereo_frames(&mut self, pairs: &[(f32, f32)]) -> Result<(), String> {
        if pairs.is_empty() {
            return Ok(());
        }
        self.scratch_bytes.clear();
        self.scratch_bytes.reserve(pairs.len() * 4);
        for &(l, r) in pairs {
            let li = f32_to_i16(l);
            let ri = f32_to_i16(r);
            self.scratch_bytes.extend_from_slice(&li.to_le_bytes());
            self.scratch_bytes.extend_from_slice(&ri.to_le_bytes());
        }
        self.writer
            .write_all(&self.scratch_bytes)
            .map_err(|e| format!("写入 WAV 音频帧失败: {}", e))?;
        self.data_bytes = self
            .data_bytes
            .saturating_add(self.scratch_bytes.len() as u64);
        self.frames_since_flush += pairs.len() as u64;

        // 每约 2 秒（32000 帧）刷新一次 WAV 头部大小，异常崩溃也不丢已录音频
        if self.frames_since_flush >= (TARGET_SAMPLE_RATE as u64 * 2) {
            self.flush_header()?;
            self.frames_since_flush = 0;
        }
        Ok(())
    }

    pub fn flush_header(&mut self) -> Result<(), String> {
        self.writer
            .flush()
            .map_err(|e| format!("刷新 WAV 文件缓冲失败: {}", e))?;
        let header_data_bytes = self.data_bytes.min(u32::MAX as u64) as u32;
        let header = build_wav_header(header_data_bytes);
        let file = self.writer.get_mut();
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("WAV seek header 失败: {}", e))?;
        file.write_all(&header)
            .map_err(|e| format!("更新 WAV 头失败: {}", e))?;
        file.seek(SeekFrom::End(0))
            .map_err(|e| format!("WAV seek end 失败: {}", e))?;
        file.flush()
            .map_err(|e| format!("刷新 WAV 文件头失败: {}", e))?;
        Ok(())
    }

    pub fn finalize(mut self) -> Result<u64, String> {
        self.flush_header()?;
        let bytes_per_frame = (CHANNELS as u64) * ((BITS_PER_SAMPLE / 8) as u64);
        Ok(self.data_bytes / bytes_per_frame)
    }
}

fn f32_to_i16(sample: f32) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * 32767.0).round() as i16
}

fn build_wav_header(data_bytes: u32) -> [u8; 44] {
    let byte_rate = TARGET_SAMPLE_RATE * (CHANNELS as u32) * ((BITS_PER_SAMPLE / 8) as u32);
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&CHANNELS.to_le_bytes());
    h[24..28].copy_from_slice(&TARGET_SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

/// 调用 macOS 系统自带 `/usr/bin/afconvert` 将立体声 WAV 转为 64kbps AAC `.m4a`；
/// 若 `afconvert` 不可用或转码失败，清理任何残留的空/损坏 `.m4a` 并保留 `.wav` 兜底。
pub fn transcode_wav_to_m4a_or_fallback(
    tmp_wav: &Path,
    target_m4a: &Path,
    fallback_wav: &Path,
    rel_m4a: &str,
    rel_wav: &str,
) -> Result<(PathBuf, String), String> {
    let afconvert_path = Path::new("/usr/bin/afconvert");
    if afconvert_path.exists() {
        match Command::new(afconvert_path)
            .args(["-f", "m4af", "-d", "aac", "-b", "64000"])
            .arg(tmp_wav)
            .arg(target_m4a)
            .output()
        {
            Ok(out) => {
                let valid_output = out.status.success()
                    && target_m4a
                        .metadata()
                        .map(|m| m.is_file() && m.len() > 0)
                        .unwrap_or(false);
                if valid_output {
                    let _ = fs::remove_file(tmp_wav);
                    return Ok((target_m4a.to_path_buf(), rel_m4a.to_string()));
                }
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                eprintln!(
                    "[mote-audio] afconvert 转码失败 (status={:?}, stderr={})，将清理残留并回退 WAV",
                    out.status.code(),
                    stderr
                );
                let _ = fs::remove_file(target_m4a);
            }
            Err(err) => {
                eprintln!("[mote-audio] 启动 afconvert 失败: {}，将回退 WAV", err);
                let _ = fs::remove_file(target_m4a);
            }
        }
    }

    // 兜底保留 WAV 文件，绝不丢失录音
    fs::rename(tmp_wav, fallback_wav)
        .or_else(|_| fs::copy(tmp_wav, fallback_wav).map(|_| ()))
        .map_err(|e| format!("保存兜底 WAV 录音文件失败: {}", e))?;
    let _ = fs::remove_file(tmp_wav);
    Ok((fallback_wav.to_path_buf(), rel_wav.to_string()))
}

/// 调用 macOS 系统自带 `/usr/bin/afconvert` 将 `.m4a` 等压缩音频解码为 16kHz 16-bit PCM WAV，
/// 完整保留原始声道布局（双声道立体声左 `[我]` / 右 `[对方]`），供多档位离线或云端重新转写。
pub fn decode_audio_to_16k_wav(src: &Path, dst_wav: &Path) -> Result<(), String> {
    if !src.exists() {
        return Err(format!("音频文件不存在: {}", src.display()));
    }
    let afconvert_path = Path::new("/usr/bin/afconvert");
    if !afconvert_path.exists() {
        return Err("当前系统缺少 /usr/bin/afconvert，无法解码压缩音频文件".to_string());
    }
    if let Some(parent) = dst_wav.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建临时解码目录失败: {}", e))?;
    }

    let output = Command::new(afconvert_path)
        .args(["-f", "WAVE", "-d", "LEI16@16000"])
        .arg(src)
        .arg(dst_wav)
        .output()
        .map_err(|e| format!("执行 afconvert 解码失败: {}", e))?;

    if !output.status.success() {
        let _ = fs::remove_file(dst_wav);
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("afconvert 音频解码失败（退出码 {:?}）", output.status.code())
        } else {
            format!("afconvert 音频解码失败: {}", stderr)
        });
    }

    let ok_size = dst_wav
        .metadata()
        .map(|m| m.is_file() && m.len() > 44)
        .unwrap_or(false);
    if !ok_size {
        let _ = fs::remove_file(dst_wav);
        return Err("afconvert 解码输出的临时 WAV 文件为空或无效".to_string());
    }
    Ok(())
}

// ============================================================================
// 双轨对齐混写与 RMS 电平辅助
// ============================================================================

fn compute_normalized_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum_sq / (samples.len() as f64)).sqrt() as f32;
    (rms.sqrt() * 2.2).clamp(0.0, 1.0)
}

fn drain_aligned_stereo_frames(
    mic_q: &mut VecDeque<f32>,
    sys_q: &mut VecDeque<f32>,
    capture_mic: bool,
    capture_system: bool,
    flush_all: bool,
    out: &mut Vec<(f32, f32)>,
) {
    out.clear();
    match (capture_mic, capture_system) {
        (true, true) => {
            let paired = mic_q.len().min(sys_q.len());
            for _ in 0..paired {
                if let (Some(l), Some(r)) = (mic_q.pop_front(), sys_q.pop_front()) {
                    out.push((l, r));
                }
            }
            let max_skew = if flush_all { 0 } else { 1600 };
            if mic_q.len() > max_skew && sys_q.is_empty() {
                let to_drain = if flush_all {
                    mic_q.len()
                } else {
                    mic_q.len() - max_skew
                };
                for _ in 0..to_drain {
                    if let Some(l) = mic_q.pop_front() {
                        out.push((l, 0.0));
                    }
                }
            } else if sys_q.len() > max_skew && mic_q.is_empty() {
                let to_drain = if flush_all {
                    sys_q.len()
                } else {
                    sys_q.len() - max_skew
                };
                for _ in 0..to_drain {
                    if let Some(r) = sys_q.pop_front() {
                        out.push((0.0, r));
                    }
                }
            }
        }
        (true, false) => {
            while let Some(l) = mic_q.pop_front() {
                out.push((l, 0.0));
            }
            sys_q.clear();
        }
        (false, true) => {
            while let Some(r) = sys_q.pop_front() {
                out.push((0.0, r));
            }
            mic_q.clear();
        }
        (false, false) => {
            mic_q.clear();
            sys_q.clear();
        }
    }
}

/// 生成唯一录音 ID：rec-YYYYMMDD-HHMMSS-xxxx
pub fn generate_recording_id(now: DateTime<Local>) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = now.timestamp_subsec_nanos() as u64;
    let suffix = ((nanos ^ (seq.wrapping_mul(0x9E37))) & 0xFFFF) as u16;
    format!("rec-{}-{:04x}", now.format("%Y%m%d-%H%M%S"), suffix)
}

/// 格式化单条逐字稿为标准行：`[mm:ss] [我] 文本`（超过 1 小时用 `[hh:mm:ss]`）
pub fn format_segment_line(seg: &TranscriptSegment) -> String {
    let total_secs = seg.start_ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    let ts = if hours > 0 {
        format!("[{:02}:{:02}:{:02}]", hours, mins, secs)
    } else {
        format!("[{:02}:{:02}]", mins, secs)
    };
    let speaker = match seg.track {
        AudioTrack::Me => "[我]",
        AudioTrack::Other => "[对方]",
        AudioTrack::Mixed => "[语音]",
    };
    format!("{} {} {}", ts, speaker, seg.text.trim())
}

// ============================================================================
// 录制会话管理器（显式状态机，锁外申请权限，绝不阻塞主线程或 Vault 写锁）
// ============================================================================

pub struct StartRecordingParams {
    pub note_id: String,
    pub vault_root: PathBuf,
    pub capture_mic: bool,
    pub capture_system: bool,
    pub asr_language: String,
    pub model_ready: bool,
    pub asr_hook: Option<Arc<dyn AsrTranscriptionHook>>,
}

/// 可插拔的离线 VAD + ASR 回调钩子
pub trait AsrTranscriptionHook: Send + Sync {
    fn create_session(
        &self,
        language: String,
        on_segment: Box<dyn Fn(TranscriptSegment) + Send + Sync>,
    ) -> Result<Box<dyn AsrStreamSession>, String>;

    fn finalize_segments(&self, segments: Vec<TranscriptSegment>) -> (Vec<TranscriptSegment>, String);
}

pub trait AsrStreamSession: Send {
    fn feed_pcm(&mut self, track: AudioTrack, samples_16k: &[f32], chunk_end_ms: u64);
    fn finish(self: Box<Self>);
}

// ============================================================================
// 独立 VAD 线程 + 独立 ASR 推理线程（与 WAV 写盘彻底解耦，绝不反压录音丢帧）
// ============================================================================

struct VadInputChunk {
    track: AudioTrack,
    samples: Vec<f32>,
    chunk_end_ms: u64,
}

struct AsrJob {
    track: AudioTrack,
    start_ms: u64,
    end_ms: u64,
    samples: Vec<f32>,
}

pub struct LocalAsrHook {
    manager: Arc<LocalAsrManager>,
    preset: AsrPreset,
    config: GlobalConfig,
}

impl LocalAsrHook {
    pub fn new(manager: Arc<LocalAsrManager>, preset: AsrPreset, config: GlobalConfig) -> Self {
        Self {
            manager,
            preset,
            config,
        }
    }
}

fn calibrate_vad_timestamps(seg: &VadSegment, chunk_end_ms: u64) -> (u64, u64) {
    let dur_ms = ((seg.samples.len() as u64) * 1000) / (TARGET_SAMPLE_RATE as u64);
    let drift = seg.end_ms.abs_diff(chunk_end_ms);
    if drift <= 2500 {
        (seg.start_ms, seg.end_ms.max(seg.start_ms))
    } else {
        let end_ms = chunk_end_ms;
        let start_ms = end_ms.saturating_sub(dur_ms);
        (start_ms, end_ms)
    }
}

impl AsrTranscriptionHook for LocalAsrHook {
    fn create_session(
        &self,
        language: String,
        on_segment: Box<dyn Fn(TranscriptSegment) + Send + Sync>,
    ) -> Result<Box<dyn AsrStreamSession>, String> {
        let mut vad_me = self
            .manager
            .create_vad_stream()
            .unwrap_or_else(|_| SileroVadStream::energy_fallback(0.015, VadConfig::default()));
        let mut vad_other = self
            .manager
            .create_vad_stream()
            .unwrap_or_else(|_| SileroVadStream::energy_fallback(0.015, VadConfig::default()));

        let (vad_tx, vad_rx) = bounded::<VadInputChunk>(256);
        let (job_tx, job_rx) = bounded::<AsrJob>(64);

        let mgr = Arc::clone(&self.manager);
        let preset = self.preset;
        let cfg = self.config.clone();
        let asr_worker = thread::Builder::new()
            .name("mote-asr-infer".to_string())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    if job.samples.len() < 1600 {
                        continue;
                    }
                    match mgr.transcribe_pcm_16k_for_preset(&job.samples, &language, preset, &cfg) {
                        Ok(text) => {
                            let cleaned = text.trim().to_string();
                            if !cleaned.is_empty() {
                                on_segment(TranscriptSegment {
                                    start_ms: job.start_ms,
                                    end_ms: job.end_ms,
                                    track: job.track,
                                    text: cleaned,
                                });
                            }
                        }
                        Err(err) => {
                            eprintln!("[mote-asr] 单句转写失败 ({:?}): {}", preset, err);
                        }
                    }
                }
            })
            .map_err(|e| format!("启动 ASR 推理线程失败: {}", e))?;

        let vad_worker = thread::Builder::new()
            .name("mote-vad-worker".to_string())
            .spawn(move || {
                let mut last_me_end_ms = 0u64;
                let mut last_other_end_ms = 0u64;

                while let Ok(chunk) = vad_rx.recv() {
                    let segs = match chunk.track {
                        AudioTrack::Other => {
                            last_other_end_ms = chunk.chunk_end_ms;
                            vad_other
                                .push_samples(&chunk.samples)
                                .unwrap_or_default()
                        }
                        AudioTrack::Me | AudioTrack::Mixed => {
                            last_me_end_ms = chunk.chunk_end_ms;
                            vad_me.push_samples(&chunk.samples).unwrap_or_default()
                        }
                    };
                    for seg in segs {
                        let (start_ms, end_ms) = calibrate_vad_timestamps(&seg, chunk.chunk_end_ms);
                        let _ = job_tx.try_send(AsrJob {
                            track: chunk.track,
                            start_ms,
                            end_ms,
                            samples: seg.samples,
                        });
                    }
                }

                // 收尾 flush 双轨残余语句（带 5s 超时避免远端卡死无限挂起）
                if let Some(seg) = vad_me.flush() {
                    let (start_ms, end_ms) = calibrate_vad_timestamps(&seg, last_me_end_ms);
                    let _ = job_tx.send_timeout(
                        AsrJob {
                            track: AudioTrack::Me,
                            start_ms,
                            end_ms,
                            samples: seg.samples,
                        },
                        Duration::from_secs(5),
                    );
                }
                if let Some(seg) = vad_other.flush() {
                    let (start_ms, end_ms) = calibrate_vad_timestamps(&seg, last_other_end_ms);
                    let _ = job_tx.send_timeout(
                        AsrJob {
                            track: AudioTrack::Other,
                            start_ms,
                            end_ms,
                            samples: seg.samples,
                        },
                        Duration::from_secs(5),
                    );
                }
                drop(job_tx);
            })
            .map_err(|e| format!("启动 VAD 处理线程失败: {}", e))?;

        Ok(Box::new(DualTrackVadAsrSession {
            vad_tx: Some(vad_tx),
            vad_worker: Some(vad_worker),
            asr_worker: Some(asr_worker),
        }))
    }

    fn finalize_segments(
        &self,
        segments: Vec<TranscriptSegment>,
    ) -> (Vec<TranscriptSegment>, String) {
        let deduped = dedup_dual_track_segments(segments);
        let markdown = format_transcript_markdown(&deduped);
        (deduped, markdown)
    }
}

struct DualTrackVadAsrSession {
    vad_tx: Option<Sender<VadInputChunk>>,
    vad_worker: Option<JoinHandle<()>>,
    asr_worker: Option<JoinHandle<()>>,
}

impl AsrStreamSession for DualTrackVadAsrSession {
    fn feed_pcm(&mut self, track: AudioTrack, samples_16k: &[f32], chunk_end_ms: u64) {
        if samples_16k.is_empty() {
            return;
        }
        if let Some(tx) = self.vad_tx.as_ref() {
            // 非阻塞投递给独立 VAD 线程，绝不拖慢 WAV 实时写盘线程
            let _ = tx.try_send(VadInputChunk {
                track,
                samples: samples_16k.to_vec(),
                chunk_end_ms,
            });
        }
    }

    fn finish(mut self: Box<Self>) {
        drop(self.vad_tx.take());
        if let Some(h) = self.vad_worker.take() {
            let _ = h.join();
        }
        if let Some(h) = self.asr_worker.take() {
            let _ = h.join();
        }
    }
}

struct WorkerFinishOutput {
    total_frames: u64,
    segments: Vec<TranscriptSegment>,
    transcript_markdown: String,
    dropped_chunks: u64,
}

struct ActiveSession {
    recording_id: String,
    note_id: String,
    started_at: DateTime<Local>,
    capture_mic: bool,
    effective_capture_system: bool,
    model_ready: bool,
    status: Arc<Mutex<String>>,
    paused: Arc<AtomicBool>,
    recorded_frames: Arc<AtomicU64>,
    tmp_wav_path: PathBuf,
    target_m4a_path: PathBuf,
    fallback_wav_path: PathBuf,
    transcript_abs_path: PathBuf,
    audio_rel_m4a: String,
    audio_rel_wav: String,
    transcript_rel_path: String,
    native_handle: Option<NativeCaptureHandle>,
    sample_tx: Option<Sender<AudioChunk>>,
    worker_handle: Option<JoinHandle<Result<WorkerFinishOutput, String>>>,
}

impl ActiveSession {
    fn snapshot(&self) -> ActiveRecordingState {
        let status = self
            .status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "recording".to_string());
        let elapsed_secs = self.recorded_frames.load(Ordering::Relaxed) / (TARGET_SAMPLE_RATE as u64);
        ActiveRecordingState {
            recording_id: self.recording_id.clone(),
            note_id: self.note_id.clone(),
            status,
            started_at: self.started_at.to_rfc3339(),
            elapsed_secs,
            capture_mic: self.capture_mic,
            capture_system: self.effective_capture_system,
            model_ready: self.model_ready,
        }
    }

    fn stopping_snapshot(&self) -> ActiveRecordingState {
        let mut snap = self.snapshot();
        snap.status = "stopping".to_string();
        snap
    }
}

/// 显式录音状态机：彻底杜绝启动期间 30s 锁死与停止期间并发开新录音/误删笔记竞态
enum RecordingSlot {
    Idle,
    Starting {
        note_id: String,
    },
    Active(ActiveSession),
    Stopping {
        note_id: String,
        recording_id: String,
        snapshot: ActiveRecordingState,
    },
}

struct StartRollbackGuard<'a> {
    slot: &'a Mutex<RecordingSlot>,
    cleanup_paths: Vec<PathBuf>,
    armed: bool,
}

impl<'a> StartRollbackGuard<'a> {
    fn new(slot: &'a Mutex<RecordingSlot>) -> Self {
        Self {
            slot,
            cleanup_paths: Vec::new(),
            armed: true,
        }
    }

    fn track_file(&mut self, path: PathBuf) {
        self.cleanup_paths.push(path);
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StartRollbackGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        for p in &self.cleanup_paths {
            let _ = fs::remove_file(p);
        }
        if let Ok(mut guard) = self.slot.lock() {
            if matches!(*guard, RecordingSlot::Starting { .. }) {
                *guard = RecordingSlot::Idle;
            }
        }
    }
}

struct StopResetGuard<'a> {
    slot: &'a Mutex<RecordingSlot>,
}

impl Drop for StopResetGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slot.lock() {
            if matches!(*guard, RecordingSlot::Stopping { .. }) {
                *guard = RecordingSlot::Idle;
            }
        }
    }
}

pub struct RecordingManager {
    slot: Mutex<RecordingSlot>,
}

impl Default for RecordingManager {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingManager {
    pub fn new() -> Self {
        Self {
            slot: Mutex::new(RecordingSlot::Idle),
        }
    }

    pub fn active_state(&self) -> Result<Option<ActiveRecordingState>, String> {
        let guard = self
            .slot
            .lock()
            .map_err(|_| "录音管理器状态锁异常".to_string())?;
        Ok(match &*guard {
            RecordingSlot::Idle | RecordingSlot::Starting { .. } => None,
            RecordingSlot::Active(sess) => Some(sess.snapshot()),
            RecordingSlot::Stopping { snapshot, .. } => Some(snapshot.clone()),
        })
    }

    /// 是否有任何处于 Starting / Active / Stopping 的录音会话
    pub fn is_busy(&self) -> bool {
        self.slot
            .lock()
            .map(|g| !matches!(*g, RecordingSlot::Idle))
            .unwrap_or(false)
    }

    /// 指定笔记是否正处于启动中、录制中或停止落盘中（阻止误删）
    pub fn is_note_busy(&self, note_id: &str) -> Result<bool, String> {
        let guard = self
            .slot
            .lock()
            .map_err(|_| "录音管理器状态锁异常".to_string())?;
        Ok(match &*guard {
            RecordingSlot::Idle => false,
            RecordingSlot::Starting { note_id: nid } => nid == note_id,
            RecordingSlot::Active(sess) => sess.note_id == note_id,
            RecordingSlot::Stopping { note_id: nid, .. } => nid == note_id,
        })
    }

    /// 指定录音 ID 是否正处于录制中或停止落盘中（阻止删除或重转）
    pub fn is_recording_busy(&self, recording_id: &str) -> Result<bool, String> {
        let guard = self
            .slot
            .lock()
            .map_err(|_| "录音管理器状态锁异常".to_string())?;
        Ok(match &*guard {
            RecordingSlot::Idle | RecordingSlot::Starting { .. } => false,
            RecordingSlot::Active(sess) => sess.recording_id == recording_id,
            RecordingSlot::Stopping {
                recording_id: rid, ..
            } => rid == recording_id,
        })
    }

    pub fn start(
        &self,
        app: AppHandle,
        params: StartRecordingParams,
    ) -> Result<ActiveRecordingState, String> {
        validate_note_id(&params.note_id).map_err(|e| format!("无效的笔记 ID: {}", e))?;
        if !params.capture_mic && !params.capture_system {
            return Err("至少需要开启麦克风或系统音频中的一项".to_string());
        }

        // 1. 锁外申请麦克风权限（可能弹出 macOS 系统对话框并阻塞最长 30 秒，绝不阻塞状态锁与主线程！）
        preflight_mic_permission(params.capture_mic)?;

        // 2. 短锁占位 Starting，阻止并发重复启动
        {
            let mut guard = self
                .slot
                .lock()
                .map_err(|_| "录音管理器状态锁异常".to_string())?;
            match &*guard {
                RecordingSlot::Idle => {
                    *guard = RecordingSlot::Starting {
                        note_id: params.note_id.clone(),
                    };
                }
                RecordingSlot::Starting { note_id } => {
                    return Err(format!(
                        "卡片 {} 正在初始化录音，请稍候",
                        note_id
                    ));
                }
                RecordingSlot::Active(existing) => {
                    return Err(format!(
                        "当前已有正在进行的录音会话（卡片 {}），请先停止后再开始新录制",
                        existing.note_id
                    ));
                }
                RecordingSlot::Stopping { note_id, .. } => {
                    return Err(format!(
                        "上一条录音（卡片 {}）正在转码保存，请稍候完成后再开始新录制",
                        note_id
                    ));
                }
            }
        }

        let mut rollback = StartRollbackGuard::new(&self.slot);

        let started_at = Local::now();
        let recording_id = generate_recording_id(started_at);

        let rec_dir = params
            .vault_root
            .join(".mote")
            .join("recordings")
            .join(&params.note_id);
        fs::create_dir_all(&rec_dir).map_err(|e| format!("创建录音存储目录失败: {}", e))?;

        let tmp_wav_path = rec_dir.join(format!("{}.tmp.wav", recording_id));
        let target_m4a_path = rec_dir.join(format!("{}.m4a", recording_id));
        let fallback_wav_path = rec_dir.join(format!("{}.wav", recording_id));
        let transcript_abs_path = rec_dir.join(format!("{}.transcript.md", recording_id));

        let audio_rel_m4a = format!(".mote/recordings/{}/{}.m4a", params.note_id, recording_id);
        let audio_rel_wav = format!(".mote/recordings/{}/{}.wav", params.note_id, recording_id);
        let transcript_rel_path = format!(
            ".mote/recordings/{}/{}.transcript.md",
            params.note_id, recording_id
        );

        fs::write(&transcript_abs_path, "")
            .map_err(|e| format!("初始化逐字稿文件失败: {}", e))?;
        rollback.track_file(transcript_abs_path.clone());

        let wav_writer = StereoWavWriter::create(&tmp_wav_path)?;
        rollback.track_file(tmp_wav_path.clone());

        let (tx, rx) = bounded::<AudioChunk>(512);
        let paused = Arc::new(AtomicBool::new(false));
        let recorded_frames = Arc::new(AtomicU64::new(0));
        let dropped_chunks = Arc::new(AtomicU64::new(0));
        let status = Arc::new(Mutex::new("recording".to_string()));

        // 3. 锁外启动原生双轨采集
        let (native_handle, effective_capture_system, degraded_hint) = start_native_capture(
            params.capture_mic,
            params.capture_system,
            tx.clone(),
            Arc::clone(&paused),
            Arc::clone(&dropped_chunks),
        )?;

        if let Some(hint) = degraded_hint {
            let _ = app.emit(
                "recording-error",
                RecordingErrorEvent {
                    recording_id: recording_id.clone(),
                    note_id: params.note_id.clone(),
                    message: hint,
                },
            );
        }

        let worker_app = app.clone();
        let worker_rec_id = recording_id.clone();
        let worker_note_id = params.note_id.clone();
        let worker_frames = Arc::clone(&recorded_frames);
        let worker_dropped = Arc::clone(&dropped_chunks);
        let worker_transcript_path = transcript_abs_path.clone();
        let worker_capture_mic = params.capture_mic;
        let worker_capture_sys = effective_capture_system;
        let worker_asr_hook = params.asr_hook;
        let worker_language = params.asr_language;

        let worker_handle = thread::Builder::new()
            .name("mote-audio-worker".to_string())
            .spawn(move || {
                run_audio_worker(
                    worker_app,
                    worker_rec_id,
                    worker_note_id,
                    rx,
                    wav_writer,
                    worker_transcript_path,
                    worker_capture_mic,
                    worker_capture_sys,
                    worker_frames,
                    worker_dropped,
                    worker_asr_hook,
                    worker_language,
                )
            })
            .map_err(|e| format!("启动音频后台处理线程失败: {}", e))?;

        let session = ActiveSession {
            recording_id,
            note_id: params.note_id,
            started_at,
            capture_mic: params.capture_mic,
            effective_capture_system,
            model_ready: params.model_ready,
            status,
            paused,
            recorded_frames,
            tmp_wav_path,
            target_m4a_path,
            fallback_wav_path,
            transcript_abs_path,
            audio_rel_m4a,
            audio_rel_wav,
            transcript_rel_path,
            native_handle: Some(native_handle),
            sample_tx: Some(tx),
            worker_handle: Some(worker_handle),
        };

        let snapshot = session.snapshot();

        // 4. 短锁转入 Active 并解除回滚守卫
        {
            let mut guard = self
                .slot
                .lock()
                .map_err(|_| "录音管理器状态锁异常".to_string())?;
            *guard = RecordingSlot::Active(session);
        }
        rollback.disarm();
        Ok(snapshot)
    }

    pub fn pause(&self) -> Result<ActiveRecordingState, String> {
        let guard = self
            .slot
            .lock()
            .map_err(|_| "录音管理器状态锁异常".to_string())?;
        let RecordingSlot::Active(session) = &*guard else {
            return Err("当前没有正在进行的录音".to_string());
        };
        session.paused.store(true, Ordering::SeqCst);
        if let Ok(mut st) = session.status.lock() {
            *st = "paused".to_string();
        }
        Ok(session.snapshot())
    }

    pub fn resume(&self) -> Result<ActiveRecordingState, String> {
        let guard = self
            .slot
            .lock()
            .map_err(|_| "录音管理器状态锁异常".to_string())?;
        let RecordingSlot::Active(session) = &*guard else {
            return Err("当前没有正在进行的录音".to_string());
        };
        session.paused.store(false, Ordering::SeqCst);
        if let Ok(mut st) = session.status.lock() {
            *st = "recording".to_string();
        }
        Ok(session.snapshot())
    }

    /// 停止录制、flush 尾句转写、转码 `.m4a` 并返回最终 `RecordingMeta` 与全部转写片段；
    /// 停止收敛期间保持 `RecordingSlot::Stopping`，防止并发开新录音或误删卡片。
    pub fn stop(&self) -> Result<(String, RecordingMeta, Vec<TranscriptSegment>), String> {
        let mut session = {
            let mut guard = self
                .slot
                .lock()
                .map_err(|_| "录音管理器状态锁异常".to_string())?;
            match std::mem::replace(&mut *guard, RecordingSlot::Idle) {
                RecordingSlot::Active(sess) => {
                    let stopping_snap = sess.stopping_snapshot();
                    if let Ok(mut st) = sess.status.lock() {
                        *st = "stopping".to_string();
                    }
                    *guard = RecordingSlot::Stopping {
                        note_id: sess.note_id.clone(),
                        recording_id: sess.recording_id.clone(),
                        snapshot: stopping_snap,
                    };
                    sess
                }
                other => {
                    *guard = other;
                    return Err(match &*guard {
                        RecordingSlot::Stopping { .. } => "当前录音正在停止保存中，请稍候".to_string(),
                        RecordingSlot::Starting { .. } => "当前录音正在启动初始化，请稍候".to_string(),
                        _ => "当前没有正在进行的录音".to_string(),
                    });
                }
            }
        };

        // 无论后续收敛成功或出错，离开本函数时保证状态从 Stopping 恢复回 Idle
        let _reset_guard = StopResetGuard { slot: &self.slot };

        // 1. 先停原生采集（关闭 Swift 回调门控并排空在途回调，杜绝 UAF）
        drop(session.native_handle.take());
        // 2. 再关闭 channel，通知消费线程收尾并 flush VAD
        drop(session.sample_tx.take());

        // 3. 等待消费线程与尾句 ASR 收敛完成
        let worker_out = if let Some(handle) = session.worker_handle.take() {
            handle
                .join()
                .map_err(|_| "音频处理线程异常退出".to_string())??
        } else {
            WorkerFinishOutput {
                total_frames: 0,
                segments: Vec::new(),
                transcript_markdown: String::new(),
                dropped_chunks: 0,
            }
        };

        if worker_out.dropped_chunks > 0 {
            eprintln!(
                "[mote-audio] 录音 {} 期间发生 {} 次音频队列丢块",
                session.recording_id, worker_out.dropped_chunks
            );
        }

        // 4. 覆写排序去重后的最终逐字稿文件
        fs::write(&session.transcript_abs_path, &worker_out.transcript_markdown)
            .map_err(|e| format!("写入最终逐字稿失败: {}", e))?;

        // 5. 将临时 WAV 转码为 64kbps 立体声 .m4a（失败则清理残留并保留 .wav 兜底）
        let (_final_audio_abs, audio_rel_path) = transcode_wav_to_m4a_or_fallback(
            &session.tmp_wav_path,
            &session.target_m4a_path,
            &session.fallback_wav_path,
            &session.audio_rel_m4a,
            &session.audio_rel_wav,
        )?;

        let duration_secs =
            ((worker_out.total_frames as f64) / (TARGET_SAMPLE_RATE as f64)).round() as u64;

        let meta = RecordingMeta {
            id: session.recording_id,
            created_at: session.started_at,
            duration_secs,
            audio_rel_path,
            transcript_rel_path: session.transcript_rel_path,
            dual_track: session.capture_mic && session.effective_capture_system,
            template_id: None,
        };

        Ok((session.note_id, meta, worker_out.segments))
    }

    /// 供应用退出时调用：若存在活跃录音则执行完整停止与落盘，避免会议录音变孤儿文件丢失
    pub fn stop_if_active(
        &self,
    ) -> Option<Result<(String, RecordingMeta, Vec<TranscriptSegment>), String>> {
        let has_active = self
            .slot
            .lock()
            .map(|g| matches!(*g, RecordingSlot::Active(_)))
            .unwrap_or(false);
        if !has_active {
            return None;
        }
        Some(self.stop())
    }
}

#[allow(clippy::too_many_arguments)]
fn run_audio_worker(
    app: AppHandle,
    recording_id: String,
    note_id: String,
    rx: Receiver<AudioChunk>,
    mut wav_writer: StereoWavWriter,
    transcript_abs_path: PathBuf,
    capture_mic: bool,
    capture_system: bool,
    recorded_frames: Arc<AtomicU64>,
    dropped_chunks: Arc<AtomicU64>,
    asr_hook: Option<Arc<dyn AsrTranscriptionHook>>,
    asr_language: String,
) -> Result<WorkerFinishOutput, String> {
    let collected_segments: Arc<Mutex<Vec<TranscriptSegment>>> = Arc::new(Mutex::new(Vec::new()));

    // 长持逐字稿 BufWriter，避免每产出一条字幕重复 open/close 文件句柄
    let transcript_writer: Arc<Mutex<Option<BufWriter<File>>>> = Arc::new(Mutex::new(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&transcript_abs_path)
            .ok()
            .map(BufWriter::new),
    ));

    // 初始化实时转写会话（独立 VAD + ASR 线程，绝不阻塞本 WAV 写盘线程）
    let mut asr_session: Option<Box<dyn AsrStreamSession>> = if let Some(hook) = asr_hook.as_ref() {
        let segs_ref = Arc::clone(&collected_segments);
        let writer_ref = Arc::clone(&transcript_writer);
        let app_ev = app.clone();
        let rec_id_ev = recording_id.clone();
        let note_id_ev = note_id.clone();
        let t_path = transcript_abs_path.clone();

        match hook.create_session(
            asr_language,
            Box::new(move |seg: TranscriptSegment| {
                let line = format_segment_line(&seg);
                if let Ok(mut guard) = writer_ref.lock() {
                    if guard.is_none() {
                        *guard = OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&t_path)
                            .ok()
                            .map(BufWriter::new);
                    }
                    if let Some(w) = guard.as_mut() {
                        if writeln!(w, "{}", line).is_ok() {
                            let _ = w.flush();
                        }
                    }
                }
                if let Ok(mut list) = segs_ref.lock() {
                    list.push(seg.clone());
                }
                let _ = app_ev.emit(
                    "recording-segment",
                    RecordingSegmentEvent {
                        recording_id: rec_id_ev.clone(),
                        note_id: note_id_ev.clone(),
                        segment: seg,
                    },
                );
            }),
        ) {
            Ok(sess) => Some(sess),
            Err(err) => {
                let _ = app.emit(
                    "recording-error",
                    RecordingErrorEvent {
                        recording_id: recording_id.clone(),
                        note_id: note_id.clone(),
                        message: format!("离线转写初始化提示（录音仍正常进行）: {}", err),
                    },
                );
                None
            }
        }
    } else {
        None
    };

    let mut mic_q: VecDeque<f32> = VecDeque::with_capacity(8192);
    let mut sys_q: VecDeque<f32> = VecDeque::with_capacity(8192);
    let mut stereo_scratch: Vec<(f32, f32)> = Vec::with_capacity(4096);

    let mut latest_mic_level: f32 = 0.0;
    let mut latest_sys_level: f32 = 0.0;
    let mut last_level_emit = Instant::now();
    let mut total_written_frames: u64 = 0;
    let mut write_failed = false;

    loop {
        match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(chunk) => {
                let rms = compute_normalized_rms(&chunk.samples);
                match chunk.track {
                    AudioTrack::Me | AudioTrack::Mixed => {
                        latest_mic_level = latest_mic_level * 0.35 + rms * 0.65;
                        mic_q.extend(&chunk.samples);
                    }
                    AudioTrack::Other => {
                        latest_sys_level = latest_sys_level * 0.35 + rms * 0.65;
                        sys_q.extend(&chunk.samples);
                    }
                }

                drain_aligned_stereo_frames(
                    &mut mic_q,
                    &mut sys_q,
                    capture_mic,
                    capture_system,
                    false,
                    &mut stereo_scratch,
                );
                if !stereo_scratch.is_empty() {
                    if let Err(err) = wav_writer.write_stereo_frames(&stereo_scratch) {
                        // 写盘失败（如磁盘已满）时仅上报一次告警并立即中断录制循环，杜绝 50Hz 事件风暴
                        write_failed = true;
                        let _ = app.emit(
                            "recording-error",
                            RecordingErrorEvent {
                                recording_id: recording_id.clone(),
                                note_id: note_id.clone(),
                                message: format!("录音写盘失败，已自动停止写入：{}", err),
                            },
                        );
                        break;
                    } else {
                        total_written_frames += stereo_scratch.len() as u64;
                        recorded_frames.store(total_written_frames, Ordering::Relaxed);
                    }
                }

                // 非阻塞推入独立 VAD 线程
                if let Some(sess) = asr_session.as_mut() {
                    let approx_end_ms =
                        (total_written_frames * 1000) / (TARGET_SAMPLE_RATE as u64);
                    sess.feed_pcm(chunk.track, &chunk.samples, approx_end_ms);
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                latest_mic_level *= 0.6;
                latest_sys_level *= 0.6;
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                break;
            }
        }

        if last_level_emit.elapsed() >= Duration::from_millis(100) {
            let elapsed_secs = total_written_frames / (TARGET_SAMPLE_RATE as u64);
            let _ = app.emit(
                "recording-level",
                RecordingLevelEvent {
                    recording_id: recording_id.clone(),
                    note_id: note_id.clone(),
                    mic_level: latest_mic_level,
                    system_level: latest_sys_level,
                    elapsed_secs,
                },
            );
            last_level_emit = Instant::now();
        }
    }

    // 仅在写盘未出错时继续排空残余帧
    if !write_failed {
        drain_aligned_stereo_frames(
            &mut mic_q,
            &mut sys_q,
            capture_mic,
            capture_system,
            true,
            &mut stereo_scratch,
        );
        if !stereo_scratch.is_empty() {
            let _ = wav_writer.write_stereo_frames(&stereo_scratch);
        }
    }
    let final_frames = wav_writer.finalize().unwrap_or(total_written_frames);
    recorded_frames.store(final_frames, Ordering::Relaxed);

    // Flush 尾句并等待后台 VAD/ASR 收敛
    if let Some(sess) = asr_session.take() {
        sess.finish();
    }

    // 关闭逐字稿追加句柄
    if let Ok(mut guard) = transcript_writer.lock() {
        if let Some(mut w) = guard.take() {
            let _ = w.flush();
        }
    }

    let raw_segments = collected_segments
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let (final_segments, transcript_markdown) = if let Some(hook) = asr_hook {
        hook.finalize_segments(raw_segments)
    } else {
        let mut sorted = raw_segments;
        sorted.sort_by_key(|s| s.start_ms);
        let md = sorted
            .iter()
            .map(format_segment_line)
            .collect::<Vec<_>>()
            .join("\n");
        (sorted, md)
    };

    Ok(WorkerFinishOutput {
        total_frames: final_frames,
        segments: final_segments,
        transcript_markdown,
        dropped_chunks: dropped_chunks.load(Ordering::Relaxed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_wav_writer_produces_valid_16k_stereo_header() {
        let dir = std::env::temp_dir().join(format!(
            "mote_wav_test_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let wav_path = dir.join("test.wav");

        let mut writer = StereoWavWriter::create(&wav_path).unwrap();
        let frames: Vec<(f32, f32)> = (0..1600)
            .map(|i| {
                let t = i as f32 / 16000.0;
                ((t * 440.0 * std::f32::consts::TAU).sin() * 0.5, -0.25)
            })
            .collect();
        writer.write_stereo_frames(&frames).unwrap();
        // 连续写入第二次验证 scratch 复用与累积帧数正确
        writer.write_stereo_frames(&frames).unwrap();
        let written = writer.finalize().unwrap();
        assert_eq!(written, 3200);

        let bytes = fs::read(&wav_path).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(bytes.len(), 44 + 3200 * 4);
        let data_size = u32::from_le_bytes(bytes[40..44].try_into().unwrap());
        assert_eq!(data_size, 3200 * 4);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_permissions_does_not_crash_on_macos() {
        let status = check_audio_permissions();
        assert!(!status.mic_status.is_empty());
        #[cfg(target_os = "macos")]
        {
            assert!(!status.macos_version.is_empty());
        }
    }

    #[test]
    fn drain_aligned_stereo_frames_bounds_skew() {
        let mut mic_q: VecDeque<f32> = (0..3000).map(|_| 0.1).collect();
        let mut sys_q: VecDeque<f32> = VecDeque::new();
        let mut out = Vec::new();

        drain_aligned_stereo_frames(&mut mic_q, &mut sys_q, true, true, false, &mut out);
        assert_eq!(out.len(), 1400);
        assert_eq!(mic_q.len(), 1600);

        drain_aligned_stereo_frames(&mut mic_q, &mut sys_q, true, true, true, &mut out);
        assert_eq!(out.len(), 1600);
        assert!(mic_q.is_empty());
    }

    #[test]
    fn recording_state_machine_protects_starting_and_stopping_states() {
        let mgr = RecordingManager::new();
        assert!(!mgr.is_busy());
        assert!(!mgr.is_note_busy("n-1").unwrap());
        assert!(mgr.active_state().unwrap().is_none());
        assert!(mgr.stop().is_err());

        // 模拟 Starting 状态：阻止删除该笔记、标记 busy
        {
            let mut guard = mgr.slot.lock().unwrap();
            *guard = RecordingSlot::Starting {
                note_id: "n-1".to_string(),
            };
        }
        assert!(mgr.is_busy());
        assert!(mgr.is_note_busy("n-1").unwrap());
        assert!(!mgr.is_note_busy("n-2").unwrap());
        assert!(mgr.stop().is_err());

        // 模拟 Stopping 状态：active_state 暴露 "stopping"，且阻止删笔记/删录音/再次 stop
        {
            let mut guard = mgr.slot.lock().unwrap();
            *guard = RecordingSlot::Stopping {
                note_id: "n-1".to_string(),
                recording_id: "rec-001".to_string(),
                snapshot: ActiveRecordingState {
                    recording_id: "rec-001".to_string(),
                    note_id: "n-1".to_string(),
                    status: "stopping".to_string(),
                    started_at: Local::now().to_rfc3339(),
                    elapsed_secs: 12,
                    capture_mic: true,
                    capture_system: false,
                    model_ready: true,
                },
            };
        }
        assert!(mgr.is_busy());
        assert!(mgr.is_note_busy("n-1").unwrap());
        assert!(mgr.is_recording_busy("rec-001").unwrap());
        assert_eq!(mgr.active_state().unwrap().unwrap().status, "stopping");
        assert!(mgr.stop().is_err());

        // StopResetGuard 自动将 Stopping 恢复为 Idle
        {
            let _reset = StopResetGuard { slot: &mgr.slot };
        }
        assert!(!mgr.is_busy());
        assert!(mgr.active_state().unwrap().is_none());
    }

    #[test]
    fn afconvert_transcodes_stereo_wav_to_m4a_on_macos() {
        let dir = std::env::temp_dir().join(format!("mote_m4a_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let tmp_wav = dir.join("rec.tmp.wav");
        let target_m4a = dir.join("rec.m4a");
        let fallback_wav = dir.join("rec.wav");

        let mut writer = StereoWavWriter::create(&tmp_wav).unwrap();
        let frames: Vec<(f32, f32)> = (0..8000)
            .map(|i| {
                let t = i as f32 / 16000.0;
                (
                    (t * 440.0 * std::f32::consts::TAU).sin() * 0.3,
                    (t * 660.0 * std::f32::consts::TAU).sin() * 0.3,
                )
            })
            .collect();
        writer.write_stereo_frames(&frames).unwrap();
        writer.finalize().unwrap();

        let (final_path, rel) = transcode_wav_to_m4a_or_fallback(
            &tmp_wav,
            &target_m4a,
            &fallback_wav,
            ".mote/recordings/n1/rec.m4a",
            ".mote/recordings/n1/rec.wav",
        )
        .unwrap();

        assert!(final_path.exists());
        assert!(fs::metadata(&final_path).unwrap().len() > 0);
        assert!(!tmp_wav.exists());
        #[cfg(target_os = "macos")]
        {
            if Path::new("/usr/bin/afconvert").exists() {
                assert_eq!(rel, ".mote/recordings/n1/rec.m4a");
                assert_eq!(final_path, target_m4a);

                let decoded_wav = dir.join("decoded.wav");
                decode_audio_to_16k_wav(&target_m4a, &decoded_wav).unwrap();
                let decoded_bytes = fs::read(&decoded_wav).unwrap();
                assert_eq!(&decoded_bytes[0..4], b"RIFF");
                assert_eq!(&decoded_bytes[8..12], b"WAVE");
                let mut pos = 12usize;
                let mut found_fmt = false;
                while pos + 8 <= decoded_bytes.len() {
                    let chunk_id = &decoded_bytes[pos..pos + 4];
                    let chunk_size = u32::from_le_bytes(
                        decoded_bytes[pos + 4..pos + 8].try_into().unwrap(),
                    ) as usize;
                    if chunk_id == b"fmt " && pos + 8 + 16 <= decoded_bytes.len() {
                        let channels = u16::from_le_bytes(
                            decoded_bytes[pos + 10..pos + 12].try_into().unwrap(),
                        );
                        let sample_rate = u32::from_le_bytes(
                            decoded_bytes[pos + 12..pos + 16].try_into().unwrap(),
                        );
                        assert_eq!(channels, 2);
                        assert_eq!(sample_rate, TARGET_SAMPLE_RATE);
                        found_fmt = true;
                        break;
                    }
                    pos += 8 + chunk_size + (chunk_size % 2);
                }
                assert!(found_fmt, "decoded WAV must contain a valid fmt chunk");
            }
        }
        let _ = rel;
        let _ = fs::remove_dir_all(&dir);
    }
}
