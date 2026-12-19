use std::collections::{HashSet, VecDeque};
use std::env;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(feature = "local-onnx")]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rustfft::{num_complex::Complex, Fft, FftPlanner};
use serde::{Deserialize, Serialize};

use crate::config::{models_cache_dir, AsrPreset, GlobalConfig};
use crate::error::{MoteError, Result};
use crate::local_embed::{ModelFileSpec, DEFAULT_HF_ENDPOINT, DEFAULT_IDLE_UNLOAD_TIMEOUT};
use crate::model::{AudioTrack, TranscriptSegment};

pub const ASR_SAMPLE_RATE: usize = 16_000;
pub const VAD_WINDOW_SAMPLES: usize = 512;
pub const VAD_CONTEXT_SAMPLES: usize = 64;
/// 协作取消转写时的标准错误标记（前后端据此区分「用户主动取消」与真实错误）
pub const TRANSCRIBE_CANCELLED_MARKER: &str = "TRANSCRIBE_CANCELLED";

/// 离线/重转 WAV 文件过程中的实时进度快照（用于驱动前端进度条与流式逐字稿预览）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscribeProgressUpdate {
    /// 已处理音频位置（毫秒）
    pub processed_ms: u64,
    /// 音频总时长（毫秒）
    pub total_ms: u64,
    /// 进度百分比（0..=100）
    pub percent: u8,
    /// 本次增量新识别出的逐字稿片段（心跳更新时为空）
    pub new_segments: Vec<TranscriptSegment>,
    /// 截至目前已识别出的累计片段总数
    pub total_segments: usize,
}
const FBANK_NUM_BINS: usize = 80;
const FBANK_FRAME_LENGTH: usize = 400; // 25ms @ 16kHz
const FBANK_FRAME_SHIFT: usize = 160; // 10ms @ 16kHz
const FBANK_FFT_SIZE: usize = 512;
const FBANK_PREEMPHASIS: f32 = 0.97;
const FBANK_LOW_FREQ: f32 = 20.0;
const FBANK_HIGH_FREQ: f32 = 8000.0;
const LFR_DEFAULT_M: usize = 7;
const LFR_DEFAULT_N: usize = 6;

const SENSEVOICE_CACHE_SUBDIR: &str = "sensevoice-small-int8";
const FUNASR_NANO_CACHE_SUBDIR: &str = "funasr-nano-2512-int8";

const SILERO_VAD_REPO: &str = "onnx-community/silero-vad";
const SILERO_VAD_REMOTE_PATH: &str = "onnx/model.onnx";
const SILERO_VAD_LOCAL_NAME: &str = "silero_vad.onnx";

const SENSEVOICE_REPO: &str = "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17";
const SENSEVOICE_MODEL_REMOTE: &str = "model.int8.onnx";
const SENSEVOICE_MODEL_LOCAL: &str = "model.int8.onnx";
const SENSEVOICE_TOKENS_REMOTE: &str = "tokens.txt";
const SENSEVOICE_TOKENS_LOCAL: &str = "tokens.txt";

const FUNASR_NANO_REPO: &str = "csukuangfj/sherpa-onnx-funasr-nano-int8-2025-12-30";
const FUNASR_NANO_TOKENIZER_REMOTE: &str = "Qwen3-0.6B/tokenizer.json";
const FUNASR_NANO_TOKENIZER_LOCAL: &str = "tokenizer.json";
const FUNASR_NANO_EMBEDDING_REMOTE: &str = "embedding.int8.onnx";
const FUNASR_NANO_EMBEDDING_LOCAL: &str = "embedding.int8.onnx";
const FUNASR_NANO_ENCODER_REMOTE: &str = "encoder_adaptor.int8.onnx";
const FUNASR_NANO_ENCODER_LOCAL: &str = "encoder_adaptor.int8.onnx";
const FUNASR_NANO_LLM_REMOTE: &str = "llm.int8.onnx";
const FUNASR_NANO_LLM_LOCAL: &str = "llm.int8.onnx";

#[cfg(feature = "local-onnx")]
const FUNASR_NANO_SYSTEM_PROMPT: &str = "You are a helpful assistant.";
#[cfg(feature = "local-onnx")]
const FUNASR_NANO_MAX_NEW_TOKENS: usize = 256;

/// 进程级唯一 ONNX Runtime Environment（与 `fastembed` 共享，彻底避免
/// `only one environment is allowed per process` 冲突；关闭遥测与冗余日志以防污染 MCP stdio）
#[cfg(feature = "local-onnx")]
pub fn shared_ort_environment() -> Result<ort::environment::Environment> {
    static ORT_ENV: OnceLock<ort::environment::Environment> = OnceLock::new();
    if let Some(env) = ORT_ENV.get() {
        return Ok(env.clone());
    }
    let env = ort::init()
        .with_name("mote")
        .with_telemetry(false)
        .with_logger(Arc::new(|_level, _category, _id, _location, _msg| {}))
        .build()
        .map_err(|e| MoteError::Llm(format!("初始化 ONNX Runtime 环境失败: {}", e)))?;
    let _ = ORT_ENV.set(env.clone());
    Ok(ORT_ENV.get().cloned().unwrap_or(env))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrModelStatus {
    pub downloaded: bool,
    pub preset: AsrPreset,
    pub display_name: String,
    pub approx_size_mb: u32,
    pub local_size_bytes: Option<u64>,
    pub cache_dir: PathBuf,
    pub files: Vec<ModelFileSpec>,
    pub onnx_compiled: bool,
    pub loaded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrDownloadProgress {
    pub preset: AsrPreset,
    /// "downloading" | "completed" | "error"
    pub stage: String,
    pub file_name: String,
    pub file_index: usize,
    pub total_files: usize,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemHardwareSummary {
    pub arch: String,
    pub cpu_brand: String,
    pub physical_cores: u32,
    pub total_memory_gb: f64,
    pub available_memory_gb: f64,
    pub disk_free_gb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrHardwareCheck {
    /// "recommended" | "caution" | "blocked"
    pub level: String,
    pub can_download: bool,
    pub requires_confirmation: bool,
    pub headline: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrPresetInfo {
    pub preset: AsrPreset,
    pub display_name: String,
    pub badge: String,
    pub approx_size_mb: u32,
    pub description: String,
    pub downloaded: bool,
    pub local_size_bytes: Option<u64>,
    pub loaded: bool,
    pub cache_dir: PathBuf,
    pub files: Vec<ModelFileSpec>,
    pub hardware_check: AsrHardwareCheck,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrPresetsSnapshot {
    pub active_preset: AsrPreset,
    pub presets: Vec<AsrPresetInfo>,
    pub hardware: SystemHardwareSummary,
    pub remote_configured: bool,
    pub cache_dir: PathBuf,
    pub hf_endpoint: String,
    pub onnx_compiled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrSmokeTestResult {
    pub ok: bool,
    pub preset: AsrPreset,
    pub load_ms: u64,
    pub infer_ms: u64,
    pub rtf: f64,
    pub sample_text: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrConnectionTestResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub model: String,
    pub endpoint: String,
    pub message: String,
}

/// 采集当前设备的 CPU 架构、核心数、物理内存与模型目录可用磁盘空间（macOS 走原生 sysctl / statvfs / vm_stat）
pub fn detect_system_hardware(disk_check_path: &Path) -> SystemHardwareSummary {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64".to_string(),
        other => other.to_string(),
    };

    let (cpu_brand, physical_cores, total_memory_gb, available_memory_gb) =
        detect_cpu_and_memory();
    let disk_free_gb = detect_disk_free_gb(disk_check_path);

    SystemHardwareSummary {
        arch,
        cpu_brand,
        physical_cores,
        total_memory_gb: round_2(total_memory_gb),
        available_memory_gb: round_2(available_memory_gb),
        disk_free_gb: round_2(disk_free_gb),
    }
}

fn round_2(v: f64) -> f64 {
    if !v.is_finite() || v < 0.0 {
        0.0
    } else {
        (v * 100.0).round() / 100.0
    }
}

#[cfg(target_os = "macos")]
fn sysctl_string(name: &str) -> Option<String> {
    use std::ffi::CString;
    let c_name = CString::new(name).ok()?;
    let mut size: libc::size_t = 0;
    let ret = unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ret != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let ret2 = unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ret2 != 0 {
        return None;
    }
    while buf.last() == Some(&0) {
        buf.pop();
    }
    String::from_utf8(buf).ok().map(|s| s.trim().to_string())
}

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &str) -> Option<u64> {
    use std::ffi::CString;
    let c_name = CString::new(name).ok()?;
    let mut val: u64 = 0;
    let mut size: libc::size_t = std::mem::size_of::<u64>();
    let ret = unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            &mut val as *mut u64 as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ret == 0 {
        Some(val)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn sysctl_u32(name: &str) -> Option<u32> {
    use std::ffi::CString;
    let c_name = CString::new(name).ok()?;
    let mut val: u32 = 0;
    let mut size: libc::size_t = std::mem::size_of::<u32>();
    let ret = unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            &mut val as *mut u32 as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if ret == 0 {
        Some(val)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn detect_macos_available_memory_gb(total_gb: f64) -> f64 {
    let output = std::process::Command::new("/usr/bin/vm_stat").output();
    let Ok(out) = output else {
        return (total_gb * 0.5).max(0.0);
    };
    if !out.status.success() {
        return (total_gb * 0.5).max(0.0);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut page_size: u64 = sysctl_u64("hw.pagesize").unwrap_or(16384);
    let mut reclaimable_pages: u64 = 0;

    for line in text.lines() {
        if let Some(pos) = line.find("page size of ") {
            let rest = &line[pos + "page size of ".len()..];
            if let Some(num_str) = rest.split_whitespace().next() {
                if let Ok(ps) = num_str.parse::<u64>() {
                    if ps > 0 {
                        page_size = ps;
                    }
                }
            }
            continue;
        }
        let trimmed = line.trim();
        let is_avail_bucket = trimmed.starts_with("Pages free:")
            || trimmed.starts_with("Pages inactive:")
            || trimmed.starts_with("Pages speculative:")
            || trimmed.starts_with("Pages purgeable:");
        if is_avail_bucket {
            if let Some((_, rhs)) = trimmed.split_once(':') {
                let digits = rhs.trim().trim_end_matches('.');
                if let Ok(pages) = digits.parse::<u64>() {
                    reclaimable_pages = reclaimable_pages.saturating_add(pages);
                }
            }
        }
    }

    if reclaimable_pages == 0 {
        return (total_gb * 0.5).max(0.0);
    }
    let avail_bytes = (reclaimable_pages as f64) * (page_size as f64);
    (avail_bytes / (1024.0 * 1024.0 * 1024.0)).min(total_gb)
}

#[cfg(target_os = "macos")]
fn detect_cpu_and_memory() -> (String, u32, f64, f64) {
    let cpu_brand = sysctl_string("machdep.cpu.brand_string")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if std::env::consts::ARCH == "aarch64" {
                "Apple Silicon".to_string()
            } else {
                "macOS CPU".to_string()
            }
        });
    let physical_cores = sysctl_u32("hw.physicalcpu")
        .filter(|&c| c > 0)
        .unwrap_or_else(|| {
            thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(4)
        });
    let total_bytes = sysctl_u64("hw.memsize").unwrap_or(0);
    let total_gb = (total_bytes as f64) / (1024.0 * 1024.0 * 1024.0);
    let avail_gb = detect_macos_available_memory_gb(total_gb);
    (cpu_brand, physical_cores, total_gb, avail_gb)
}

#[cfg(not(target_os = "macos"))]
fn detect_cpu_and_memory() -> (String, u32, f64, f64) {
    let cores = thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(4);
    let mut total_gb = 16.0;
    let mut avail_gb = 8.0;
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<f64>().ok())
                {
                    total_gb = kb / (1024.0 * 1024.0);
                }
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<f64>().ok())
                {
                    avail_gb = kb / (1024.0 * 1024.0);
                }
            }
        }
    }
    (std::env::consts::ARCH.to_string(), cores, total_gb, avail_gb)
}

#[cfg(unix)]
fn detect_disk_free_gb(path: &Path) -> f64 {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let mut target = path.to_path_buf();
    while !target.exists() {
        if let Some(parent) = target.parent() {
            if parent == target {
                break;
            }
            target = parent.to_path_buf();
        } else {
            break;
        }
    }
    if !target.exists() {
        target = PathBuf::from("/");
    }

    let Ok(c_path) = CString::new(target.as_os_str().as_bytes()) else {
        return 0.0;
    };
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if ret != 0 {
        return 0.0;
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u128
    } else {
        stat.f_bsize as u128
    };
    let avail_bytes = (stat.f_bavail as u128).saturating_mul(block_size);
    (avail_bytes as f64) / (1024.0 * 1024.0 * 1024.0)
}

#[cfg(not(unix))]
fn detect_disk_free_gb(_path: &Path) -> f64 {
    100.0
}

/// 按目标 ASR 档位评估本机硬件是否推荐、谨慎或阻断下载
pub fn evaluate_hardware_for_preset(
    preset: AsrPreset,
    hw: &SystemHardwareSummary,
) -> AsrHardwareCheck {
    match preset {
        AsrPreset::FunAsrNano2512Int8 => {
            let mut block_reasons = Vec::new();
            if hw.disk_free_gb < 2.5 {
                block_reasons.push(format!(
                    "模型目录可用磁盘仅 {:.2} GB，下载与解压至少需要 2.50 GB",
                    hw.disk_free_gb
                ));
            }
            if hw.total_memory_gb < 8.0 {
                block_reasons.push(format!(
                    "系统物理内存为 {:.1} GB，低于高精度模型 8 GB 最低要求",
                    hw.total_memory_gb
                ));
            }
            if !block_reasons.is_empty() {
                return AsrHardwareCheck {
                    level: "blocked".to_string(),
                    can_download: false,
                    requires_confirmation: false,
                    headline: "当前设备配置不足，无法下载本地高精度模型".to_string(),
                    reasons: block_reasons,
                };
            }

            if hw.arch == "arm64" && hw.total_memory_gb >= 15.5 && hw.disk_free_gb >= 2.5 {
                let mut reasons = vec![
                    format!(
                        "{}（{} 核 arm64）支持高速本地推理",
                        hw.cpu_brand, hw.physical_cores
                    ),
                    format!(
                        "总内存 {:.0} GB（当前可用约 {:.1} GB），模型目录剩余 {:.1} GB",
                        hw.total_memory_gb, hw.available_memory_gb, hw.disk_free_gb
                    ),
                ];
                if hw.available_memory_gb > 0.0 && hw.available_memory_gb < 2.5 {
                    reasons.push(
                        "当前系统剩余可用内存偏紧，推理时建议关闭部分占内存应用以获更稳速度"
                            .to_string(),
                    );
                }
                return AsrHardwareCheck {
                    level: "recommended".to_string(),
                    can_download: true,
                    requires_confirmation: false,
                    headline: "推荐运行：芯片与内存均满足本地高精度模型要求".to_string(),
                    reasons,
                };
            }

            let mut caution_reasons = Vec::new();
            if hw.arch != "arm64" {
                caution_reasons.push(format!(
                    "当前为 {} 架构（非 Apple Silicon），大模型推理耗时与风扇负载会高于 M 系列芯片",
                    hw.arch
                ));
            }
            if hw.total_memory_gb < 15.5 {
                caution_reasons.push(format!(
                    "系统总内存为 {:.1} GB（推荐 ≥ 16 GB），运行约 1 GB 语音大模型时内存压力较高",
                    hw.total_memory_gb
                ));
            }
            if caution_reasons.is_empty() {
                caution_reasons.push("可继续下载安装，建议下载完成后执行一次冷启动自检".to_string());
            }
            AsrHardwareCheck {
                level: "caution".to_string(),
                can_download: true,
                requires_confirmation: true,
                headline: "谨慎运行：可以安装，但推理耗时或内存占用较高".to_string(),
                reasons: caution_reasons,
            }
        }
        AsrPreset::SenseVoiceSmallInt8 => {
            if hw.disk_free_gb < 0.6 {
                AsrHardwareCheck {
                    level: "blocked".to_string(),
                    can_download: false,
                    requires_confirmation: false,
                    headline: "磁盘空间不足，无法下载本地轻量模型".to_string(),
                    reasons: vec![format!(
                        "模型目录剩余磁盘 {:.2} GB，至少需要 0.60 GB",
                        hw.disk_free_gb
                    )],
                }
            } else {
                AsrHardwareCheck {
                    level: "recommended".to_string(),
                    can_download: true,
                    requires_confirmation: false,
                    headline: "推荐运行：极速轻量离线模型适配几乎全部设备".to_string(),
                    reasons: vec![format!(
                        "总内存 {:.0} GB，模型目录剩余 {:.1} GB（需约 230 MB）",
                        hw.total_memory_gb, hw.disk_free_gb
                    )],
                }
            }
        }
        AsrPreset::RemoteApi => AsrHardwareCheck {
            level: "recommended".to_string(),
            can_download: false,
            requires_confirmation: false,
            headline: "无需下载本地大模型，直接使用第三方云端转写 API".to_string(),
            reasons: vec![
                "零本地权重占用，适合轻薄设备或追求云端顶级精度的场景".to_string(),
            ],
        },
        AsrPreset::Disabled => AsrHardwareCheck {
            level: "recommended".to_string(),
            can_download: false,
            requires_confirmation: false,
            headline: "语音转写已关闭".to_string(),
            reasons: Vec::new(),
        },
    }
}

/// 待下载的单个模型文件描述符（含仓库 ID）
#[derive(Debug, Clone)]
struct AsrRemoteFile {
    repo_id: &'static str,
    spec: ModelFileSpec,
}

fn preset_remote_files(preset: AsrPreset) -> Vec<AsrRemoteFile> {
    match preset {
        AsrPreset::SenseVoiceSmallInt8 => vec![
            AsrRemoteFile {
                repo_id: SILERO_VAD_REPO,
                spec: ModelFileSpec {
                    remote_path: SILERO_VAD_REMOTE_PATH.to_string(),
                    local_name: SILERO_VAD_LOCAL_NAME.to_string(),
                    required: true,
                },
            },
            AsrRemoteFile {
                repo_id: SENSEVOICE_REPO,
                spec: ModelFileSpec {
                    remote_path: SENSEVOICE_TOKENS_REMOTE.to_string(),
                    local_name: SENSEVOICE_TOKENS_LOCAL.to_string(),
                    required: true,
                },
            },
            AsrRemoteFile {
                repo_id: SENSEVOICE_REPO,
                spec: ModelFileSpec {
                    remote_path: SENSEVOICE_MODEL_REMOTE.to_string(),
                    local_name: SENSEVOICE_MODEL_LOCAL.to_string(),
                    required: true,
                },
            },
        ],
        AsrPreset::FunAsrNano2512Int8 => vec![
            AsrRemoteFile {
                repo_id: SILERO_VAD_REPO,
                spec: ModelFileSpec {
                    remote_path: SILERO_VAD_REMOTE_PATH.to_string(),
                    local_name: SILERO_VAD_LOCAL_NAME.to_string(),
                    required: true,
                },
            },
            AsrRemoteFile {
                repo_id: FUNASR_NANO_REPO,
                spec: ModelFileSpec {
                    remote_path: FUNASR_NANO_TOKENIZER_REMOTE.to_string(),
                    local_name: FUNASR_NANO_TOKENIZER_LOCAL.to_string(),
                    required: true,
                },
            },
            AsrRemoteFile {
                repo_id: FUNASR_NANO_REPO,
                spec: ModelFileSpec {
                    remote_path: FUNASR_NANO_EMBEDDING_REMOTE.to_string(),
                    local_name: FUNASR_NANO_EMBEDDING_LOCAL.to_string(),
                    required: true,
                },
            },
            AsrRemoteFile {
                repo_id: FUNASR_NANO_REPO,
                spec: ModelFileSpec {
                    remote_path: FUNASR_NANO_ENCODER_REMOTE.to_string(),
                    local_name: FUNASR_NANO_ENCODER_LOCAL.to_string(),
                    required: true,
                },
            },
            AsrRemoteFile {
                repo_id: FUNASR_NANO_REPO,
                spec: ModelFileSpec {
                    remote_path: FUNASR_NANO_LLM_REMOTE.to_string(),
                    local_name: FUNASR_NANO_LLM_LOCAL.to_string(),
                    required: true,
                },
            },
        ],
        AsrPreset::RemoteApi | AsrPreset::Disabled => Vec::new(),
    }
}

fn preset_meta(preset: AsrPreset) -> (&'static str, &'static str, u32, &'static str) {
    match preset {
        AsrPreset::SenseVoiceSmallInt8 => (
            "SenseVoice-Small (INT8)",
            "本地极速轻量",
            230,
            "体积小、启动快、内存占用低，适合日常中英混说与快速离线会议转写",
        ),
        AsrPreset::FunAsrNano2512Int8 => (
            "Fun-ASR-Nano-2512 (INT8)",
            "本地高精度大模型",
            960,
            "基于 Qwen3-0.6B 的离线语音大模型，中英混说、专有名词热词与自动标点准确率显著提升",
        ),
        AsrPreset::RemoteApi => (
            "第三方云端 ASR API",
            "云端兼容 OpenAI",
            0,
            "接入 OpenAI / 硅基流动 / Groq 或局域网兼容网关，零本地大模型体积占用",
        ),
        AsrPreset::Disabled => ("离线语音转写已停用", "已停用", 0, "仅保留录音文件，不执行自动转写"),
    }
}

fn preset_estimated_bytes(preset: AsrPreset) -> u64 {
    match preset {
        AsrPreset::SenseVoiceSmallInt8 => 242 * 1024 * 1024,
        AsrPreset::FunAsrNano2512Int8 => 960 * 1024 * 1024,
        AsrPreset::RemoteApi | AsrPreset::Disabled => 0,
    }
}

/// 窗口函数类型（对齐 Kaldi / FunASR）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowType {
    Hamming,
    Povey,
}

/// 80 维 Kaldi-style Mel-Fbank 提取器 + LFR(m=7, n=6) 特征堆叠器（内置缓存 FFT 计划避免重复构造）
#[derive(Clone)]
pub struct FbankExtractor {
    window: Vec<f32>,
    mel_filters: Vec<Vec<(usize, f32)>>,
    fft: Arc<dyn Fft<f32>>,
    normalize_samples: bool,
    lfr_m: usize,
    lfr_n: usize,
}

impl std::fmt::Debug for FbankExtractor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FbankExtractor")
            .field("window_len", &self.window.len())
            .field("mel_bins", &self.mel_filters.len())
            .field("normalize_samples", &self.normalize_samples)
            .field("lfr_m", &self.lfr_m)
            .field("lfr_n", &self.lfr_n)
            .finish()
    }
}

impl FbankExtractor {
    pub fn new(window_type: WindowType, normalize_samples: bool, lfr_m: usize, lfr_n: usize) -> Self {
        let window = build_window(FBANK_FRAME_LENGTH, window_type);
        let mel_filters = build_mel_filterbank(
            FBANK_NUM_BINS,
            FBANK_FFT_SIZE,
            ASR_SAMPLE_RATE as f32,
            FBANK_LOW_FREQ,
            FBANK_HIGH_FREQ,
        );
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FBANK_FFT_SIZE);
        Self {
            window,
            mel_filters,
            fft,
            normalize_samples,
            lfr_m: lfr_m.max(1),
            lfr_n: lfr_n.max(1),
        }
    }

    pub fn default_sensevoice() -> Self {
        Self::new(WindowType::Hamming, false, LFR_DEFAULT_M, LFR_DEFAULT_N)
    }

    /// 提取原始 80 维 Kaldi Mel-Fbank 特征（默认 `snip_edges = true`，兼容 SenseVoice），
    /// 返回 `(num_frames, flat_data)`，长度为 `num_frames * 80`
    pub fn compute_fbank(&self, samples: &[f32]) -> (usize, Vec<f32>) {
        self.compute_fbank_with_snip_edges(samples, true)
    }

    /// 提取原始 80 维 Kaldi Mel-Fbank 特征，支持控制 `snip_edges`：
    /// - `snip_edges = true`（SenseVoice）：丢弃尾部不足 1 帧采样；
    /// - `snip_edges = false`（Fun-ASR-Nano）：按 Kaldi 镜像反射填充，帧数为 `(len + shift/2) / shift`。
    pub fn compute_fbank_with_snip_edges(
        &self,
        samples: &[f32],
        snip_edges: bool,
    ) -> (usize, Vec<f32>) {
        if samples.is_empty() {
            return (0, Vec::new());
        }

        let fft = &self.fft;

        let scale = if self.normalize_samples { 1.0f32 } else { 32768.0f32 };
        let mut frame = vec![0.0f32; FBANK_FRAME_LENGTH];
        let mut fft_buf = vec![Complex::new(0.0f32, 0.0f32); FBANK_FFT_SIZE];
        let mut power = vec![0.0f32; FBANK_FFT_SIZE / 2 + 1];

        let (num_frames, padded_storage): (usize, Option<Vec<f32>>) = if snip_edges {
            if samples.len() < FBANK_FRAME_LENGTH {
                let mut buf = vec![0.0f32; FBANK_FRAME_LENGTH];
                buf[..samples.len()].copy_from_slice(samples);
                (1, Some(buf))
            } else {
                (1 + (samples.len() - FBANK_FRAME_LENGTH) / FBANK_FRAME_SHIFT, None)
            }
        } else {
            let n = (samples.len() + FBANK_FRAME_SHIFT / 2) / FBANK_FRAME_SHIFT;
            (n.max(1), None)
        };

        let src: &[f32] = padded_storage.as_deref().unwrap_or(samples);
        let src_len = src.len() as isize;
        let mut out = Vec::with_capacity(num_frames * FBANK_NUM_BINS);

        for f in 0..num_frames {
            // 1. 取帧采样 + 缩放 + 计算帧均值用于去直流偏置 (remove_dc_offset = true)
            let mut sum = 0.0f32;
            if snip_edges {
                let start = f * FBANK_FRAME_SHIFT;
                let slice = &src[start..start + FBANK_FRAME_LENGTH];
                for i in 0..FBANK_FRAME_LENGTH {
                    let v = slice[i] * scale;
                    frame[i] = v;
                    sum += v;
                }
            } else {
                // Kaldi snip_edges = false：帧中心 = f * shift + shift / 2，越界镜像反射
                let center = (f * FBANK_FRAME_SHIFT + FBANK_FRAME_SHIFT / 2) as isize;
                let start = center - (FBANK_FRAME_LENGTH as isize) / 2;
                for i in 0..FBANK_FRAME_LENGTH {
                    let mut idx = start + i as isize;
                    if idx < 0 {
                        idx = -idx - 1;
                    }
                    if idx >= src_len {
                        idx = 2 * src_len - 1 - idx;
                    }
                    let safe_idx = idx.clamp(0, src_len - 1) as usize;
                    let v = src[safe_idx] * scale;
                    frame[i] = v;
                    sum += v;
                }
            }
            let mean = sum / FBANK_FRAME_LENGTH as f32;
            for v in &mut frame {
                *v -= mean;
            }

            // 2. Kaldi 风格预加重 (preemphasis = 0.97)
            for i in (1..FBANK_FRAME_LENGTH).rev() {
                frame[i] -= FBANK_PREEMPHASIS * frame[i - 1];
            }
            frame[0] *= 1.0 - FBANK_PREEMPHASIS;

            // 3. 加窗并装入 512 点零填充 FFT 缓冲
            for i in 0..FBANK_FRAME_LENGTH {
                fft_buf[i] = Complex::new(frame[i] * self.window[i], 0.0);
            }
            for item in &mut fft_buf[FBANK_FRAME_LENGTH..] {
                *item = Complex::new(0.0, 0.0);
            }

            // 4. FFT + 功率谱
            fft.process(&mut fft_buf);
            for k in 0..=FBANK_FFT_SIZE / 2 {
                let c = fft_buf[k];
                power[k] = c.re * c.re + c.im * c.im;
            }

            // 5. 80 维 Mel 滤波器组 + 自然对数能量
            for filter in &self.mel_filters {
                let mut energy = 0.0f32;
                for &(bin, weight) in filter {
                    energy += power[bin] * weight;
                }
                out.push(energy.max(f32::EPSILON).ln());
            }
        }

        (num_frames, out)
    }

    /// 提取 Fbank 并施加 SenseVoice LFR(m=7, n=6) 堆叠，返回 `(t_lfr, feat_dim=560, flat_data)`
    pub fn compute_lfr_features(&self, samples: &[f32]) -> (usize, usize, Vec<f32>) {
        let (num_frames, fbank) = self.compute_fbank(samples);
        apply_lfr(&fbank, num_frames, FBANK_NUM_BINS, self.lfr_m, self.lfr_n)
    }

    /// 提取 Fun-ASR-Nano 专用特征（`snip_edges = false` + 无左侧填充滑窗 LFR），
    /// 返回 `(t_lfr, feat_dim, flat_data)`
    pub fn compute_funasr_nano_lfr(&self, samples: &[f32]) -> (usize, usize, Vec<f32>) {
        let (num_frames, fbank) = self.compute_fbank_with_snip_edges(samples, false);
        apply_lfr_funasr_nano(&fbank, num_frames, FBANK_NUM_BINS, self.lfr_m, self.lfr_n)
    }
}

/// Fun-ASR-Nano 滑窗 LFR（精确对齐 sherpa-onnx `OfflineRecognizerFunASRNanoImpl::ApplyLFR`）
pub fn apply_lfr_funasr_nano(
    fbank: &[f32],
    num_frames: usize,
    feat_dim: usize,
    lfr_m: usize,
    lfr_n: usize,
) -> (usize, usize, Vec<f32>) {
    let out_dim = feat_dim * lfr_m;
    if num_frames < lfr_m || feat_dim == 0 || lfr_m == 0 || lfr_n == 0 {
        return (0, out_dim, Vec::new());
    }
    let out_frames = (num_frames - lfr_m) / lfr_n + 1;
    let mut out = Vec::with_capacity(out_frames * out_dim);
    for i in 0..out_frames {
        let start_frame = i * lfr_n;
        let start = start_frame * feat_dim;
        out.extend_from_slice(&fbank[start..start + out_dim]);
    }
    (out_frames, out_dim, out)
}

/// 判断提取后的 LFR 特征是否为纯恒定数字静音（避免 LLM 解码产生幻觉文本）
pub fn funasr_nano_audio_is_silent(features: &[f32]) -> bool {
    let Some(&first) = features.first() else {
        return true;
    };
    features.iter().all(|&v| v == first)
}

/// FunASR / SenseVoice 标准 LFR(m, n) 帧堆叠：
/// 左侧用第 0 帧填充 `(m - 1) / 2` 帧，按步长 `n` 取 `m` 帧拼接，尾部不足用最后 1 帧补齐。
pub fn apply_lfr(
    fbank: &[f32],
    num_frames: usize,
    feat_dim: usize,
    lfr_m: usize,
    lfr_n: usize,
) -> (usize, usize, Vec<f32>) {
    let out_dim = feat_dim * lfr_m;
    if num_frames == 0 || feat_dim == 0 || lfr_m == 0 || lfr_n == 0 {
        return (0, out_dim, Vec::new());
    }

    let left_pad = (lfr_m - 1) / 2;
    let total_in = num_frames + left_pad;
    let t_lfr = (num_frames + lfr_n - 1) / lfr_n;
    let mut out = Vec::with_capacity(t_lfr * out_dim);

    for i in 0..t_lfr {
        let base = i * lfr_n;
        for j in 0..lfr_m {
            let padded_idx = (base + j).min(total_in - 1);
            let orig_idx = padded_idx.saturating_sub(left_pad).min(num_frames - 1);
            let start = orig_idx * feat_dim;
            out.extend_from_slice(&fbank[start..start + feat_dim]);
        }
    }

    (t_lfr, out_dim, out)
}

fn build_window(len: usize, window_type: WindowType) -> Vec<f32> {
    let denom = (len.saturating_sub(1)).max(1) as f64;
    (0..len)
        .map(|i| {
            let a = 2.0 * std::f64::consts::PI * (i as f64) / denom;
            match window_type {
                WindowType::Hamming => (0.54 - 0.46 * a.cos()) as f32,
                WindowType::Povey => (0.5 - 0.5 * a.cos()).max(0.0).powf(0.85) as f32,
            }
        })
        .collect()
}

fn hz_to_mel(hz: f32) -> f32 {
    1127.0 * (1.0 + hz / 700.0).ln()
}

fn build_mel_filterbank(
    num_bins: usize,
    fft_size: usize,
    sample_rate: f32,
    low_freq: f32,
    high_freq: f32,
) -> Vec<Vec<(usize, f32)>> {
    let mel_low = hz_to_mel(low_freq);
    let mel_high = hz_to_mel(high_freq);
    let mel_delta = (mel_high - mel_low) / (num_bins as f32 + 1.0);
    let fft_bin_width = sample_rate / fft_size as f32;
    let num_fft_bins = fft_size / 2;

    let mut filters = Vec::with_capacity(num_bins);
    for m in 0..num_bins {
        let left_mel = mel_low + (m as f32) * mel_delta;
        let center_mel = mel_low + ((m + 1) as f32) * mel_delta;
        let right_mel = mel_low + ((m + 2) as f32) * mel_delta;

        let mut sparse = Vec::new();
        for k in 0..num_fft_bins {
            let freq = (k as f32) * fft_bin_width;
            let mel = hz_to_mel(freq);
            if mel > left_mel && mel < right_mel {
                let up = (mel - left_mel) / (center_mel - left_mel);
                let down = (right_mel - mel) / (right_mel - center_mel);
                let w = up.min(down);
                if w > 0.0 {
                    sparse.push((k, w));
                }
            }
        }
        filters.push(sparse);
    }
    filters
}

/// VAD 切出的单个语音片段
#[derive(Debug, Clone)]
pub struct VadSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub samples: Vec<f32>,
    pub rms: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct VadConfig {
    pub speech_threshold: f32,
    pub silence_threshold: f32,
    pub min_speech_ms: u64,
    pub min_silence_ms: u64,
    pub max_segment_ms: u64,
    pub pre_roll_frames: usize,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            speech_threshold: 0.5,
            silence_threshold: 0.35,
            min_speech_ms: 300,
            min_silence_ms: 700,
            max_segment_ms: 20_000,
            pre_roll_frames: 5, // 5 * 32ms = 160ms pre-roll
        }
    }
}

enum VadBackend {
    #[cfg(feature = "local-onnx")]
    SileroOnnx {
        session: ort::session::Session,
        state: Vec<f32>, // [2, 1, 128] = 256
        context: Vec<f32>, // 64 samples
        combined_buf: Vec<f32>, // 预分配复用 [64 + 512] = 576，避免每 32ms 堆分配
        sr_buf: [i64; 1],
        sr_is_scalar: bool,
        input_name: String,
        state_name: String,
        sr_name: String,
        output_name: String,
        state_out_name: String,
    },
    /// 无 ONNX 时的轻量 RMS 能量检测兜底（便于纯逻辑单元测试）
    EnergyFallback { rms_threshold: f32 },
}

/// 流式 Silero VAD v5 状态机（16kHz，512 采样窗口 + 64 上下文 = [1, 576]，state = [2, 1, 128]）
pub struct SileroVadStream {
    backend: VadBackend,
    config: VadConfig,
    pending: Vec<f32>,
    total_processed_samples: u64,
    in_speech: bool,
    segment_start_sample: u64,
    speech_samples: u64,
    silence_samples: u64,
    active_audio: Vec<f32>,
    pre_roll: VecDeque<[f32; VAD_WINDOW_SAMPLES]>,
}

impl SileroVadStream {
    /// 从本地 `silero_vad.onnx` 加载真实 Silero VAD v5 模型
    #[cfg(feature = "local-onnx")]
    pub fn from_onnx_file(path: &Path, config: VadConfig) -> Result<Self> {
        let env = shared_ort_environment()?;
        let session = ort::session::Session::builder(&env)
            .map_err(|e| MoteError::Llm(format!("创建 Silero VAD SessionBuilder 失败: {}", e)))?
            .with_intra_threads(1)
            .map_err(|e| MoteError::Llm(format!("配置 Silero VAD 线程失败: {}", e)))?
            .commit_from_file(path)
            .map_err(|e| MoteError::Llm(format!("加载 Silero VAD 模型失败 ({}): {}", path.display(), e)))?;

        // 自动探测输入/输出名称及 sr 维度（兼容 0D 标量与 1D 向量）
        let mut input_name = "input".to_string();
        let mut state_name = "state".to_string();
        let mut sr_name = "sr".to_string();
        let mut sr_is_scalar = true;

        for inp in session.inputs() {
            let name = inp.name();
            if name == "input" {
                input_name = name.to_string();
            } else if name == "state" {
                state_name = name.to_string();
            } else if name == "sr" {
                sr_name = name.to_string();
                if let ort::value::ValueType::Tensor { shape, .. } = inp.dtype() {
                    sr_is_scalar = shape.len() == 0;
                }
            }
        }

        let mut output_name = "output".to_string();
        let mut state_out_name = "stateN".to_string();
        for out in session.outputs() {
            let name = out.name();
            if name == "output" {
                output_name = name.to_string();
            } else if name == "stateN" || name == "state_out" {
                state_out_name = name.to_string();
            }
        }

        Ok(Self {
            backend: VadBackend::SileroOnnx {
                session,
                state: vec![0.0f32; 2 * 1 * 128],
                context: vec![0.0f32; VAD_CONTEXT_SAMPLES],
                combined_buf: vec![0.0f32; VAD_CONTEXT_SAMPLES + VAD_WINDOW_SAMPLES],
                sr_buf: [ASR_SAMPLE_RATE as i64],
                sr_is_scalar,
                input_name,
                state_name,
                sr_name,
                output_name,
                state_out_name,
            },
            config,
            pending: Vec::with_capacity(VAD_WINDOW_SAMPLES * 2),
            total_processed_samples: 0,
            in_speech: false,
            segment_start_sample: 0,
            speech_samples: 0,
            silence_samples: 0,
            active_audio: Vec::new(),
            pre_roll: VecDeque::with_capacity(config.pre_roll_frames + 1),
        })
    }

    /// 创建纯能量阈值的 VAD 状态机（主要用于单元测试或无 ONNX 环境）
    pub fn energy_fallback(rms_threshold: f32, config: VadConfig) -> Self {
        Self {
            backend: VadBackend::EnergyFallback { rms_threshold },
            config,
            pending: Vec::with_capacity(VAD_WINDOW_SAMPLES * 2),
            total_processed_samples: 0,
            in_speech: false,
            segment_start_sample: 0,
            speech_samples: 0,
            silence_samples: 0,
            active_audio: Vec::new(),
            pre_roll: VecDeque::with_capacity(config.pre_roll_frames + 1),
        }
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.total_processed_samples = 0;
        self.in_speech = false;
        self.segment_start_sample = 0;
        self.speech_samples = 0;
        self.silence_samples = 0;
        self.active_audio.clear();
        self.pre_roll.clear();
        #[cfg(feature = "local-onnx")]
        if let VadBackend::SileroOnnx {
            state,
            context,
            combined_buf,
            ..
        } = &mut self.backend
        {
            state.fill(0.0);
            context.fill(0.0);
            combined_buf.fill(0.0);
        }
    }

    fn eval_window(&mut self, window: &[f32]) -> Result<f32> {
        match &mut self.backend {
            #[cfg(feature = "local-onnx")]
            VadBackend::SileroOnnx {
                session,
                state,
                context,
                combined_buf,
                sr_buf,
                sr_is_scalar,
                input_name,
                state_name,
                sr_name,
                output_name,
                state_out_name,
            } => {
                // Silero VAD v5：复用预分配缓冲拼接 64 采样上下文 + 512 新采样 = [1, 576]（零堆分配）
                combined_buf[..VAD_CONTEXT_SAMPLES].copy_from_slice(context);
                combined_buf[VAD_CONTEXT_SAMPLES..].copy_from_slice(window);
                context.copy_from_slice(&window[VAD_WINDOW_SAMPLES - VAD_CONTEXT_SAMPLES..]);

                let input_tensor = ort::value::TensorRef::from_array_view((
                    [1usize, VAD_CONTEXT_SAMPLES + VAD_WINDOW_SAMPLES],
                    combined_buf.as_slice(),
                ))
                .map_err(|e| MoteError::Llm(format!("构造 VAD input 张量失败: {}", e)))?;

                let state_tensor = ort::value::TensorRef::from_array_view((
                    [2usize, 1, 128],
                    state.as_slice(),
                ))
                .map_err(|e| MoteError::Llm(format!("构造 VAD state 张量失败: {}", e)))?;

                let sr_tensor = if *sr_is_scalar {
                    ort::value::TensorRef::from_array_view((Vec::<usize>::new(), sr_buf.as_slice()))
                } else {
                    ort::value::TensorRef::from_array_view(([1usize], sr_buf.as_slice()))
                }
                .map_err(|e| MoteError::Llm(format!("构造 VAD sr 张量失败: {}", e)))?;

                let inputs = vec![
                    (input_name.as_str(), ort::session::SessionInputValue::from(input_tensor)),
                    (state_name.as_str(), ort::session::SessionInputValue::from(state_tensor)),
                    (sr_name.as_str(), ort::session::SessionInputValue::from(sr_tensor)),
                ];

                let outputs = session
                    .run(inputs)
                    .map_err(|e| MoteError::Llm(format!("Silero VAD 推理失败: {}", e)))?;

                let prob = outputs
                    .get(output_name.as_str())
                    .ok_or_else(|| MoteError::Llm("Silero VAD 缺少 output 输出".into()))?
                    .try_extract_tensor::<f32>()
                    .map_err(|e| MoteError::Llm(format!("提取 VAD 概率失败: {}", e)))?
                    .1
                    .first()
                    .copied()
                    .unwrap_or(0.0);

                if let Some(state_out) = outputs.get(state_out_name.as_str()) {
                    if let Ok((_, next_state)) = state_out.try_extract_tensor::<f32>() {
                        if next_state.len() == state.len() {
                            state.copy_from_slice(next_state);
                        }
                    }
                }

                Ok(prob)
            }
            VadBackend::EnergyFallback { rms_threshold } => {
                let rms = compute_rms(window);
                Ok(if rms >= *rms_threshold { 0.9 } else { 0.05 })
            }
        }
    }

    /// 喂入任意长度 16kHz f32 mono PCM，返回本次触发切句的全部语音段（O(N) 游标推进，零 O(N²) 队列搬移）
    pub fn push_samples(&mut self, samples: &[f32]) -> Result<Vec<VadSegment>> {
        if samples.is_empty() && self.pending.len() < VAD_WINDOW_SAMPLES {
            return Ok(Vec::new());
        }

        // 若上次遗留不足 1 窗（<512 采样），只需凑满首窗，随后直接游标遍历输入切片，彻底避免把长音频整段拷进 pending
        let mut emitted = Vec::new();
        let min_speech_samples = (self.config.min_speech_ms * ASR_SAMPLE_RATE as u64) / 1000;
        let min_silence_samples = (self.config.min_silence_ms * ASR_SAMPLE_RATE as u64) / 1000;
        let max_segment_samples = (self.config.max_segment_ms * ASR_SAMPLE_RATE as u64) / 1000;

        let mut input_offset = 0usize;
        if !self.pending.is_empty() {
            let need = VAD_WINDOW_SAMPLES.saturating_sub(self.pending.len());
            if samples.len() < need {
                self.pending.extend_from_slice(samples);
                return Ok(emitted);
            }
            self.pending.extend_from_slice(&samples[..need]);
            input_offset = need;

            let mut cursor = 0usize;
            while self.pending.len().saturating_sub(cursor) >= VAD_WINDOW_SAMPLES {
                let mut window = [0.0f32; VAD_WINDOW_SAMPLES];
                window.copy_from_slice(&self.pending[cursor..cursor + VAD_WINDOW_SAMPLES]);
                cursor += VAD_WINDOW_SAMPLES;
                if let Err(e) = self.process_window(
                    &window,
                    min_speech_samples,
                    min_silence_samples,
                    max_segment_samples,
                    &mut emitted,
                ) {
                    self.pending.drain(..cursor);
                    return Err(e);
                }
            }
            if cursor > 0 {
                self.pending.drain(..cursor);
            }
        }

        let remaining = &samples[input_offset..];
        let mut chunks = remaining.chunks_exact(VAD_WINDOW_SAMPLES);
        for chunk in chunks.by_ref() {
            let mut window = [0.0f32; VAD_WINDOW_SAMPLES];
            window.copy_from_slice(chunk);
            self.process_window(
                &window,
                min_speech_samples,
                min_silence_samples,
                max_segment_samples,
                &mut emitted,
            )?;
        }
        let tail = chunks.remainder();
        if !tail.is_empty() {
            self.pending.extend_from_slice(tail);
        }

        Ok(emitted)
    }

    fn process_window(
        &mut self,
        window: &[f32; VAD_WINDOW_SAMPLES],
        min_speech_samples: u64,
        min_silence_samples: u64,
        max_segment_samples: u64,
        emitted: &mut Vec<VadSegment>,
    ) -> Result<()> {
        let window_start = self.total_processed_samples;
        self.total_processed_samples += VAD_WINDOW_SAMPLES as u64;

        let prob = self.eval_window(window)?;
        let is_speech = if self.in_speech {
            prob >= self.config.silence_threshold
        } else {
            prob >= self.config.speech_threshold
        };

        if !self.in_speech {
            if is_speech {
                self.in_speech = true;
                let pre_samples = (self.pre_roll.len() * VAD_WINDOW_SAMPLES) as u64;
                self.segment_start_sample = window_start.saturating_sub(pre_samples);
                self.active_audio.clear();
                while let Some(prev) = self.pre_roll.pop_front() {
                    self.active_audio.extend_from_slice(&prev);
                }
                self.active_audio.extend_from_slice(window);
                self.speech_samples = VAD_WINDOW_SAMPLES as u64;
                self.silence_samples = 0;
            } else if self.config.pre_roll_frames > 0 {
                if self.pre_roll.len() >= self.config.pre_roll_frames {
                    self.pre_roll.pop_front();
                }
                self.pre_roll.push_back(*window);
            }
        } else {
            self.active_audio.extend_from_slice(window);
            if is_speech {
                self.speech_samples += VAD_WINDOW_SAMPLES as u64;
                self.silence_samples = 0;
            } else {
                self.silence_samples += VAD_WINDOW_SAMPLES as u64;
            }

            let reached_silence_cut = self.silence_samples >= min_silence_samples;
            let reached_max_len = self.active_audio.len() as u64 >= max_segment_samples;

            if reached_silence_cut || reached_max_len {
                if self.speech_samples >= min_speech_samples {
                    let trim_tail = if reached_silence_cut {
                        // 保留约 160ms 尾音静音，裁掉多余的尾部静音
                        let keep_tail = (160 * ASR_SAMPLE_RATE) / 1000;
                        (self.silence_samples as usize).saturating_sub(keep_tail)
                    } else {
                        0
                    };
                    let seg_len = self.active_audio.len().saturating_sub(trim_tail);
                    let seg_audio = self.active_audio[..seg_len].to_vec();
                    let end_sample = self.segment_start_sample + seg_len as u64;
                    let rms = compute_rms(&seg_audio);
                    emitted.push(VadSegment {
                        start_ms: (self.segment_start_sample * 1000) / ASR_SAMPLE_RATE as u64,
                        end_ms: (end_sample * 1000) / ASR_SAMPLE_RATE as u64,
                        samples: seg_audio,
                        rms,
                    });
                }
                self.in_speech = false;
                self.speech_samples = 0;
                self.silence_samples = 0;
                self.active_audio.clear();
                self.pre_roll.clear();
            }
        }

        Ok(())
    }

    /// 录音结束时冲刷未闭合的语音缓冲
    pub fn flush(&mut self) -> Option<VadSegment> {
        let min_flush_samples = ((self.config.min_speech_ms.min(200)) * ASR_SAMPLE_RATE as u64) / 1000;
        if !self.in_speech || self.speech_samples < min_flush_samples {
            self.in_speech = false;
            self.active_audio.clear();
            self.pending.clear();
            return None;
        }
        if !self.pending.is_empty() {
            self.active_audio.extend_from_slice(&self.pending);
            self.pending.clear();
        }
        let samples = std::mem::take(&mut self.active_audio);
        let end_sample = self.segment_start_sample + samples.len() as u64;
        let rms = compute_rms(&samples);
        self.in_speech = false;
        self.speech_samples = 0;
        self.silence_samples = 0;
        self.pre_roll.clear();
        Some(VadSegment {
            start_ms: (self.segment_start_sample * 1000) / ASR_SAMPLE_RATE as u64,
            end_ms: (end_sample * 1000) / ASR_SAMPLE_RATE as u64,
            samples,
            rms,
        })
    }
}

pub fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

const MAX_TOKENS_VOCAB_SIZE: usize = 512_000;

/// 解析 `tokens.txt`（每行 `<token> <id>`），返回按 id 索引的词表向量（带上限校验防畸形文件 OOM）
pub fn load_tokens_table(raw: &str) -> Vec<String> {
    let mut pairs: Vec<(usize, String)> = Vec::new();
    let mut max_id = 0usize;

    for line in raw.lines() {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            continue;
        }
        // 从右侧拆分最后一个空白，保留 token 本身可能含有的前导符号（如 ▁）
        if let Some((tok, id_str)) = trimmed.rsplit_once(char::is_whitespace) {
            if let Ok(id) = id_str.trim().parse::<usize>() {
                if id >= MAX_TOKENS_VOCAB_SIZE {
                    continue;
                }
                max_id = max_id.max(id);
                pairs.push((id, tok.to_string()));
            }
        }
    }

    if pairs.is_empty() {
        return Vec::new();
    }

    let mut table = vec![String::new(); max_id + 1];
    for (id, tok) in pairs {
        table[id] = tok;
    }
    table
}

/// CTC 贪婪解码（去连续重复 + 去 blank=0）+ 查表 + SentencePiece `▁` 还原 + 剥离 `<|...|>` 控制标签
pub fn decode_ctc_ids(ids: &[usize], tokens: &[String], blank_id: usize) -> String {
    let mut raw = String::new();
    let mut prev: Option<usize> = None;

    for &id in ids {
        if Some(id) == prev {
            continue;
        }
        prev = Some(id);
        if id == blank_id {
            continue;
        }
        if let Some(tok) = tokens.get(id) {
            raw.push_str(tok);
        }
    }

    clean_sensevoice_text(&raw)
}

/// 剥离 SenseVoice `<|...|>` 元信息控制标签、还原 SentencePiece `▁` 并规整空白
pub fn clean_sensevoice_text(raw: &str) -> String {
    // 1. 剥离所有 `<|...|>` 控制标签（如 `<|zh|>`, `<|NEUTRAL|>`, `<|Speech|>`, `<|withitn|>`）
    let mut stripped = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("<|") {
        stripped.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        if let Some(end) = after_start.find("|>") {
            rest = &after_start[end + 2..];
        } else {
            // 未闭合标签安全保留剩余内容
            stripped.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    stripped.push_str(rest);

    // 2. 还原 SentencePiece 词首空格符号 `\u{2581}` ('▁')
    let replaced = stripped.replace('\u{2581}', " ");

    // 3. 折叠连续空白，并在纯 CJK 字符之间消除因 ▁ 产生的多余空格
    let mut out = String::with_capacity(replaced.len());
    let chars: Vec<char> = replaced.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            // 找到前一个非空字符与后一个非空字符
            let prev_char = out.chars().last();
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let next_char = chars.get(j).copied();
            if let (Some(p), Some(n)) = (prev_char, next_char) {
                // 仅当两侧不是“全 CJK/中文标点”时保留单个空格（保护英文单词间距与中英混排）
                if !(is_cjk_or_cn_punct(p) && is_cjk_or_cn_punct(n)) {
                    out.push(' ');
                }
            }
            i = j;
        } else {
            out.push(ch);
            i += 1;
        }
    }

    out.trim().to_string()
}

fn is_cjk_or_cn_punct(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0x3000..=0x303F
            | 0xFF00..=0xFFEF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

#[cfg(feature = "local-onnx")]
#[derive(Debug, Clone)]
struct SenseVoiceMeta {
    lang_auto: i32,
    lang_zh: i32,
    lang_en: i32,
    lang_yue: i32,
    lang_ja: i32,
    lang_ko: i32,
    with_itn: i32,
    without_itn: i32,
    lfr_window_size: usize,
    lfr_window_shift: usize,
    normalize_samples: bool,
    window_type: WindowType,
    neg_mean: Vec<f32>,
    inv_stddev: Vec<f32>,
}

#[cfg(feature = "local-onnx")]
impl Default for SenseVoiceMeta {
    fn default() -> Self {
        Self {
            lang_auto: 0,
            lang_zh: 3,
            lang_en: 4,
            lang_yue: 7,
            lang_ja: 11,
            lang_ko: 12,
            with_itn: 14,
            without_itn: 15,
            lfr_window_size: LFR_DEFAULT_M,
            lfr_window_shift: LFR_DEFAULT_N,
            normalize_samples: false,
            window_type: WindowType::Hamming,
            neg_mean: Vec::new(),
            inv_stddev: Vec::new(),
        }
    }
}

#[cfg(feature = "local-onnx")]
impl SenseVoiceMeta {
    fn resolve_language_id(&self, language: &str) -> i32 {
        match language.trim().to_lowercase().as_str() {
            "zh" | "zh-cn" | "zh-hans" | "chinese" => self.lang_zh,
            "en" | "en-us" | "english" => self.lang_en,
            "yue" | "cantonese" => self.lang_yue,
            "ja" | "jp" | "japanese" => self.lang_ja,
            "ko" | "kr" | "korean" => self.lang_ko,
            _ => self.lang_auto,
        }
    }
}

#[cfg(feature = "local-onnx")]
struct SenseVoiceEngine {
    session: ort::session::Session,
    tokens: Vec<String>,
    meta: SenseVoiceMeta,
    fbank: FbankExtractor,
    int_inputs_are_i64: bool,
}

#[cfg(feature = "local-onnx")]
impl SenseVoiceEngine {
    fn load(model_dir: &Path) -> Result<Self> {
        let model_path = model_dir.join(SENSEVOICE_MODEL_LOCAL);
        let tokens_path = model_dir.join(SENSEVOICE_TOKENS_LOCAL);
        if !model_path.exists() || !tokens_path.exists() {
            return Err(MoteError::Config(format!(
                "本地离线语音模型尚未下载完整（缺少 {} 或 {}）",
                SENSEVOICE_MODEL_LOCAL, SENSEVOICE_TOKENS_LOCAL
            )));
        }

        let tokens_raw = fs::read_to_string(&tokens_path)?;
        let tokens = load_tokens_table(&tokens_raw);
        if tokens.is_empty() {
            return Err(MoteError::Config("tokens.txt 词表为空或格式无效".into()));
        }

        let env = shared_ort_environment()?;
        let threads = thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(2);
        let session = ort::session::Session::builder(&env)
            .map_err(|e| MoteError::Llm(format!("创建 SenseVoice SessionBuilder 失败: {}", e)))?
            .with_intra_threads(threads)
            .map_err(|e| MoteError::Llm(format!("设置 SenseVoice 线程数失败: {}", e)))?
            .commit_from_file(&model_path)
            .map_err(|e| {
                MoteError::Llm(format!(
                    "加载 SenseVoice ONNX 模型失败 ({}): {}",
                    model_path.display(),
                    e
                ))
            })?;

        let mut meta = SenseVoiceMeta::default();
        if let Ok(md) = session.metadata() {
            let parse_i32 = |key: &str, default: i32| {
                md.custom(key)
                    .and_then(|v| v.trim().parse::<i32>().ok())
                    .unwrap_or(default)
            };
            let parse_usize = |key: &str, default: usize| {
                md.custom(key)
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(default)
            };
            meta.lang_auto = parse_i32("lang_auto", meta.lang_auto);
            meta.lang_zh = parse_i32("lang_zh", meta.lang_zh);
            meta.lang_en = parse_i32("lang_en", meta.lang_en);
            meta.lang_yue = parse_i32("lang_yue", meta.lang_yue);
            meta.lang_ja = parse_i32("lang_ja", meta.lang_ja);
            meta.lang_ko = parse_i32("lang_ko", meta.lang_ko);
            meta.with_itn = parse_i32("with_itn", meta.with_itn);
            meta.without_itn = parse_i32("without_itn", meta.without_itn);
            meta.lfr_window_size = parse_usize("lfr_window_size", meta.lfr_window_size);
            meta.lfr_window_shift = parse_usize("lfr_window_shift", meta.lfr_window_shift);
            if let Some(norm) = md.custom("normalize_samples") {
                meta.normalize_samples = norm.trim() == "1" || norm.trim().eq_ignore_ascii_case("true");
            }
            if let Some(wt) = md.custom("window_type") {
                if wt.trim().eq_ignore_ascii_case("povey") {
                    meta.window_type = WindowType::Povey;
                } else {
                    meta.window_type = WindowType::Hamming;
                }
            }
            if let Some(raw_mean) = md.custom("neg_mean") {
                meta.neg_mean = raw_mean
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
            }
            if let Some(raw_std) = md.custom("inv_stddev") {
                meta.inv_stddev = raw_std
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
            }
        }

        // 自动检测 x_length / language / text_norm 的整数张量类型（sherpa-onnx 默认为 i32）
        let mut int_inputs_are_i64 = false;
        for inp in session.inputs() {
            if inp.name() == "x_length" {
                if let ort::value::ValueType::Tensor { ty, .. } = inp.dtype() {
                    int_inputs_are_i64 = *ty == ort::value::TensorElementType::Int64;
                }
            }
        }

        let fbank = FbankExtractor::new(
            meta.window_type,
            meta.normalize_samples,
            meta.lfr_window_size,
            meta.lfr_window_shift,
        );

        Ok(Self {
            session,
            tokens,
            meta,
            fbank,
            int_inputs_are_i64,
        })
    }

    fn transcribe(&mut self, samples: &[f32], language: &str) -> Result<String> {
        if samples.is_empty() {
            return Ok(String::new());
        }

        let (t_lfr, feat_dim, mut features) = self.fbank.compute_lfr_features(samples);
        if t_lfr == 0 {
            return Ok(String::new());
        }

        // 若模型 metadata 提供 CMVN 参数（neg_mean & inv_stddev），对每帧施加标准归一化
        if self.meta.neg_mean.len() == feat_dim && self.meta.inv_stddev.len() == feat_dim {
            for frame in features.chunks_exact_mut(feat_dim) {
                for i in 0..feat_dim {
                    frame[i] = (frame[i] + self.meta.neg_mean[i]) * self.meta.inv_stddev[i];
                }
            }
        }

        let lang_id = self.meta.resolve_language_id(language);
        let text_norm_id = self.meta.with_itn;

        let x_tensor = ort::value::Tensor::from_array(([1usize, t_lfr, feat_dim], features))
            .map_err(|e| MoteError::Llm(format!("构造 SenseVoice x 张量失败: {}", e)))?;

        let outputs = if self.int_inputs_are_i64 {
            let x_len = ort::value::Tensor::from_array(([1usize], vec![t_lfr as i64]))
                .map_err(|e| MoteError::Llm(format!("构造 x_length 失败: {}", e)))?;
            let lang = ort::value::Tensor::from_array(([1usize], vec![lang_id as i64]))
                .map_err(|e| MoteError::Llm(format!("构造 language 失败: {}", e)))?;
            let norm = ort::value::Tensor::from_array(([1usize], vec![text_norm_id as i64]))
                .map_err(|e| MoteError::Llm(format!("构造 text_norm 失败: {}", e)))?;
            self.session
                .run(vec![
                    ("x", ort::session::SessionInputValue::from(x_tensor)),
                    ("x_length", ort::session::SessionInputValue::from(x_len)),
                    ("language", ort::session::SessionInputValue::from(lang)),
                    ("text_norm", ort::session::SessionInputValue::from(norm)),
                ])
                .map_err(|e| MoteError::Llm(format!("SenseVoice ONNX 推理失败: {}", e)))?
        } else {
            let x_len = ort::value::Tensor::from_array(([1usize], vec![t_lfr as i32]))
                .map_err(|e| MoteError::Llm(format!("构造 x_length 失败: {}", e)))?;
            let lang = ort::value::Tensor::from_array(([1usize], vec![lang_id]))
                .map_err(|e| MoteError::Llm(format!("构造 language 失败: {}", e)))?;
            let norm = ort::value::Tensor::from_array(([1usize], vec![text_norm_id]))
                .map_err(|e| MoteError::Llm(format!("构造 text_norm 失败: {}", e)))?;
            self.session
                .run(vec![
                    ("x", ort::session::SessionInputValue::from(x_tensor)),
                    ("x_length", ort::session::SessionInputValue::from(x_len)),
                    ("language", ort::session::SessionInputValue::from(lang)),
                    ("text_norm", ort::session::SessionInputValue::from(norm)),
                ])
                .map_err(|e| MoteError::Llm(format!("SenseVoice ONNX 推理失败: {}", e)))?
        };

        let logits_val = outputs
            .get("logits")
            .or_else(|| if outputs.len() > 0 { Some(&outputs[0]) } else { None })
            .ok_or_else(|| MoteError::Llm("SenseVoice 输出为空".into()))?;
        let (shape, data) = logits_val
            .try_extract_tensor::<f32>()
            .map_err(|e| MoteError::Llm(format!("提取 SenseVoice logits 失败: {}", e)))?;

        if shape.len() != 3 {
            return Err(MoteError::Llm(format!(
                "SenseVoice logits 维度异常，期望 3D，实际 {:?}",
                shape
            )));
        }

        let num_steps = shape[1] as usize;
        let vocab_size = shape[2] as usize;
        if num_steps == 0 || vocab_size == 0 || data.len() < num_steps * vocab_size {
            return Ok(String::new());
        }

        let mut token_ids = Vec::with_capacity(num_steps);
        for t in 0..num_steps {
            let row = &data[t * vocab_size..(t + 1) * vocab_size];
            let mut best_idx = 0usize;
            let mut best_val = f32::NEG_INFINITY;
            for (idx, &val) in row.iter().enumerate() {
                if val > best_val {
                    best_val = val;
                    best_idx = idx;
                }
            }
            token_ids.push(best_idx);
        }

        Ok(decode_ctc_ids(&token_ids, &self.tokens, 0))
    }
}

/// 解析热词/术语提示词（支持中英文逗号、分号、换行、制表符分隔）
pub fn parse_hotwords_prompt(prompt: Option<&str>) -> Vec<String> {
    let Some(raw) = prompt else {
        return Vec::new();
    };
    raw.split(|c: char| matches!(c, ',' | '，' | ';' | '；' | '\n' | '\r' | '\t'))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// 按 Fun-ASR-Nano 官方约定拼接 user prompt（含热词上下文与语言偏好，默认开启 ITN 与标点）
pub fn build_funasr_user_prompt(language: &str, hotwords_prompt: Option<&str>) -> String {
    let hotwords = parse_hotwords_prompt(hotwords_prompt);
    let mut prefix = String::new();
    if !hotwords.is_empty() {
        prefix.push_str(
            "请结合上下文信息，更加准确地完成语音转写任务。如果没有相关信息，我们会留空。\n\n\n**上下文信息：**\n\n\n",
        );
        prefix.push_str(&format!("热词列表：[{}]\n", hotwords.join(", ")));
    }

    let lang_label = match language.trim().to_lowercase().as_str() {
        "zh" | "zh-cn" | "zh-hans" | "chinese" => Some("中文"),
        "en" | "en-us" | "english" => Some("英文"),
        "ja" | "jp" | "japanese" => Some("日文"),
        "ko" | "kr" | "korean" => Some("韩文"),
        "yue" | "cantonese" => Some("粤语"),
        _ => None,
    };

    let task = match lang_label {
        Some(lbl) => format!("语音转写成{}：", lbl),
        None => "语音转写：".to_string(),
    };
    format!("{}{}", prefix, task)
}

#[cfg(feature = "local-onnx")]
struct FunAsrNanoEngine {
    encoder_sess: ort::session::Session,
    embedding_sess: ort::session::Session,
    llm_sess: ort::session::Session,
    tokenizer: tokenizers::Tokenizer,
    fbank: FbankExtractor,
    encoder_input_name: String,
    encoder_output_name: String,
    embedding_input_name: String,
    embedding_output_name: String,
    llm_input_names: Vec<String>,
    llm_output_names: Vec<String>,
    num_layers: usize,
    max_total_len: usize,
    kv_heads: usize,
    head_dim: usize,
    hidden_size: usize,
    eos_id: i64,
    im_end_id: i64,
    pad_id: i64,
    /// 常驻复用的固定容量 KV-Cache（避免每段语音重复 malloc/free 数百 MB）
    cache_kv: Vec<(Vec<f32>, Vec<f32>)>,
    /// 上一次推理实际写入的 KV 有效位置数，下次仅清零该前缀区间
    last_used_kv_len: usize,
    attention_mask: Vec<i64>,
}

#[cfg(feature = "local-onnx")]
impl FunAsrNanoEngine {
    fn load(model_dir: &Path) -> Result<Self> {
        let tokenizer_path = model_dir.join(FUNASR_NANO_TOKENIZER_LOCAL);
        let embedding_path = model_dir.join(FUNASR_NANO_EMBEDDING_LOCAL);
        let encoder_path = model_dir.join(FUNASR_NANO_ENCODER_LOCAL);
        let llm_path = model_dir.join(FUNASR_NANO_LLM_LOCAL);

        for (label, p) in [
            (FUNASR_NANO_TOKENIZER_LOCAL, &tokenizer_path),
            (FUNASR_NANO_EMBEDDING_LOCAL, &embedding_path),
            (FUNASR_NANO_ENCODER_LOCAL, &encoder_path),
            (FUNASR_NANO_LLM_LOCAL, &llm_path),
        ] {
            if !p.exists() {
                return Err(MoteError::Config(format!(
                    "本地高精度模型 Fun-ASR-Nano-2512 尚未下载完整（缺少 {}）",
                    label
                )));
            }
        }

        let tokenizer = tokenizers::Tokenizer::from_file(&tokenizer_path).map_err(|e| {
            MoteError::Llm(format!(
                "加载 Fun-ASR-Nano Qwen3 tokenizer 失败 ({}): {}",
                tokenizer_path.display(),
                e
            ))
        })?;

        let eos_id = tokenizer
            .token_to_id("<|endoftext|>")
            .map(|id| id as i64)
            .unwrap_or(151643);
        let im_end_id = tokenizer
            .token_to_id("<|im_end|>")
            .map(|id| id as i64)
            .unwrap_or(151645);
        let pad_id = eos_id;

        let env = shared_ort_environment()?;
        let threads = thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(2);

        let encoder_sess = ort::session::Session::builder(&env)
            .map_err(|e| MoteError::Llm(format!("创建 Fun-ASR-Nano encoder SessionBuilder 失败: {}", e)))?
            .with_intra_threads(threads)
            .map_err(|e| MoteError::Llm(format!("配置 encoder 线程数失败: {}", e)))?
            .commit_from_file(&encoder_path)
            .map_err(|e| {
                MoteError::Llm(format!(
                    "加载 Fun-ASR-Nano encoder_adaptor 失败 ({}): {}",
                    encoder_path.display(),
                    e
                ))
            })?;

        let embedding_sess = ort::session::Session::builder(&env)
            .map_err(|e| MoteError::Llm(format!("创建 Fun-ASR-Nano embedding SessionBuilder 失败: {}", e)))?
            .with_intra_threads(threads.min(2))
            .map_err(|e| MoteError::Llm(format!("配置 embedding 线程数失败: {}", e)))?
            .commit_from_file(&embedding_path)
            .map_err(|e| {
                MoteError::Llm(format!(
                    "加载 Fun-ASR-Nano embedding 失败 ({}): {}",
                    embedding_path.display(),
                    e
                ))
            })?;

        let llm_sess = ort::session::Session::builder(&env)
            .map_err(|e| MoteError::Llm(format!("创建 Fun-ASR-Nano LLM SessionBuilder 失败: {}", e)))?
            .with_intra_threads(threads)
            .map_err(|e| MoteError::Llm(format!("配置 LLM 线程数失败: {}", e)))?
            .commit_from_file(&llm_path)
            .map_err(|e| {
                MoteError::Llm(format!(
                    "加载 Fun-ASR-Nano LLM 失败 ({}): {}",
                    llm_path.display(),
                    e
                ))
            })?;

        // 自动探测各子模型的输入/输出张量名与元数据
        let encoder_input_name = encoder_sess
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .ok_or_else(|| MoteError::Llm("Fun-ASR-Nano encoder 缺少输入张量".into()))?;
        let encoder_output_name = encoder_sess
            .outputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| MoteError::Llm("Fun-ASR-Nano encoder 缺少输出张量".into()))?;

        let embedding_input_name = embedding_sess
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .ok_or_else(|| MoteError::Llm("Fun-ASR-Nano embedding 缺少输入张量".into()))?;
        let embedding_output_name = embedding_sess
            .outputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| MoteError::Llm("Fun-ASR-Nano embedding 缺少输出张量".into()))?;

        let mut lfr_m = LFR_DEFAULT_M;
        let mut lfr_n = LFR_DEFAULT_N;
        let mut hidden_size = 0usize;
        if let Ok(md) = encoder_sess.metadata() {
            if let Some(v) = md.custom("lfr_window_size").and_then(|s| s.trim().parse::<usize>().ok()) {
                if v > 0 {
                    lfr_m = v;
                }
            }
            if let Some(v) = md.custom("lfr_window_shift").and_then(|s| s.trim().parse::<usize>().ok()) {
                if v > 0 {
                    lfr_n = v;
                }
            }
            if let Some(v) = md.custom("llm_dim").and_then(|s| s.trim().parse::<usize>().ok()) {
                if v > 0 {
                    hidden_size = v;
                }
            }
        }
        if hidden_size == 0 {
            if let Ok(md) = embedding_sess.metadata() {
                if let Some(v) = md.custom("hidden_size").and_then(|s| s.trim().parse::<usize>().ok()) {
                    hidden_size = v;
                }
            }
        }

        let llm_input_names: Vec<String> = llm_sess.inputs().iter().map(|i| i.name().to_string()).collect();
        let llm_output_names: Vec<String> = llm_sess.outputs().iter().map(|o| o.name().to_string()).collect();

        if llm_output_names.len() < 3 || (llm_output_names.len() - 1) % 2 != 0 {
            return Err(MoteError::Llm(format!(
                "Fun-ASR-Nano LLM 输出张量数量异常: {}",
                llm_output_names.len()
            )));
        }
        let num_layers = (llm_output_names.len() - 1) / 2;
        let expected_inputs = 3 + 2 * num_layers;
        if llm_input_names.len() != expected_inputs {
            return Err(MoteError::Llm(format!(
                "Fun-ASR-Nano LLM 输入张量数量异常：期望 {} (=3+2*{}层)，实际 {}",
                expected_inputs,
                num_layers,
                llm_input_names.len()
            )));
        }

        // 校验 dtype 是否为 f32（若遇到不支持的 f16/其他精度及时返回精确信息）
        for (tag, inp) in [
            ("encoder[0]", &encoder_sess.inputs()[0]),
            ("llm.inputs_embeds", &llm_sess.inputs()[0]),
            ("llm.past_key_0", &llm_sess.inputs()[3]),
        ] {
            if let ort::value::ValueType::Tensor { ty, .. } = inp.dtype() {
                if *ty != ort::value::TensorElementType::Float32 {
                    return Err(MoteError::Llm(format!(
                        "Fun-ASR-Nano 张量 {} 的数据类型为 {:?}（当前仅支持 Float32）",
                        tag, ty
                    )));
                }
            }
        }

        // 读取 KV-Cache 形状 [B, max_total_len, kv_heads, head_dim]
        let mut max_total_len = 0usize;
        let mut kv_heads = 0usize;
        let mut head_dim = 0usize;

        if let Ok(md) = llm_sess.metadata() {
            if let Some(v) = md
                .custom("max_total_len")
                .or_else(|| md.custom("attention_mask_len"))
                .and_then(|s| s.trim().parse::<usize>().ok())
            {
                max_total_len = v;
            }
            if hidden_size == 0 {
                if let Some(v) = md.custom("hidden_size").and_then(|s| s.trim().parse::<usize>().ok()) {
                    hidden_size = v;
                }
            }
        }
        if let ort::value::ValueType::Tensor { shape, .. } = llm_sess.inputs()[3].dtype() {
            if shape.len() >= 4 {
                if max_total_len == 0 && shape[1] > 0 {
                    max_total_len = shape[1] as usize;
                }
                if shape[2] > 0 {
                    kv_heads = shape[2] as usize;
                }
                if shape[3] > 0 {
                    head_dim = shape[3] as usize;
                }
            }
        }
        if hidden_size == 0 {
            if let ort::value::ValueType::Tensor { shape, .. } = llm_sess.inputs()[0].dtype() {
                if shape.len() >= 3 && shape[2] > 0 {
                    hidden_size = shape[2] as usize;
                }
            }
        }

        if max_total_len == 0 || kv_heads == 0 || head_dim == 0 || hidden_size == 0 {
            return Err(MoteError::Llm(format!(
                "无法解析 Fun-ASR-Nano LLM 维度参数 (max_total_len={}, kv_heads={}, head_dim={}, hidden_size={})",
                max_total_len, kv_heads, head_dim, hidden_size
            )));
        }

        let fbank = FbankExtractor::new(WindowType::Hamming, false, lfr_m, lfr_n);
        let kv_elems = max_total_len
            .checked_mul(kv_heads)
            .and_then(|v| v.checked_mul(head_dim))
            .ok_or_else(|| MoteError::Llm("Fun-ASR-Nano KV-Cache 维度溢出".into()))?;
        let cache_kv: Vec<(Vec<f32>, Vec<f32>)> = (0..num_layers)
            .map(|_| (vec![0.0f32; kv_elems], vec![0.0f32; kv_elems]))
            .collect();
        let attention_mask = vec![1i64; max_total_len];

        Ok(Self {
            encoder_sess,
            embedding_sess,
            llm_sess,
            tokenizer,
            fbank,
            encoder_input_name,
            encoder_output_name,
            embedding_input_name,
            embedding_output_name,
            llm_input_names,
            llm_output_names,
            num_layers,
            max_total_len,
            kv_heads,
            head_dim,
            hidden_size,
            eos_id,
            im_end_id,
            pad_id,
            cache_kv,
            last_used_kv_len: 0,
            attention_mask,
        })
    }

    fn run_embedding(&mut self, token_ids: &[i64]) -> Result<Vec<f32>> {
        let seq_len = token_ids.len();
        let ids_tensor =
            ort::value::TensorRef::from_array_view(([1usize, seq_len], token_ids))
                .map_err(|e| MoteError::Llm(format!("构造 embedding input_ids 失败: {}", e)))?;
        let outputs = self
            .embedding_sess
            .run(vec![(
                self.embedding_input_name.as_str(),
                ort::session::SessionInputValue::from(ids_tensor),
            )])
            .map_err(|e| MoteError::Llm(format!("Fun-ASR-Nano embedding 推理失败: {}", e)))?;
        let out_val = outputs
            .get(self.embedding_output_name.as_str())
            .or_else(|| if outputs.len() > 0 { Some(&outputs[0]) } else { None })
            .ok_or_else(|| MoteError::Llm("Fun-ASR-Nano embedding 输出为空".into()))?;
        let (_, data) = out_val
            .try_extract_tensor::<f32>()
            .map_err(|e| MoteError::Llm(format!("提取 embedding 输出失败: {}", e)))?;
        Ok(data.to_vec())
    }

    fn transcribe(
        &mut self,
        samples: &[f32],
        language: &str,
        hotwords_prompt: Option<&str>,
    ) -> Result<String> {
        if samples.is_empty() {
            return Ok(String::new());
        }

        // 1. Kaldi Fbank (snip_edges = false, Hamming, *32768) + FunASR-Nano LFR
        let (t_lfr, feat_dim, lfr_data) = self.fbank.compute_funasr_nano_lfr(samples);
        if t_lfr == 0 || funasr_nano_audio_is_silent(&lfr_data) {
            return Ok(String::new());
        }

        // 2. 声学编码器前向推理 -> [1, audio_token_len, hidden_size]
        let feat_tensor =
            ort::value::TensorRef::from_array_view(([1usize, t_lfr, feat_dim], lfr_data.as_slice()))
                .map_err(|e| MoteError::Llm(format!("构造 encoder 输入张量失败: {}", e)))?;
        let enc_outputs = self
            .encoder_sess
            .run(vec![(
                self.encoder_input_name.as_str(),
                ort::session::SessionInputValue::from(feat_tensor),
            )])
            .map_err(|e| MoteError::Llm(format!("Fun-ASR-Nano encoder 推理失败: {}", e)))?;
        let enc_val = enc_outputs
            .get(self.encoder_output_name.as_str())
            .or_else(|| if enc_outputs.len() > 0 { Some(&enc_outputs[0]) } else { None })
            .ok_or_else(|| MoteError::Llm("Fun-ASR-Nano encoder 输出为空".into()))?;
        let (enc_shape, enc_slice) = enc_val
            .try_extract_tensor::<f32>()
            .map_err(|e| MoteError::Llm(format!("提取 encoder 输出失败: {}", e)))?;
        if enc_shape.len() != 3 {
            return Err(MoteError::Llm(format!(
                "Fun-ASR-Nano encoder 输出维度异常，期望 3D，实际 {:?}",
                enc_shape
            )));
        }
        let audio_token_len = enc_shape[1] as usize;
        let enc_hidden = enc_shape[2] as usize;
        if audio_token_len == 0 || enc_hidden != self.hidden_size {
            return Err(MoteError::Llm(format!(
                "Fun-ASR-Nano encoder 输出隐层不匹配: len={}, hidden={} (期望 {})",
                audio_token_len, enc_hidden, self.hidden_size
            )));
        }
        let encoder_out = enc_slice.to_vec();
        drop(enc_outputs);

        // 3. 构造 Qwen3 Chat Prompt 并编码
        let user_prompt = build_funasr_user_prompt(language, hotwords_prompt);
        let before_text = format!(
            "<|im_start|>system\n{}<|im_end|>\n<|im_start|>user\n{}",
            FUNASR_NANO_SYSTEM_PROMPT, user_prompt
        );
        let after_text = "<|im_end|>\n<|im_start|>assistant\n";

        let ids_before: Vec<i64> = self
            .tokenizer
            .encode(before_text.as_str(), false)
            .map_err(|e| MoteError::Llm(format!("Qwen3 tokenizer 编码前缀失败: {}", e)))?
            .get_ids()
            .iter()
            .map(|&id| id as i64)
            .collect();
        let ids_after: Vec<i64> = self
            .tokenizer
            .encode(after_text, false)
            .map_err(|e| MoteError::Llm(format!("Qwen3 tokenizer 编码后缀失败: {}", e)))?
            .get_ids()
            .iter()
            .map(|&id| id as i64)
            .collect();

        // 若上下文长度超过 KV-Cache 上限，截断音频占位 token 保留完整 Prompt 框架
        let max_context = self.max_total_len.saturating_sub(2);
        let prompt_len = ids_before.len() + ids_after.len();
        if prompt_len >= max_context {
            return Err(MoteError::Config(
                "热词提示词过长，已超出模型上下文上限，请精简热词后重试".into(),
            ));
        }
        let keep_audio = audio_token_len.min(max_context - prompt_len);
        let fbank_beg_idx = ids_before.len();

        let mut source_ids = Vec::with_capacity(prompt_len + keep_audio);
        source_ids.extend_from_slice(&ids_before);
        source_ids.extend(std::iter::repeat(self.pad_id).take(keep_audio));
        source_ids.extend_from_slice(&ids_after);
        let context_len = source_ids.len();

        // 4. 计算文本 Embedding 并原地注入声学 Embedding
        let mut inputs_embeds = self.run_embedding(&source_ids)?;
        let expected_embed_len = context_len * self.hidden_size;
        if inputs_embeds.len() < expected_embed_len {
            return Err(MoteError::Llm(format!(
                "Fun-ASR-Nano text_embeds 长度不足: {} < {}",
                inputs_embeds.len(),
                expected_embed_len
            )));
        }
        let inject_offset = fbank_beg_idx * self.hidden_size;
        let inject_elems = keep_audio * self.hidden_size;
        inputs_embeds[inject_offset..inject_offset + inject_elems]
            .copy_from_slice(&encoder_out[..inject_elems]);

        // 5. 复用常驻 KV-Cache（仅清零上次推理使用过的前缀区间，彻底避免每段语音重复 malloc/free 数百 MB）
        let stride_per_pos = self.kv_heads * self.head_dim;
        if self.last_used_kv_len > 0 {
            let clear_elems = self.last_used_kv_len.min(self.max_total_len) * stride_per_pos;
            for (k_buf, v_buf) in &mut self.cache_kv {
                k_buf[..clear_elems].fill(0.0);
                v_buf[..clear_elems].fill(0.0);
            }
            self.last_used_kv_len = 0;
        }

        let mut generated_ids: Vec<u32> = Vec::with_capacity(64);
        let mut valid_len = context_len;
        let mut is_first_step = true;

        for _step in 0..FUNASR_NANO_MAX_NEW_TOKENS {
            if valid_len >= self.max_total_len {
                break;
            }

            let (seq_len, pos0, mask_len, step_embeds_owned): (usize, usize, usize, Vec<f32>) =
                if is_first_step {
                    (context_len, 0, context_len, std::mem::take(&mut inputs_embeds))
                } else {
                    let Some(&last_tok) = generated_ids.last() else {
                        break;
                    };
                    let emb = self.run_embedding(&[last_tok as i64])?;
                    (1, valid_len, valid_len + 1, emb)
                };

            let cache_position: Vec<i64> = (0..seq_len).map(|i| (pos0 + i) as i64).collect();
            let mask_slice = &self.attention_mask[..mask_len];

            let embeds_ref = ort::value::TensorRef::from_array_view((
                [1usize, seq_len, self.hidden_size],
                step_embeds_owned.as_slice(),
            ))
            .map_err(|e| MoteError::Llm(format!("构造 LLM inputs_embeds 失败: {}", e)))?;
            let mask_ref =
                ort::value::TensorRef::from_array_view(([1usize, mask_len], mask_slice))
                    .map_err(|e| MoteError::Llm(format!("构造 LLM attention_mask 失败: {}", e)))?;
            let pos_ref =
                ort::value::TensorRef::from_array_view(([seq_len], cache_position.as_slice()))
                    .map_err(|e| MoteError::Llm(format!("构造 LLM cache_position 失败: {}", e)))?;

            let mut llm_inputs: Vec<(&str, ort::session::SessionInputValue<'_>)> =
                Vec::with_capacity(self.llm_input_names.len());
            llm_inputs.push((
                self.llm_input_names[0].as_str(),
                ort::session::SessionInputValue::from(embeds_ref),
            ));
            llm_inputs.push((
                self.llm_input_names[1].as_str(),
                ort::session::SessionInputValue::from(mask_ref),
            ));
            llm_inputs.push((
                self.llm_input_names[2].as_str(),
                ort::session::SessionInputValue::from(pos_ref),
            ));

            for layer in 0..self.num_layers {
                let k_ref = ort::value::TensorRef::from_array_view((
                    [1usize, self.max_total_len, self.kv_heads, self.head_dim],
                    self.cache_kv[layer].0.as_slice(),
                ))
                .map_err(|e| MoteError::Llm(format!("构造 past_key_{} 失败: {}", layer, e)))?;
                let v_ref = ort::value::TensorRef::from_array_view((
                    [1usize, self.max_total_len, self.kv_heads, self.head_dim],
                    self.cache_kv[layer].1.as_slice(),
                ))
                .map_err(|e| MoteError::Llm(format!("构造 past_value_{} 失败: {}", layer, e)))?;
                llm_inputs.push((
                    self.llm_input_names[3 + 2 * layer].as_str(),
                    ort::session::SessionInputValue::from(k_ref),
                ));
                llm_inputs.push((
                    self.llm_input_names[3 + 2 * layer + 1].as_str(),
                    ort::session::SessionInputValue::from(v_ref),
                ));
            }

            let outputs = self
                .llm_sess
                .run(llm_inputs)
                .map_err(|e| MoteError::Llm(format!("Fun-ASR-Nano LLM 推理失败: {}", e)))?;

            // 解析 logits [1, seq_len, vocab_size]，取最后一步贪婪 argmax（含长度越界校验）
            let logits_val = outputs
                .get(self.llm_output_names[0].as_str())
                .or_else(|| if outputs.len() > 0 { Some(&outputs[0]) } else { None })
                .ok_or_else(|| MoteError::Llm("Fun-ASR-Nano LLM 缺少 logits 输出".into()))?;
            let (log_shape, log_data) = logits_val
                .try_extract_tensor::<f32>()
                .map_err(|e| MoteError::Llm(format!("提取 LLM logits 失败: {}", e)))?;
            if log_shape.len() != 3 || log_shape[1] <= 0 || log_shape[2] <= 0 {
                return Err(MoteError::Llm(format!(
                    "Fun-ASR-Nano logits 形状异常: {:?}",
                    log_shape
                )));
            }
            let time_dim = log_shape[1] as usize;
            let vocab_size = log_shape[2] as usize;
            let needed = time_dim.saturating_mul(vocab_size);
            if log_data.len() < needed {
                return Err(MoteError::Llm(format!(
                    "Fun-ASR-Nano logits 数据长度不足: {} < {} ({}x{})",
                    log_data.len(),
                    needed,
                    time_dim,
                    vocab_size
                )));
            }
            let last_row = &log_data[(time_dim - 1) * vocab_size..needed];
            let mut best_id = 0usize;
            let mut best_val = f32::NEG_INFINITY;
            for (idx, &v) in last_row.iter().enumerate() {
                if v.is_finite() && v > best_val {
                    best_val = v;
                    best_id = idx;
                }
            }
            if !best_val.is_finite() {
                break;
            }

            // 直接原地将本步产生的 KV-Delta 写回 self.cache_kv（分字段借用，消除每步 28 层临时 Vec 堆分配与二次拷贝）
            let write_len = seq_len.min(self.max_total_len.saturating_sub(pos0));
            let dst_off = pos0 * stride_per_pos;
            let copy_elems = write_len * stride_per_pos;
            for layer in 0..self.num_layers {
                let k_idx = 1 + 2 * layer;
                let v_idx = 1 + 2 * layer + 1;
                let k_out = outputs
                    .get(self.llm_output_names[k_idx].as_str())
                    .or_else(|| if outputs.len() > k_idx { Some(&outputs[k_idx]) } else { None })
                    .ok_or_else(|| MoteError::Llm(format!("LLM 缺少第 {} 层 key_delta", layer)))?;
                let v_out = outputs
                    .get(self.llm_output_names[v_idx].as_str())
                    .or_else(|| if outputs.len() > v_idx { Some(&outputs[v_idx]) } else { None })
                    .ok_or_else(|| MoteError::Llm(format!("LLM 缺少第 {} 层 value_delta", layer)))?;
                let (_, kd) = k_out
                    .try_extract_tensor::<f32>()
                    .map_err(|e| MoteError::Llm(format!("提取 key_delta_{} 失败: {}", layer, e)))?;
                let (_, vd) = v_out
                    .try_extract_tensor::<f32>()
                    .map_err(|e| MoteError::Llm(format!("提取 value_delta_{} 失败: {}", layer, e)))?;
                let k_len = copy_elems
                    .min(kd.len())
                    .min(self.cache_kv[layer].0.len().saturating_sub(dst_off));
                self.cache_kv[layer].0[dst_off..dst_off + k_len].copy_from_slice(&kd[..k_len]);
                let v_len = copy_elems
                    .min(vd.len())
                    .min(self.cache_kv[layer].1.len().saturating_sub(dst_off));
                self.cache_kv[layer].1[dst_off..dst_off + v_len].copy_from_slice(&vd[..v_len]);
            }
            drop(outputs);
            self.last_used_kv_len = self.last_used_kv_len.max(pos0 + write_len);

            let next_id = best_id as i64;
            if next_id == self.eos_id || next_id == self.im_end_id {
                break;
            }
            generated_ids.push(best_id as u32);

            // 防止噪声音频触发无限重复解码
            if has_degenerate_repetition(&generated_ids) {
                break;
            }

            if is_first_step {
                is_first_step = false;
            } else {
                valid_len += 1;
            }
        }

        let decoded = self
            .tokenizer
            .decode(&generated_ids, true)
            .map_err(|e| MoteError::Llm(format!("Qwen3 tokenizer 解码失败: {}", e)))?;
        Ok(decoded.trim().to_string())
    }
}

#[cfg(feature = "local-onnx")]
fn has_degenerate_repetition(ids: &[u32]) -> bool {
    let n = ids.len();
    if n >= 12 && ids[n - 12..].iter().all(|&x| x == ids[n - 1]) {
        return true;
    }
    for gram in 2..=6 {
        if n >= gram * 4 {
            let tail = &ids[n - gram..];
            if &ids[n - 2 * gram..n - gram] == tail
                && &ids[n - 3 * gram..n - 2 * gram] == tail
                && &ids[n - 4 * gram..n - 3 * gram] == tail
            {
                return true;
            }
        }
    }
    false
}

/// 生成 1 秒合法 16kHz 语音模拟波形（多频谐波+柔和包络，非全零静音），用于冷启动自检与云端连通性测试
pub fn generate_smoke_test_pcm_16k() -> Vec<f32> {
    (0..ASR_SAMPLE_RATE)
        .map(|i| {
            let t = i as f32 / ASR_SAMPLE_RATE as f32;
            let env = (std::f32::consts::PI * t).sin().powf(0.6);
            let wave = 0.6 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
                + 0.3 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
                + 0.1 * (2.0 * std::f32::consts::PI * 880.0 * t).sin();
            0.12 * env * wave
        })
        .collect()
}

/// 将 16kHz f32 mono PCM 编码为标准 16-bit PCM WAV 字节流（供第三方云端 ASR API 上传）
pub fn encode_pcm16k_to_wav_bytes(samples: &[f32]) -> Result<Vec<u8>> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: ASR_SAMPLE_RATE as u32,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = Cursor::new(Vec::with_capacity(samples.len() * 2 + 44));
    {
        let mut writer = hound::WavWriter::new(&mut cursor, spec)
            .map_err(|e| MoteError::Llm(format!("初始化内存 WAV 编码器失败: {}", e)))?;
        for &s in samples {
            let clamped = s.clamp(-1.0, 1.0);
            let sample_i16 = (clamped * i16::MAX as f32).round() as i16;
            writer
                .write_sample(sample_i16)
                .map_err(|e| MoteError::Llm(format!("写入内存 WAV 采样失败: {}", e)))?;
        }
        writer
            .finalize()
            .map_err(|e| MoteError::Llm(format!("封装内存 WAV 失败: {}", e)))?;
    }
    Ok(cursor.into_inner())
}

/// 规范化 OpenAI 兼容语音转写接口地址：自动补齐 `/v1/audio/transcriptions`
pub fn normalize_asr_transcriptions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/audio/transcriptions") {
        return trimmed.to_string();
    }
    if trimmed.ends_with("/v1") || trimmed.contains("/v1/") {
        format!("{}/audio/transcriptions", trimmed)
    } else {
        format!("{}/v1/audio/transcriptions", trimmed)
    }
}

/// 构造标准 `multipart/form-data` 请求体（携带 WAV 音频文件、模型名、可选语言和热词提示）
pub fn build_multipart_transcription_body(
    boundary: &str,
    wav_bytes: &[u8],
    model: &str,
    language: Option<&str>,
    prompt: Option<&str>,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);

    // file 字段
    body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n",
    );
    body.extend_from_slice(b"Content-Type: audio/wav\r\n\r\n");
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(b"\r\n");

    // model 字段
    body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"model\"\r\n\r\n");
    body.extend_from_slice(model.trim().as_bytes());
    body.extend_from_slice(b"\r\n");

    // language 字段（非 auto 时携带）
    if let Some(lang) = language.map(str::trim).filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("auto")) {
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        body.extend_from_slice(b"Content-Disposition: form-data; name=\"language\"\r\n\r\n");
        body.extend_from_slice(lang.as_bytes());
        body.extend_from_slice(b"\r\n");
    }

    // prompt 字段（热词/术语上下文提示）
    if let Some(p) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
        body.extend_from_slice(format!("--{}\r\n", boundary).as_bytes());
        body.extend_from_slice(b"Content-Disposition: form-data; name=\"prompt\"\r\n\r\n");
        body.extend_from_slice(p.as_bytes());
        body.extend_from_slice(b"\r\n");
    }

    body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());
    body
}

/// 解析 OpenAI 兼容 `/audio/transcriptions` 响应（兼容 `{ "text": "..." }` JSON 与纯文本）
pub fn parse_transcription_response(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(text) = val.get("text").and_then(|v| v.as_str()) {
            return text.trim().to_string();
        }
        if let Some(text) = val.get("transcript").and_then(|v| v.as_str()) {
            return text.trim().to_string();
        }
    }
    trimmed.to_string()
}

/// 第三方 OpenAI 兼容云端 ASR 客户端（支持 OpenAI / 硅基流动 / Groq / 自建兼容网关；内置连接池与指数退避重试）
#[derive(Debug, Clone)]
pub struct RemoteAsrClient {
    endpoint: String,
    api_key: Option<String>,
    model: String,
    prompt: Option<String>,
    agent: ureq::Agent,
}

impl RemoteAsrClient {
    pub fn new(
        base_url: String,
        api_key: Option<String>,
        model: String,
        prompt: Option<String>,
    ) -> Result<Self> {
        let base_trimmed = base_url.trim();
        let model_trimmed = model.trim();
        if base_trimmed.is_empty() {
            return Err(MoteError::Config("请先配置云端 ASR 接口地址（Base URL）".into()));
        }
        if model_trimmed.is_empty() {
            return Err(MoteError::Config("请先配置云端 ASR 模型名称".into()));
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .build();
        Ok(Self {
            endpoint: normalize_asr_transcriptions_url(base_trimmed),
            api_key: api_key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()),
            model: model_trimmed.to_string(),
            prompt: prompt.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()),
            agent,
        })
    }

    pub fn from_config(cfg: &GlobalConfig) -> Result<Self> {
        let base_url = cfg
            .asr_api_base_url
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| MoteError::Config("未配置云端 ASR Base URL，请前往设置页填写".into()))?;
        let model = cfg
            .asr_api_model
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| MoteError::Config("未配置云端 ASR 模型名，请前往设置页填写".into()))?;
        Self::new(base_url, cfg.asr_api_key.clone(), model, cfg.asr_api_prompt.clone())
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// 将 16kHz f32 mono PCM 编码为 WAV 并以 `multipart/form-data` 提交至云端转写接口（复用连接池 + 429/5xx 指数退避重试）
    pub fn transcribe_pcm_16k(&self, samples: &[f32], language: &str) -> Result<String> {
        self.transcribe_pcm_16k_cancellable(samples, language, None)
    }

    /// 可协作取消版本：每次 HTTP 请求、重试前及 100ms 步进退避期间都会检查 `cancel_flag`
    pub fn transcribe_pcm_16k_cancellable(
        &self,
        samples: &[f32],
        language: &str,
        cancel_flag: Option<&AtomicBool>,
    ) -> Result<String> {
        let is_cancelled = || {
            cancel_flag
                .map(|flag| flag.load(Ordering::Acquire))
                .unwrap_or(false)
        };
        let sleep_cancellable = |delay: Duration| -> Result<()> {
            let step = Duration::from_millis(100);
            let mut remaining = delay;
            while !remaining.is_zero() {
                if is_cancelled() {
                    return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                }
                let slice = remaining.min(step);
                thread::sleep(slice);
                remaining = remaining.saturating_sub(slice);
            }
            if is_cancelled() {
                return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
            }
            Ok(())
        };

        if is_cancelled() {
            return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
        }
        if samples.is_empty() {
            return Ok(String::new());
        }
        let wav_bytes = encode_pcm16k_to_wav_bytes(samples)?;
        let boundary = format!("----MoteAsrBoundary{:016x}", rand::random::<u64>());
        let payload = build_multipart_transcription_body(
            &boundary,
            &wav_bytes,
            &self.model,
            Some(language),
            self.prompt.as_deref(),
        );
        let content_type = format!("multipart/form-data; boundary={}", boundary);
        const MAX_ATTEMPTS: u32 = 3;

        for attempt in 0..MAX_ATTEMPTS {
            if is_cancelled() {
                return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
            }
            let mut req = self
                .agent
                .post(&self.endpoint)
                .timeout(Duration::from_secs(90))
                .set("Content-Type", &content_type)
                .set("Accept", "application/json, text/plain");

            if let Some(ref key) = self.api_key {
                req = req.set("Authorization", &format!("Bearer {}", key));
            }

            match req.send_bytes(&payload) {
                Ok(resp) => {
                    if is_cancelled() {
                        return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                    }
                    let text = resp
                        .into_string()
                        .map_err(|e| MoteError::Llm(format!("读取云端 ASR 响应失败: {}", e)))?;
                    return Ok(parse_transcription_response(&text));
                }
                Err(ureq::Error::Status(code, resp))
                    if matches!(code, 408 | 429 | 500 | 502 | 503 | 504)
                        && attempt + 1 < MAX_ATTEMPTS =>
                {
                    if is_cancelled() {
                        return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                    }
                    let retry_after = resp
                        .header("Retry-After")
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .map(|s| Duration::from_secs(s.clamp(1, 5)));
                    let delay = retry_after
                        .unwrap_or_else(|| Duration::from_millis(300 * (1u64 << attempt)));
                    sleep_cancellable(delay)?;
                }
                Err(ureq::Error::Transport(_)) if attempt + 1 < MAX_ATTEMPTS => {
                    if is_cancelled() {
                        return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                    }
                    sleep_cancellable(Duration::from_millis(300 * (1u64 << attempt)))?;
                }
                Err(ureq::Error::Status(code, resp)) => {
                    if is_cancelled() {
                        return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                    }
                    let err_body = resp.into_string().unwrap_or_default();
                    let preview: String = err_body.trim().chars().take(240).collect();
                    return Err(MoteError::Llm(format!(
                        "云端 ASR 接口返回 HTTP {}：{}",
                        code,
                        if preview.is_empty() { "无详细信息" } else { &preview }
                    )));
                }
                Err(ureq::Error::Transport(t)) => {
                    if is_cancelled() {
                        return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                    }
                    return Err(MoteError::Llm(format!(
                        "连接云端 ASR 接口失败 ({}): {}",
                        self.endpoint, t
                    )));
                }
            }
        }
        unreachable!()
    }

    /// 发送 1 秒合成测试音频校验云端 ASR 接口连通性、鉴权与模型可用性
    pub fn test_connection(&self) -> Result<AsrConnectionTestResult> {
        let start = Instant::now();
        let probe_pcm = generate_smoke_test_pcm_16k();
        match self.transcribe_pcm_16k(&probe_pcm, "auto") {
            Ok(sample) => {
                let latency_ms = start.elapsed().as_millis() as u64;
                Ok(AsrConnectionTestResult {
                    ok: true,
                    latency_ms,
                    model: self.model.clone(),
                    endpoint: self.endpoint.clone(),
                    message: if sample.is_empty() {
                        format!("连接成功，接口响应正常（耗时 {} ms）", latency_ms)
                    } else {
                        format!("连接成功，返回内容：{}（耗时 {} ms）", sample, latency_ms)
                    },
                })
            }
            Err(e) => {
                let latency_ms = start.elapsed().as_millis() as u64;
                Ok(AsrConnectionTestResult {
                    ok: false,
                    latency_ms,
                    model: self.model.clone(),
                    endpoint: self.endpoint.clone(),
                    message: e.to_string(),
                })
            }
        }
    }
}

#[cfg(feature = "local-onnx")]
enum LoadedAsrEngine {
    SenseVoice(SenseVoiceEngine),
    FunAsrNano(FunAsrNanoEngine),
}

#[cfg(feature = "local-onnx")]
impl LoadedAsrEngine {
    fn preset(&self) -> AsrPreset {
        match self {
            LoadedAsrEngine::SenseVoice(_) => AsrPreset::SenseVoiceSmallInt8,
            LoadedAsrEngine::FunAsrNano(_) => AsrPreset::FunAsrNano2512Int8,
        }
    }
}

struct AsrRuntimeState {
    #[cfg(feature = "local-onnx")]
    engine: Option<LoadedAsrEngine>,
    #[cfg(not(feature = "local-onnx"))]
    engine: Option<()>,
    last_used: Option<Instant>,
    idle_timeout: Duration,
}

/// 纯 Rust 语音识别管理器（三档可切换架构）：
/// 支持本地轻量 SenseVoice-Small (INT8)、本地高精度 Fun-ASR-Nano-2512 (INT8) 与第三方 OpenAI 兼容云端 API，
/// 内置 macOS 硬件预检、下载后冷启动自检、60 秒空闲自动卸载与双轨 WAV 重转。
#[derive(Clone)]
pub struct LocalAsrManager {
    cache_root: PathBuf,
    hf_endpoint: Option<String>,
    preset: AsrPreset,
    runtime: Arc<Mutex<AsrRuntimeState>>,
}

impl LocalAsrManager {
    pub fn new(cache_root: PathBuf, hf_endpoint: Option<String>, preset: AsrPreset) -> Self {
        Self::with_idle_timeout(cache_root, hf_endpoint, preset, DEFAULT_IDLE_UNLOAD_TIMEOUT)
    }

    pub fn with_idle_timeout(
        cache_root: PathBuf,
        hf_endpoint: Option<String>,
        preset: AsrPreset,
        idle_timeout: Duration,
    ) -> Self {
        let runtime = Arc::new(Mutex::new(AsrRuntimeState {
            engine: None,
            last_used: None,
            idle_timeout,
        }));

        // 后台弱引用守护线程：60s 空闲自动释放本地 ONNX 会话内存，实例 Drop 后自动退出
        let weak_rt = Arc::downgrade(&runtime);
        let check_interval = (idle_timeout / 2)
            .max(Duration::from_millis(50))
            .min(Duration::from_secs(5));
        let _ = thread::Builder::new()
            .name("mote-asr-idle-reaper".to_string())
            .spawn(move || loop {
                thread::sleep(check_interval);
                let Some(strong) = weak_rt.upgrade() else {
                    break;
                };
                let dropped = if let Ok(mut guard) = strong.lock() {
                    if let Some(last) = guard.last_used {
                        if guard.engine.is_some() && last.elapsed() >= guard.idle_timeout {
                            guard.engine.take()
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(old_engine) = dropped {
                    drop(old_engine);
                    crate::storage::release_unused_heap_memory();
                }
            });

        Self {
            cache_root,
            hf_endpoint: hf_endpoint
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty()),
            preset,
            runtime,
        }
    }

    pub fn from_config(cfg: &GlobalConfig) -> Self {
        Self::new(
            models_cache_dir(),
            cfg.hf_endpoint.clone(),
            cfg.asr_preset,
        )
    }

    pub fn preset_model_dir(&self, preset: AsrPreset) -> PathBuf {
        match preset {
            AsrPreset::SenseVoiceSmallInt8 => self.cache_root.join(SENSEVOICE_CACHE_SUBDIR),
            AsrPreset::FunAsrNano2512Int8 => self.cache_root.join(FUNASR_NANO_CACHE_SUBDIR),
            AsrPreset::RemoteApi | AsrPreset::Disabled => self.cache_root.clone(),
        }
    }

    pub fn model_dir(&self) -> PathBuf {
        let target = match self.preset {
            AsrPreset::FunAsrNano2512Int8 => AsrPreset::FunAsrNano2512Int8,
            _ => AsrPreset::SenseVoiceSmallInt8,
        };
        self.preset_model_dir(target)
    }

    /// 查找本地任意已就绪的 Silero VAD 模型路径（优先当前档位，再复用其他本地档位或根目录）
    pub fn vad_model_path(&self) -> PathBuf {
        let primary = self.model_dir().join(SILERO_VAD_LOCAL_NAME);
        if primary.exists() {
            return primary;
        }
        let candidates = [
            self.cache_root.join(SENSEVOICE_CACHE_SUBDIR).join(SILERO_VAD_LOCAL_NAME),
            self.cache_root.join(FUNASR_NANO_CACHE_SUBDIR).join(SILERO_VAD_LOCAL_NAME),
            self.cache_root.join(SILERO_VAD_LOCAL_NAME),
        ];
        for cand in candidates {
            if cand.exists() {
                return cand;
            }
        }
        primary
    }

    pub fn effective_hf_endpoint(&self) -> String {
        if let Some(ref ep) = self.hf_endpoint {
            return ep.clone();
        }
        if let Ok(env_ep) = env::var("HF_ENDPOINT") {
            let trimmed = env_ep.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        DEFAULT_HF_ENDPOINT.to_string()
    }

    pub fn build_download_url(&self, repo_id: &str, remote_path: &str) -> String {
        format!(
            "{}/{}/resolve/main/{}",
            self.effective_hf_endpoint().trim_end_matches('/'),
            repo_id.trim_matches('/'),
            remote_path.trim_start_matches('/')
        )
    }

    pub fn is_loaded(&self) -> bool {
        self.runtime
            .lock()
            .map(|g| g.engine.is_some())
            .unwrap_or(false)
    }

    pub fn is_preset_loaded(&self, preset: AsrPreset) -> bool {
        #[cfg(feature = "local-onnx")]
        {
            self.runtime
                .lock()
                .map(|g| g.engine.as_ref().map(|e| e.preset()) == Some(preset))
                .unwrap_or(false)
        }
        #[cfg(not(feature = "local-onnx"))]
        {
            let _ = preset;
            false
        }
    }

    pub fn unload_if_idle(&self) -> bool {
        let dropped = if let Ok(mut guard) = self.runtime.lock() {
            if let Some(last) = guard.last_used {
                if guard.engine.is_some() && last.elapsed() >= guard.idle_timeout {
                    guard.engine.take()
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(old_engine) = dropped {
            drop(old_engine);
            crate::storage::release_unused_heap_memory();
            true
        } else {
            false
        }
    }

    pub fn force_unload(&self) {
        let dropped = if let Ok(mut guard) = self.runtime.lock() {
            guard.engine.take()
        } else {
            None
        };
        if let Some(old_engine) = dropped {
            drop(old_engine);
            crate::storage::release_unused_heap_memory();
        }
    }

    /// 采集本机硬件摘要并评估指定 ASR 档位的下载与运行建议
    pub fn hardware_check_for_preset(
        &self,
        preset: AsrPreset,
    ) -> (SystemHardwareSummary, AsrHardwareCheck) {
        let hw = detect_system_hardware(&self.cache_root);
        let check = evaluate_hardware_for_preset(preset, &hw);
        (hw, check)
    }

    fn inspect_preset_files(&self, preset: AsrPreset) -> (bool, Option<u64>, Vec<ModelFileSpec>) {
        let model_dir = self.preset_model_dir(preset);
        let remote_files = preset_remote_files(preset);
        let files: Vec<ModelFileSpec> = remote_files.iter().map(|f| f.spec.clone()).collect();
        if files.is_empty() {
            return (false, None, files);
        }

        let mut all_required_ok = true;
        let mut total_size = 0u64;
        let mut any_exists = false;
        for f in &files {
            let p = model_dir.join(&f.local_name);
            match fs::metadata(&p) {
                Ok(m) if m.is_file() && m.len() > 0 => {
                    total_size += m.len();
                    any_exists = true;
                }
                _ => {
                    if f.required {
                        all_required_ok = false;
                    }
                }
            }
        }

        (
            all_required_ok,
            if any_exists { Some(total_size) } else { None },
            files,
        )
    }

    /// 返回指定档位的完整模型状态
    pub fn status_for_preset(&self, preset: AsrPreset) -> AsrModelStatus {
        let model_dir = self.preset_model_dir(preset);
        let (display_name, _, approx_size_mb, _) = preset_meta(preset);
        let (downloaded, local_size_bytes, files) = self.inspect_preset_files(preset);
        AsrModelStatus {
            downloaded,
            preset,
            display_name: display_name.to_string(),
            approx_size_mb,
            local_size_bytes,
            cache_dir: model_dir,
            files,
            onnx_compiled: cfg!(feature = "local-onnx"),
            loaded: self.is_preset_loaded(preset),
        }
    }

    /// 返回当前配置档位的就绪状态（向后兼容旧接口）
    pub fn status(&self) -> AsrModelStatus {
        self.status_for_preset(self.preset)
    }

    pub fn is_downloaded(&self) -> bool {
        self.status().downloaded
    }

    pub fn is_preset_downloaded(&self, preset: AsrPreset) -> bool {
        self.status_for_preset(preset).downloaded
    }

    /// 返回多档位完整快照（供桌面端设置页与 CLI 硬件预检展示）
    pub fn presets_snapshot(&self, cfg: &GlobalConfig) -> AsrPresetsSnapshot {
        let hardware = detect_system_hardware(&self.cache_root);
        let remote_configured = cfg.has_remote_asr_config();
        let onnx_compiled = cfg!(feature = "local-onnx");

        let mut presets = Vec::with_capacity(3);
        for preset in [
            AsrPreset::SenseVoiceSmallInt8,
            AsrPreset::FunAsrNano2512Int8,
            AsrPreset::RemoteApi,
        ] {
            let (display_name, badge, approx_size_mb, description) = preset_meta(preset);
            let (downloaded, local_size_bytes, files) = if preset == AsrPreset::RemoteApi {
                (remote_configured, None, Vec::new())
            } else {
                self.inspect_preset_files(preset)
            };
            let hardware_check = evaluate_hardware_for_preset(preset, &hardware);
            presets.push(AsrPresetInfo {
                preset,
                display_name: display_name.to_string(),
                badge: badge.to_string(),
                approx_size_mb,
                description: description.to_string(),
                downloaded,
                local_size_bytes,
                loaded: self.is_preset_loaded(preset),
                cache_dir: self.preset_model_dir(preset),
                files,
                hardware_check,
            });
        }

        AsrPresetsSnapshot {
            active_preset: cfg.asr_preset,
            presets,
            hardware,
            remote_configured,
            cache_dir: self.cache_root.clone(),
            hf_endpoint: self.effective_hf_endpoint(),
            onnx_compiled,
        }
    }

    /// 流式下载指定本地 ASR 档位模型（原子落盘、自动复用已有 silero_vad.onnx、断点跳过与进度回调）
    pub fn download_preset_with_progress<F>(
        &self,
        preset: AsrPreset,
        mut on_progress: F,
    ) -> Result<AsrModelStatus>
    where
        F: FnMut(AsrDownloadProgress),
    {
        if matches!(preset, AsrPreset::Disabled | AsrPreset::RemoteApi) {
            return Ok(self.status_for_preset(preset));
        }

        let model_dir = self.preset_model_dir(preset);
        fs::create_dir_all(&model_dir)?;

        let remote_files = preset_remote_files(preset);
        let total_files = remote_files.len();
        let estimated_total = preset_estimated_bytes(preset).max(1);
        let mut cumulative_downloaded: u64 = 0;

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(Duration::from_secs(300))
            .build();

        for (idx, rf) in remote_files.iter().enumerate() {
            let dest_path = model_dir.join(&rf.spec.local_name);

            // 若是共享的 silero_vad.onnx 且其他本地档位已有完整缓存，原子拷贝复用（防半截文件损坏）
            if rf.spec.local_name == SILERO_VAD_LOCAL_NAME && !dest_path.exists() {
                let existing_vad = self.vad_model_path();
                if existing_vad != dest_path && existing_vad.exists() {
                    if let Ok(meta) = fs::metadata(&existing_vad) {
                        if meta.is_file() && meta.len() > 0 {
                            let tmp_copy = model_dir.join(format!(
                                ".{}.copy.part",
                                rf.spec.local_name
                            ));
                            let copied_ok = (|| -> std::io::Result<()> {
                                let mut src = File::open(&existing_vad)?;
                                let mut dst = File::create(&tmp_copy)?;
                                std::io::copy(&mut src, &mut dst)?;
                                dst.sync_all()?;
                                fs::rename(&tmp_copy, &dest_path)?;
                                Ok(())
                            })();
                            if copied_ok.is_err() {
                                let _ = fs::remove_file(&tmp_copy);
                            }
                        }
                    }
                }
            }

            if let Ok(meta) = fs::metadata(&dest_path) {
                if meta.is_file() && meta.len() > 0 {
                    cumulative_downloaded += meta.len();
                    let denom = estimated_total.max(cumulative_downloaded).max(1);
                    on_progress(AsrDownloadProgress {
                        preset,
                        stage: "downloading".into(),
                        file_name: rf.spec.local_name.clone(),
                        file_index: idx + 1,
                        total_files,
                        downloaded_bytes: cumulative_downloaded,
                        total_bytes: denom,
                        percent: ((cumulative_downloaded as f64 / denom as f64) * 100.0).min(99.0),
                        message: Some(format!("已存在缓存，跳过 {}", rf.spec.local_name)),
                    });
                    continue;
                }
            }

            let url = self.build_download_url(rf.repo_id, &rf.spec.remote_path);
            let mut resp_opt = None;
            let mut last_err = None;
            for attempt in 0..3u32 {
                match agent.get(&url).call() {
                    Ok(r) => {
                        resp_opt = Some(r);
                        last_err = None;
                        break;
                    }
                    Err(e) => {
                        let retryable = match &e {
                            ureq::Error::Status(code, _) => {
                                *code == 429 || (500..=599).contains(code)
                            }
                            ureq::Error::Transport(_) => true,
                        };
                        last_err = Some(e);
                        if retryable && attempt < 2 {
                            thread::sleep(Duration::from_millis(300 * (1u64 << attempt)));
                            continue;
                        }
                        break;
                    }
                }
            }
            let resp = match resp_opt {
                Some(r) => r,
                None => {
                    let e = last_err.unwrap();
                    let msg = format!(
                        "下载离线语音模型文件 {} 失败 ({}): {}（可在设置中切换国内镜像 https://hf-mirror.com）",
                        rf.spec.local_name, url, e
                    );
                    on_progress(AsrDownloadProgress {
                        preset,
                        stage: "error".into(),
                        file_name: rf.spec.local_name.clone(),
                        file_index: idx + 1,
                        total_files,
                        downloaded_bytes: cumulative_downloaded,
                        total_bytes: estimated_total.max(cumulative_downloaded),
                        percent: 0.0,
                        message: Some(msg.clone()),
                    });
                    return Err(MoteError::Llm(msg));
                }
            };

            let content_len = resp
                .header("Content-Length")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let target_total = if content_len > 0 {
                (cumulative_downloaded + content_len).max(estimated_total)
            } else {
                estimated_total
            };

            let tmp_path = model_dir.join(format!(".{}.part", rf.spec.local_name));
            let mut reader = resp.into_reader();
            let mut out = File::create(&tmp_path)?;
            let mut buf = [0u8; 64 * 1024];
            let mut last_emit = Instant::now() - Duration::from_secs(1);
            let mut file_written: u64 = 0;

            let copy_res: std::io::Result<()> = (|| {
                loop {
                    let n = reader.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n])?;
                    file_written += n as u64;
                    cumulative_downloaded += n as u64;

                    if last_emit.elapsed() >= Duration::from_millis(120) {
                        last_emit = Instant::now();
                        let denom = target_total.max(cumulative_downloaded).max(1);
                        let pct = ((cumulative_downloaded as f64 / denom as f64) * 100.0).min(99.0);
                        on_progress(AsrDownloadProgress {
                            preset,
                            stage: "downloading".into(),
                            file_name: rf.spec.local_name.clone(),
                            file_index: idx + 1,
                            total_files,
                            downloaded_bytes: cumulative_downloaded,
                            total_bytes: denom,
                            percent: pct,
                            message: None,
                        });
                    }
                }
                out.sync_all()?;
                Ok(())
            })();

            if let Err(e) = copy_res {
                let _ = fs::remove_file(&tmp_path);
                let msg = format!("写入模型文件 {} 失败: {}", rf.spec.local_name, e);
                on_progress(AsrDownloadProgress {
                    preset,
                    stage: "error".into(),
                    file_name: rf.spec.local_name.clone(),
                    file_index: idx + 1,
                    total_files,
                    downloaded_bytes: cumulative_downloaded,
                    total_bytes: target_total.max(cumulative_downloaded),
                    percent: 0.0,
                    message: Some(msg),
                });
                return Err(e.into());
            }

            if file_written == 0 || (content_len > 0 && file_written != content_len) {
                let _ = fs::remove_file(&tmp_path);
                let msg = format!(
                    "离线语音模型文件 {} 下载不完整（实际 {} 字节，期望 {} 字节），已清理损坏临时文件，请重试",
                    rf.spec.local_name, file_written, content_len
                );
                on_progress(AsrDownloadProgress {
                    preset,
                    stage: "error".into(),
                    file_name: rf.spec.local_name.clone(),
                    file_index: idx + 1,
                    total_files,
                    downloaded_bytes: cumulative_downloaded,
                    total_bytes: target_total.max(cumulative_downloaded),
                    percent: 0.0,
                    message: Some(msg.clone()),
                });
                return Err(MoteError::Llm(msg));
            }

            fs::rename(&tmp_path, &dest_path)?;

            let denom = target_total.max(cumulative_downloaded).max(1);
            on_progress(AsrDownloadProgress {
                preset,
                stage: "downloading".into(),
                file_name: rf.spec.local_name.clone(),
                file_index: idx + 1,
                total_files,
                downloaded_bytes: cumulative_downloaded,
                total_bytes: denom,
                percent: ((cumulative_downloaded as f64 / denom as f64) * 100.0).min(99.0),
                message: Some(format!("已下载 {}", rf.spec.local_name)),
            });
        }

        let refreshed = self.status_for_preset(preset);
        if !refreshed.downloaded {
            return Err(MoteError::Llm(
                "离线语音模型下载完成但校验缺失必需文件，请重试".into(),
            ));
        }

        let final_size = refreshed.local_size_bytes.unwrap_or(cumulative_downloaded);
        on_progress(AsrDownloadProgress {
            preset,
            stage: "completed".into(),
            file_name: String::new(),
            file_index: total_files,
            total_files,
            downloaded_bytes: final_size,
            total_bytes: final_size,
            percent: 100.0,
            message: Some("离线语音模型已就绪".into()),
        });

        Ok(refreshed)
    }

    /// 流式下载当前配置档位模型（向后兼容旧接口）
    pub fn download_with_progress<F>(&self, on_progress: F) -> Result<AsrModelStatus>
    where
        F: FnMut(AsrDownloadProgress),
    {
        self.download_preset_with_progress(self.preset, on_progress)
    }

    /// 清理指定本地 ASR 档位的磁盘缓存并在需要时卸载对应内存会话
    pub fn delete_preset_cache(&self, preset: AsrPreset) -> Result<()> {
        if matches!(preset, AsrPreset::Disabled | AsrPreset::RemoteApi) {
            return Ok(());
        }
        if self.is_preset_loaded(preset) {
            self.force_unload();
        }
        let dir = self.preset_model_dir(preset);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    /// 清理当前配置档位的磁盘缓存并返回释放字节数（向后兼容旧接口）
    pub fn delete_cache(&self) -> Result<u64> {
        let st = self.status();
        let freed = st.local_size_bytes.unwrap_or(0);
        self.delete_preset_cache(self.preset)?;
        Ok(freed)
    }

    /// 创建独立的流式 VAD 检测器：若已下载 `silero_vad.onnx` 则加载神经网络 VAD，
    /// 否则自动回退至纯 Rust 轻量能量阈值 VAD（确保纯云端 API 模式零模型下载也能直接开录）。
    pub fn create_vad_stream(&self) -> Result<SileroVadStream> {
        self.create_vad_stream_with_config(VadConfig::default())
    }

    pub fn create_vad_stream_with_config(&self, config: VadConfig) -> Result<SileroVadStream> {
        #[cfg(feature = "local-onnx")]
        {
            let vad_path = self.vad_model_path();
            if vad_path.exists() {
                if let Ok(stream) = SileroVadStream::from_onnx_file(&vad_path, config) {
                    return Ok(stream);
                }
            }
            Ok(SileroVadStream::energy_fallback(0.015, config))
        }
        #[cfg(not(feature = "local-onnx"))]
        {
            Ok(SileroVadStream::energy_fallback(0.015, config))
        }
    }

    /// 主动预热并加载指定本地 ASR 档位 ONNX 会话（切换档位时自动卸载旧档位避免内存叠加）
    pub fn warmup_preset(&self, preset: AsrPreset) -> Result<()> {
        match preset {
            AsrPreset::Disabled => {
                return Err(MoteError::Config("语音识别已在配置中停用".into()));
            }
            AsrPreset::RemoteApi => return Ok(()),
            AsrPreset::SenseVoiceSmallInt8 | AsrPreset::FunAsrNano2512Int8 => {}
        }

        #[cfg(feature = "local-onnx")]
        {
            let mut guard = self
                .runtime
                .lock()
                .map_err(|_| MoteError::Llm("ASR 引擎锁异常".into()))?;
            let need_load = guard.engine.as_ref().map(|e| e.preset()) != Some(preset);
            if need_load {
                // 先释放旧引擎内存并归还空闲堆页再加载新档位，避免双份模型常驻峰值叠加
                if let Some(old_engine) = guard.engine.take() {
                    drop(old_engine);
                    crate::storage::release_unused_heap_memory();
                }
                let dir = self.preset_model_dir(preset);
                let loaded = match preset {
                    AsrPreset::SenseVoiceSmallInt8 => {
                        LoadedAsrEngine::SenseVoice(SenseVoiceEngine::load(&dir)?)
                    }
                    AsrPreset::FunAsrNano2512Int8 => {
                        LoadedAsrEngine::FunAsrNano(FunAsrNanoEngine::load(&dir)?)
                    }
                    AsrPreset::RemoteApi | AsrPreset::Disabled => unreachable!(),
                };
                guard.engine = Some(loaded);
            }
            guard.last_used = Some(Instant::now());
            Ok(())
        }
        #[cfg(not(feature = "local-onnx"))]
        {
            Err(MoteError::Config(
                "当前构建未启用 local-onnx 特性，无法加载本地离线语音模型".into(),
            ))
        }
    }

    /// 预热当前配置档位（向后兼容旧接口）
    pub fn warmup(&self) -> Result<()> {
        self.warmup_preset(self.preset)
    }

    /// 对指定本地 ASR 档位执行冷启动自检：先强制卸载内存，再加载模型并对 1 秒合成音频做真实推理，返回耗时与 RTF
    pub fn smoke_test_preset(&self, preset: AsrPreset) -> Result<AsrSmokeTestResult> {
        if matches!(preset, AsrPreset::Disabled | AsrPreset::RemoteApi) {
            return Ok(AsrSmokeTestResult {
                ok: false,
                preset,
                load_ms: 0,
                infer_ms: 0,
                rtf: 0.0,
                sample_text: String::new(),
                message: "仅本地离线模型支持冷启动自检".into(),
            });
        }

        self.force_unload();
        let load_start = Instant::now();
        if let Err(e) = self.warmup_preset(preset) {
            let load_ms = load_start.elapsed().as_millis() as u64;
            return Ok(AsrSmokeTestResult {
                ok: false,
                preset,
                load_ms,
                infer_ms: 0,
                rtf: 0.0,
                sample_text: String::new(),
                message: format!("冷启动加载失败：{}", e),
            });
        }
        let load_ms = load_start.elapsed().as_millis() as u64;

        let probe_pcm = generate_smoke_test_pcm_16k();
        let cfg = GlobalConfig::default();
        let infer_start = Instant::now();
        match self.transcribe_pcm_16k_for_preset(&probe_pcm, "auto", preset, &cfg) {
            Ok(sample_text) => {
                let infer_ms = infer_start.elapsed().as_millis() as u64;
                let rtf = ((infer_ms as f64 / 1000.0) * 1000.0).round() / 1000.0;
                Ok(AsrSmokeTestResult {
                    ok: true,
                    preset,
                    load_ms,
                    infer_ms,
                    rtf,
                    sample_text,
                    message: format!(
                        "自检通过：冷加载 {} ms，1 秒测试推理 {} ms（RTF {:.3}）",
                        load_ms, infer_ms, rtf
                    ),
                })
            }
            Err(e) => {
                let infer_ms = infer_start.elapsed().as_millis() as u64;
                Ok(AsrSmokeTestResult {
                    ok: false,
                    preset,
                    load_ms,
                    infer_ms,
                    rtf: 0.0,
                    sample_text: String::new(),
                    message: format!("推理自检失败：{}", e),
                })
            }
        }
    }

    /// 按指定档位对 16kHz f32 mono PCM 执行转写（支持本地轻量、本地高精度与云端 API）
    pub fn transcribe_pcm_16k_for_preset(
        &self,
        samples: &[f32],
        language: &str,
        preset: AsrPreset,
        cfg: &GlobalConfig,
    ) -> Result<String> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        match preset {
            AsrPreset::Disabled => Err(MoteError::Config("语音识别已在配置中停用".into())),
            AsrPreset::RemoteApi => {
                let client = RemoteAsrClient::from_config(cfg)?;
                client.transcribe_pcm_16k(samples, language)
            }
            AsrPreset::SenseVoiceSmallInt8 | AsrPreset::FunAsrNano2512Int8 => {
                #[cfg(feature = "local-onnx")]
                {
                    let mut guard = self
                        .runtime
                        .lock()
                        .map_err(|_| MoteError::Llm("ASR 引擎锁异常".into()))?;
                    let need_load = guard.engine.as_ref().map(|e| e.preset()) != Some(preset);
                    if need_load {
                        if let Some(old_engine) = guard.engine.take() {
                            drop(old_engine);
                            crate::storage::release_unused_heap_memory();
                        }
                        let dir = self.preset_model_dir(preset);
                        let loaded = match preset {
                            AsrPreset::SenseVoiceSmallInt8 => {
                                LoadedAsrEngine::SenseVoice(SenseVoiceEngine::load(&dir)?)
                            }
                            AsrPreset::FunAsrNano2512Int8 => {
                                LoadedAsrEngine::FunAsrNano(FunAsrNanoEngine::load(&dir)?)
                            }
                            _ => unreachable!(),
                        };
                        guard.engine = Some(loaded);
                    }
                    guard.last_used = Some(Instant::now());
                    let engine = guard
                        .engine
                        .as_mut()
                        .ok_or_else(|| MoteError::Llm("ASR 引擎未能成功加载".into()))?;
                    let text = match engine {
                        LoadedAsrEngine::SenseVoice(sv) => sv.transcribe(samples, language)?,
                        LoadedAsrEngine::FunAsrNano(fnano) => {
                            fnano.transcribe(samples, language, cfg.asr_api_prompt.as_deref())?
                        }
                    };
                    guard.last_used = Some(Instant::now());
                    Ok(text)
                }
                #[cfg(not(feature = "local-onnx"))]
                {
                    let _ = (language, cfg);
                    Err(MoteError::Config(
                        "当前构建未启用 local-onnx 特性，无法执行本地离线语音转写".into(),
                    ))
                }
            }
        }
    }

    /// 对一段 16kHz f32 mono PCM 音频执行本地离线转写（向后兼容旧接口）
    pub fn transcribe_pcm_16k(&self, samples: &[f32], language: &str) -> Result<String> {
        let cfg = GlobalConfig::load().unwrap_or_default();
        self.transcribe_pcm_16k_for_preset(samples, language, self.preset, &cfg)
    }

    /// 读取 WAV 文件并按指定档位转写（流式分块解码 + 流式重采样 + 流式喂 VAD，长录音峰值内存 < 50MB）：
    /// 单声道映射为 `AudioTrack::Mixed`，双声道自动拆分为 `AudioTrack::Me` + `AudioTrack::Other`
    /// 并在转写后执行双轨外放回声去重；云端 API 档位采用有界并发批转写。
    /// 读取 WAV 文件并按指定档位转写（支持单声道与左右双声道立体声，自动做 Silero VAD 切分与串音去重）：
    /// 采用固定块流式解码 + 流式重采样，避免长录音一次性解码占满内存。
    pub fn transcribe_wav_file_with_preset(
        &self,
        path: &Path,
        language: &str,
        preset: AsrPreset,
        cfg: &GlobalConfig,
    ) -> Result<Vec<TranscriptSegment>> {
        self.transcribe_wav_file_with_progress(path, language, preset, cfg, None, |_| {})
    }

    /// 读取 WAV 文件并按指定档位转写，支持协作取消（`cancel_flag`）与实时进度/增量逐字稿回调（`on_progress`）。
    pub fn transcribe_wav_file_with_progress<F>(
        &self,
        path: &Path,
        language: &str,
        preset: AsrPreset,
        cfg: &GlobalConfig,
        cancel_flag: Option<&AtomicBool>,
        mut on_progress: F,
    ) -> Result<Vec<TranscriptSegment>>
    where
        F: FnMut(TranscribeProgressUpdate),
    {
        let is_cancelled = || {
            cancel_flag
                .map(|flag| flag.load(Ordering::Acquire))
                .unwrap_or(false)
        };

        if preset == AsrPreset::Disabled {
            return Err(MoteError::Config("语音识别已在配置中停用".into()));
        }
        if is_cancelled() {
            return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
        }

        let mut reader = hound::WavReader::open(path).map_err(|e| {
            MoteError::Config(format!("无法读取 WAV 文件 ({}): {}", path.display(), e))
        })?;
        let spec = reader.spec();
        let channels = spec.channels as usize;
        if channels == 0 || channels > 2 {
            return Err(MoteError::Config(format!(
                "暂不支持 {} 声道 WAV，仅支持 1 或 2 声道",
                channels
            )));
        }
        if spec.sample_rate == 0 {
            return Err(MoteError::Config("WAV 采样率无效（0 Hz）".into()));
        }
        match spec.sample_format {
            hound::SampleFormat::Float => {
                if spec.bits_per_sample != 32 {
                    return Err(MoteError::Config(format!(
                        "暂不支持 {}-bit 浮点 WAV，仅支持 32-bit float",
                        spec.bits_per_sample
                    )));
                }
            }
            hound::SampleFormat::Int => {
                if !matches!(spec.bits_per_sample, 8 | 16 | 24 | 32) {
                    return Err(MoteError::Config(format!(
                        "暂不支持 {}-bit 整型 WAV，仅支持 8/16/24/32-bit PCM",
                        spec.bits_per_sample
                    )));
                }
            }
        }

        let total_frames = reader.duration() as u64;
        let total_ms = total_frames
            .saturating_mul(1000)
            .checked_div(spec.sample_rate as u64)
            .unwrap_or(0);

        const CHUNK_FRAMES: usize = 65_536; // ~4.1s @ 16kHz / ~1.36s @ 48kHz，单块仅数百 KB
        const FALLBACK_MAX_SAMPLES: usize = ASR_SAMPLE_RATE * 30; // 最多保留 30s 极短/低音量音频兜底
        const REMOTE_ASR_CONCURRENCY: usize = 4;
        const REMOTE_ASR_BATCH_FLUSH: usize = 8; // 每 8 段并发刷一次，云端长音频也能快速流式出字

        let remote_client = if preset == AsrPreset::RemoteApi {
            Some(RemoteAsrClient::from_config(cfg)?)
        } else {
            None
        };

        struct TrackStreamState {
            track: AudioTrack,
            resampler: StreamingLinearResampler,
            vad: SileroVadStream,
            emitted_any: bool,
            sum_sq: f64,
            total_16k_samples: u64,
            fallback_pcm: Vec<f32>,
        }

        let track_kinds: Vec<AudioTrack> = if channels == 1 {
            vec![AudioTrack::Mixed]
        } else {
            vec![AudioTrack::Me, AudioTrack::Other]
        };

        let mut track_states: Vec<TrackStreamState> = Vec::with_capacity(track_kinds.len());
        for track in track_kinds {
            track_states.push(TrackStreamState {
                track,
                resampler: StreamingLinearResampler::new(spec.sample_rate as usize, ASR_SAMPLE_RATE),
                vad: self.create_vad_stream()?,
                emitted_any: false,
                sum_sq: 0.0,
                total_16k_samples: 0,
                fallback_pcm: Vec::new(),
            });
        }

        let mut all_segments: Vec<TranscriptSegment> = Vec::new();
        let mut pending_remote: Vec<(AudioTrack, VadSegment)> = Vec::new();
        let mut last_reported_ms: u64 = 0;
        let mut last_reported_pct: u8 = 0;

        // 启动即刻汇报 0% 进度与总时长，让前端第一时间展示进度条而非静态空白
        on_progress(TranscribeProgressUpdate {
            processed_ms: 0,
            total_ms,
            percent: 0,
            new_segments: Vec::new(),
            total_segments: 0,
        });

        let calc_percent = |processed_ms: u64| -> u8 {
            if total_ms == 0 {
                return 0;
            }
            ((processed_ms.min(total_ms).saturating_mul(100)) / total_ms).min(99) as u8
        };

        let mut emit_progress = |processed_ms: u64,
                                 new_segments: Vec<TranscriptSegment>,
                                 total_segments: usize,
                                 force: bool| {
            let clamped_ms = if total_ms > 0 {
                processed_ms.min(total_ms)
            } else {
                processed_ms
            }
            .max(last_reported_ms);
            let pct = calc_percent(clamped_ms).max(last_reported_pct);
            let has_new = !new_segments.is_empty();
            let progressed_enough =
                clamped_ms.saturating_sub(last_reported_ms) >= 2000 || pct > last_reported_pct;
            if force || has_new || progressed_enough {
                last_reported_ms = clamped_ms;
                last_reported_pct = pct;
                on_progress(TranscribeProgressUpdate {
                    processed_ms: clamped_ms,
                    total_ms,
                    percent: pct,
                    new_segments,
                    total_segments,
                });
            }
        };

        let flush_remote_batch =
            |client: &RemoteAsrClient,
             batch: &mut Vec<(AudioTrack, VadSegment)>,
             out: &mut Vec<TranscriptSegment>,
             emit: &mut dyn FnMut(u64, Vec<TranscriptSegment>, usize, bool)|
             -> Result<()> {
                if batch.is_empty() {
                    return Ok(());
                }
                if is_cancelled() {
                    batch.clear();
                    return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                }
                let items = std::mem::take(batch);
                let count = items.len();
                let worker_count = count.min(REMOTE_ASR_CONCURRENCY);
                let next_idx = std::sync::atomic::AtomicUsize::new(0);
                let batch_failed = AtomicBool::new(false);
                let results: Vec<Mutex<Option<Result<String>>>> =
                    (0..count).map(|_| Mutex::new(None)).collect();

                thread::scope(|s| {
                    for _ in 0..worker_count {
                        s.spawn(|| loop {
                            if is_cancelled() || batch_failed.load(Ordering::Acquire) {
                                break;
                            }
                            let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if idx >= count {
                                break;
                            }
                            let res = client.transcribe_pcm_16k_cancellable(
                                &items[idx].1.samples,
                                language,
                                cancel_flag,
                            );
                            if res.is_err() {
                                batch_failed.store(true, Ordering::Release);
                            }
                            if let Ok(mut slot) = results[idx].lock() {
                                *slot = Some(res);
                            }
                        });
                    }
                });

                if is_cancelled() {
                    return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                }

                // 若批内任一 worker 失败触发短路，优先返回其真实错误（而非被短路任务的 None）
                if batch_failed.load(Ordering::Acquire) {
                    for slot in results {
                        if let Some(Err(err)) = slot.into_inner().ok().flatten() {
                            return Err(err);
                        }
                    }
                    return Err(MoteError::Llm("云端 ASR 并发任务异常中断".into()));
                }

                let mut newly_added: Vec<TranscriptSegment> = Vec::new();
                let mut max_end_ms: u64 = 0;
                for ((track, seg), slot) in items.into_iter().zip(results.into_iter()) {
                    max_end_ms = max_end_ms.max(seg.end_ms);
                    let text = slot
                        .into_inner()
                        .ok()
                        .flatten()
                        .ok_or_else(|| MoteError::Llm("云端 ASR 并发任务异常中断".into()))??;
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        let ts = TranscriptSegment {
                            start_ms: seg.start_ms,
                            end_ms: seg.end_ms,
                            track,
                            text: trimmed.to_string(),
                        };
                        newly_added.push(ts.clone());
                        out.push(ts);
                    }
                }
                emit(max_end_ms, newly_added, out.len(), true);
                Ok(())
            };

        let handle_vad_segment =
            |track: AudioTrack,
             seg: VadSegment,
             pending_remote: &mut Vec<(AudioTrack, VadSegment)>,
             all_segments: &mut Vec<TranscriptSegment>,
             emit: &mut dyn FnMut(u64, Vec<TranscriptSegment>, usize, bool)|
             -> Result<()> {
                if is_cancelled() {
                    return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                }
                if let Some(ref client) = remote_client {
                    pending_remote.push((track, seg));
                    if pending_remote.len() >= REMOTE_ASR_BATCH_FLUSH {
                        flush_remote_batch(client, pending_remote, all_segments, emit)?;
                    }
                } else {
                    let seg_end_ms = seg.end_ms;
                    let text =
                        self.transcribe_pcm_16k_for_preset(&seg.samples, language, preset, cfg)?;
                    if is_cancelled() {
                        return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                    }
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        let ts = TranscriptSegment {
                            start_ms: seg.start_ms,
                            end_ms: seg_end_ms,
                            track,
                            text: trimmed.to_string(),
                        };
                        all_segments.push(ts.clone());
                        emit(seg_end_ms, vec![ts], all_segments.len(), true);
                    } else {
                        emit(seg_end_ms, Vec::new(), all_segments.len(), false);
                    }
                }
                Ok(())
            };

        let mut raw_tracks: Vec<Vec<f32>> = (0..channels)
            .map(|_| Vec::with_capacity(CHUNK_FRAMES))
            .collect();
        let mut resampled_buf: Vec<f32> = Vec::with_capacity(CHUNK_FRAMES);

        let process_chunk = |raw_tracks: &mut [Vec<f32>],
                             track_states: &mut [TrackStreamState],
                             resampled_buf: &mut Vec<f32>,
                             pending_remote: &mut Vec<(AudioTrack, VadSegment)>,
                             all_segments: &mut Vec<TranscriptSegment>,
                             emit: &mut dyn FnMut(u64, Vec<TranscriptSegment>, usize, bool)|
         -> Result<()> {
            if is_cancelled() {
                return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
            }
            for (ch_idx, st) in track_states.iter_mut().enumerate() {
                if raw_tracks[ch_idx].is_empty() {
                    continue;
                }
                resampled_buf.clear();
                st.resampler.push_chunk(&raw_tracks[ch_idx], resampled_buf);
                raw_tracks[ch_idx].clear();
                if resampled_buf.is_empty() {
                    continue;
                }
                for &s in resampled_buf.iter() {
                    st.sum_sq += (s as f64) * (s as f64);
                }
                st.total_16k_samples += resampled_buf.len() as u64;
                if !st.emitted_any && st.fallback_pcm.len() < FALLBACK_MAX_SAMPLES {
                    let remain = FALLBACK_MAX_SAMPLES - st.fallback_pcm.len();
                    let take = remain.min(resampled_buf.len());
                    st.fallback_pcm.extend_from_slice(&resampled_buf[..take]);
                }

                let vad_segs = st.vad.push_samples(resampled_buf)?;
                for seg in vad_segs {
                    st.emitted_any = true;
                    st.fallback_pcm.clear();
                    st.fallback_pcm.shrink_to_fit();
                    handle_vad_segment(st.track, seg, pending_remote, all_segments, emit)?;
                }
            }
            if let Some(first) = track_states.first() {
                let scanned_ms = (first.total_16k_samples.saturating_mul(1000)) / ASR_SAMPLE_RATE as u64;
                if remote_client.is_some() {
                    // 云端批待刷出时绝不把纯 WAV 扫描进度提前冲到 99%，仅推进到已确认无未转写语音的安全水位
                    if pending_remote.is_empty() {
                        let safe_cap = total_ms.saturating_mul(90) / 100;
                        let capped_ms = if total_ms > 0 {
                            scanned_ms.min(safe_cap)
                        } else {
                            scanned_ms
                        };
                        emit(capped_ms, Vec::new(), all_segments.len(), false);
                    } else if let Some(min_pending_start) =
                        pending_remote.iter().map(|(_, s)| s.start_ms).min()
                    {
                        emit(min_pending_start, Vec::new(), all_segments.len(), false);
                    }
                } else {
                    emit(scanned_ms, Vec::new(), all_segments.len(), false);
                }
            }
            Ok(())
        };

        // 按固定帧块流式解码 WAV，彻底消除整文件全量解码 OOM
        let run_result: Result<()> = (|| {
            match spec.sample_format {
                hound::SampleFormat::Float => {
                    let mut iter = reader.samples::<f32>();
                    loop {
                        if is_cancelled() {
                            return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                        }
                        let mut frames_read = 0usize;
                        while frames_read < CHUNK_FRAMES {
                            let mut eof = false;
                            for ch_idx in 0..channels {
                                match iter.next() {
                                    Some(Ok(v)) => raw_tracks[ch_idx].push(if v.is_finite() { v } else { 0.0 }),
                                    Some(Err(e)) => {
                                        return Err(MoteError::Config(format!(
                                            "读取浮点 WAV 采样失败: {}",
                                            e
                                        )));
                                    }
                                    None => {
                                        // EOF 半帧回滚已读通道样本，确保双声道长度严格对齐
                                        for prev_ch in 0..ch_idx {
                                            raw_tracks[prev_ch].pop();
                                        }
                                        eof = true;
                                        break;
                                    }
                                }
                            }
                            if eof {
                                break;
                            }
                            frames_read += 1;
                        }
                        if frames_read == 0 {
                            break;
                        }
                        process_chunk(
                            &mut raw_tracks,
                            &mut track_states,
                            &mut resampled_buf,
                            &mut pending_remote,
                            &mut all_segments,
                            &mut emit_progress,
                        )?;
                    }
                }
                hound::SampleFormat::Int => {
                    let max_val = ((1i64 << (spec.bits_per_sample - 1)) as f32).max(1.0);
                    let mut iter = reader.samples::<i32>();
                    loop {
                        if is_cancelled() {
                            return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                        }
                        let mut frames_read = 0usize;
                        while frames_read < CHUNK_FRAMES {
                            let mut eof = false;
                            for ch_idx in 0..channels {
                                match iter.next() {
                                    Some(Ok(v)) => raw_tracks[ch_idx].push((v as f32) / max_val),
                                    Some(Err(e)) => {
                                        return Err(MoteError::Config(format!(
                                            "读取整型 WAV 采样失败: {}",
                                            e
                                        )));
                                    }
                                    None => {
                                        // EOF 半帧回滚已读通道样本，确保双声道长度严格对齐
                                        for prev_ch in 0..ch_idx {
                                            raw_tracks[prev_ch].pop();
                                        }
                                        eof = true;
                                        break;
                                    }
                                }
                            }
                            if eof {
                                break;
                            }
                            frames_read += 1;
                        }
                        if frames_read == 0 {
                            break;
                        }
                        process_chunk(
                            &mut raw_tracks,
                            &mut track_states,
                            &mut resampled_buf,
                            &mut pending_remote,
                            &mut all_segments,
                            &mut emit_progress,
                        )?;
                    }
                }
            }

            // 冲刷重采样器尾部与 VAD 尾段；若极短/低音量音频未被 VAD 切出则走兜底转写
            for st in &mut track_states {
                if is_cancelled() {
                    return Err(MoteError::Config(TRANSCRIBE_CANCELLED_MARKER.into()));
                }
                resampled_buf.clear();
                st.resampler.finish(&mut resampled_buf);
                if !resampled_buf.is_empty() {
                    for &s in resampled_buf.iter() {
                        st.sum_sq += (s as f64) * (s as f64);
                    }
                    st.total_16k_samples += resampled_buf.len() as u64;
                    if !st.emitted_any && st.fallback_pcm.len() < FALLBACK_MAX_SAMPLES {
                        let remain = FALLBACK_MAX_SAMPLES - st.fallback_pcm.len();
                        let take = remain.min(resampled_buf.len());
                        st.fallback_pcm.extend_from_slice(&resampled_buf[..take]);
                    }
                    let vad_segs = st.vad.push_samples(&resampled_buf)?;
                    for seg in vad_segs {
                        st.emitted_any = true;
                        st.fallback_pcm.clear();
                        handle_vad_segment(
                            st.track,
                            seg,
                            &mut pending_remote,
                            &mut all_segments,
                            &mut emit_progress,
                        )?;
                    }
                }

                if let Some(tail) = st.vad.flush() {
                    st.emitted_any = true;
                    st.fallback_pcm.clear();
                    handle_vad_segment(
                        st.track,
                        tail,
                        &mut pending_remote,
                        &mut all_segments,
                        &mut emit_progress,
                    )?;
                }

                if !st.emitted_any && !st.fallback_pcm.is_empty() && st.total_16k_samples > 0 {
                    let rms = (st.sum_sq / st.total_16k_samples as f64).sqrt() as f32;
                    if rms > 0.003 {
                        let fallback = std::mem::take(&mut st.fallback_pcm);
                        let end_ms = ((fallback.len() as u64) * 1000) / ASR_SAMPLE_RATE as u64;
                        handle_vad_segment(
                            st.track,
                            VadSegment {
                                start_ms: 0,
                                end_ms,
                                rms,
                                samples: fallback,
                            },
                            &mut pending_remote,
                            &mut all_segments,
                            &mut emit_progress,
                        )?;
                    }
                }
            }

            if let Some(ref client) = remote_client {
                flush_remote_batch(client, &mut pending_remote, &mut all_segments, &mut emit_progress)?;
            }
            Ok(())
        })();

        // 无论正常完成、报错还是被取消，先显式释放各声道 SileroVadStream（ONNX Session）与流式音频缓冲，
        // 再归还空闲堆内存页给操作系统内核。
        drop(track_states);
        drop(raw_tracks);
        drop(resampled_buf);
        drop(pending_remote);
        drop(reader);
        drop(remote_client);
        crate::storage::release_unused_heap_memory();

        run_result?;

        let final_segments = if channels == 2 {
            dedup_dual_track_segments(all_segments)
        } else {
            all_segments.sort_by_key(|s| (s.start_ms, s.end_ms));
            all_segments
        };

        on_progress(TranscribeProgressUpdate {
            processed_ms: total_ms,
            total_ms,
            percent: 100,
            new_segments: Vec::new(),
            total_segments: final_segments.len(),
        });

        Ok(final_segments)
    }

    /// 读取 WAV 文件并按当前配置档位转写（向后兼容旧接口）
    pub fn transcribe_wav_file(
        &self,
        path: &Path,
        language: &str,
    ) -> Result<Vec<TranscriptSegment>> {
        let cfg = GlobalConfig::load().unwrap_or_default();
        self.transcribe_wav_file_with_preset(path, language, self.preset, &cfg)
    }
}

/// 有状态流式线性重采样器（使用整数 `out_index` 定位，彻底消除长录音浮点累加漂移并防越界）
struct StreamingLinearResampler {
    src_rate: usize,
    dst_rate: usize,
    ratio: f64,
    out_index: u64,
    total_src_seen: u64,
    prev_sample: Option<f32>,
}

impl StreamingLinearResampler {
    fn new(src_rate: usize, dst_rate: usize) -> Self {
        let ratio = if src_rate > 0 && dst_rate > 0 {
            src_rate as f64 / dst_rate as f64
        } else {
            1.0
        };
        Self {
            src_rate,
            dst_rate,
            ratio,
            out_index: 0,
            total_src_seen: 0,
            prev_sample: None,
        }
    }

    fn push_chunk(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        if samples.is_empty() || self.src_rate == 0 || self.dst_rate == 0 {
            return;
        }
        if self.src_rate == self.dst_rate {
            out.extend_from_slice(samples);
            self.total_src_seen += samples.len() as u64;
            self.out_index += samples.len() as u64;
            self.prev_sample = samples.last().copied();
            return;
        }

        let chunk_start = self.total_src_seen;
        let chunk_end = chunk_start + samples.len() as u64;
        let last_idx = samples.len() - 1;
        // 仅在 pos + 1 < chunk_end 时插值；边界采样留给下一块或 finish() 处理，确保跨块连续无断点
        loop {
            let pos = (self.out_index as f64) * self.ratio;
            if pos + 1.0 >= chunk_end as f64 {
                break;
            }
            let idx = pos.floor().max(0.0) as u64;
            let frac = (pos - idx as f64).clamp(0.0, 1.0) as f32;
            let s0 = if idx < chunk_start {
                self.prev_sample.unwrap_or(samples[0])
            } else {
                let rel0 = (idx - chunk_start) as usize;
                samples[rel0.min(last_idx)]
            };
            let rel1 = idx.saturating_add(1).saturating_sub(chunk_start) as usize;
            let s1 = samples[rel1.min(last_idx)];
            out.push(s0 * (1.0 - frac) + s1 * frac);
            self.out_index += 1;
        }

        self.prev_sample = samples.last().copied();
        self.total_src_seen = chunk_end;
    }

    fn finish(&mut self, out: &mut Vec<f32>) {
        if self.src_rate == 0
            || self.dst_rate == 0
            || self.src_rate == self.dst_rate
            || self.total_src_seen == 0
        {
            return;
        }
        let target_len = ((self.total_src_seen as f64) / self.ratio).round().max(1.0) as u64;
        let last_val = self.prev_sample.unwrap_or(0.0);
        while self.out_index < target_len
            && ((self.out_index as f64) * self.ratio) < self.total_src_seen as f64
        {
            out.push(last_val);
            self.out_index += 1;
        }
    }
}

/// 轻量线性重采样（供 WAV 非 16kHz 时自动转换）
pub fn resample_linear(samples: &[f32], src_rate: usize, dst_rate: usize) -> Vec<f32> {
    if samples.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return samples.to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((samples.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = (i as f64) * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        if idx + 1 < samples.len() {
            out.push(samples[idx] * (1.0 - frac) + samples[idx + 1] * frac);
        } else {
            out.push(*samples.last().unwrap_or(&0.0));
        }
    }
    out
}

/// 双轨外放回声时间窗去重：
/// 当 `[我]` 与 `[对方]` 在 ±1500ms 时间窗口内出现高重合度文本（相似度 ≥ 0.75）时，
/// 判定为外放串音回声，优先保留系统原声 `[对方]`（或更完整的一条）。
pub fn dedup_dual_track_segments(mut segments: Vec<TranscriptSegment>) -> Vec<TranscriptSegment> {
    segments.sort_by_key(|s| (s.start_ms, s.end_ms));
    let n = segments.len();
    let mut dropped = vec![false; n];
    const WINDOW_MS: u64 = 1500;
    const SIM_THRESHOLD: f64 = 0.75;

    // 入口一次性预计算归一化字符序列与字符集合，彻底消除窗口对比内层循环重复分词与建表
    let precomputed: Vec<(Vec<char>, HashSet<char>)> = segments
        .iter()
        .map(|s| {
            let chars = normalize_echo_chars(&s.text);
            let set: HashSet<char> = chars.iter().copied().collect();
            (chars, set)
        })
        .collect();

    for i in 0..n {
        if dropped[i] {
            continue;
        }
        for j in (i + 1)..n {
            if dropped[j] {
                continue;
            }
            // 超过时间窗口后，因已按 start_ms 排序可直接提前终止内层循环
            let gap = segments[j].start_ms.saturating_sub(segments[i].end_ms);
            let start_diff = segments[j].start_ms.saturating_sub(segments[i].start_ms);
            if start_diff > WINDOW_MS && gap > WINDOW_MS {
                break;
            }

            // 仅对跨轨（Me <-> Other）执行回声去重
            let is_cross_track = matches!(
                (segments[i].track, segments[j].track),
                (AudioTrack::Me, AudioTrack::Other) | (AudioTrack::Other, AudioTrack::Me)
            );
            if !is_cross_track {
                continue;
            }

            let (ref ca, ref sa) = precomputed[i];
            let (ref cb, ref sb) = precomputed[j];
            let sim = text_similarity_from_precomputed(ca, sa, cb, sb);
            if sim >= SIM_THRESHOLD {
                // 优先保留更完整或来自系统纯净原声 [对方] 的那一条
                let len_i = ca.len();
                let len_j = cb.len();
                let keep_j = if len_j > len_i + 2 {
                    true
                } else if len_i > len_j + 2 {
                    false
                } else {
                    segments[j].track == AudioTrack::Other && segments[i].track == AudioTrack::Me
                };

                if keep_j {
                    dropped[i] = true;
                    break;
                } else {
                    dropped[j] = true;
                }
            }
        }
    }

    segments
        .into_iter()
        .enumerate()
        .filter_map(|(idx, seg)| (!dropped[idx]).then_some(seg))
        .collect()
}

fn normalize_echo_chars(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| c.is_alphanumeric() || is_cjk_char(*c))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn is_cjk_char(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

fn text_similarity_from_precomputed(
    ca: &[char],
    sa: &HashSet<char>,
    cb: &[char],
    sb: &HashSet<char>,
) -> f64 {
    if ca.is_empty() || cb.is_empty() {
        return 0.0;
    }
    if ca == cb {
        return 1.0;
    }

    // 1. 字符集合 Jaccard 相似度
    let inter = sa.intersection(sb).count() as f64;
    let union = sa.union(sb).count().max(1) as f64;
    let jaccard = inter / union;

    // 2. 归一化编辑距离相似度（防止短句字符集巧合，兼顾词序）
    let dist = levenshtein(ca, cb) as f64;
    let max_len = ca.len().max(cb.len()) as f64;
    let edit_sim = (1.0 - dist / max_len).max(0.0);

    jaccard.max(edit_sim)
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let m = a.len();
    let n = b.len();
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];

    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

/// 将毫秒格式化为 `[mm:ss]`（超过 1 小时自动切换为 `[hh:mm:ss]`）
pub fn format_timestamp_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{:02}:{:02}:{:02}", hours, mins, secs)
    } else {
        format!("{:02}:{:02}", mins, secs)
    }
}

/// 将逐字稿片段格式化为人类可读 Markdown：`[mm:ss] [我] 文本` / `[mm:ss] [对方] 文本`
pub fn format_transcript_markdown(segments: &[TranscriptSegment]) -> String {
    let mut lines = Vec::with_capacity(segments.len());
    for seg in segments {
        let text = seg.text.trim();
        if text.is_empty() {
            continue;
        }
        let label = match seg.track {
            AudioTrack::Me => "[我]",
            AudioTrack::Other => "[对方]",
            AudioTrack::Mixed => "[混合]",
        };
        lines.push(format!(
            "[{}] {} {}",
            format_timestamp_ms(seg.start_ms),
            label,
            text
        ));
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

/// 解析逐字稿 Markdown（支持 `[mm:ss]` 与 `[hh:mm:ss]`，识别 `[我]` / `[对方]` / `[混合]`）
pub fn parse_transcript_markdown(markdown: &str) -> Vec<TranscriptSegment> {
    let mut out = Vec::new();
    for raw_line in markdown.lines() {
        let line = raw_line.trim();
        if !line.starts_with('[') {
            continue;
        }
        let Some(ts_end) = line.find(']') else {
            continue;
        };
        let ts_str = &line[1..ts_end];
        let Some(start_ms) = parse_timestamp_to_ms(ts_str) else {
            continue;
        };
        let rest = line[ts_end + 1..].trim_start();
        let (track, text) = if let Some(t) = rest.strip_prefix("[我]") {
            (AudioTrack::Me, t.trim())
        } else if let Some(t) = rest.strip_prefix("[对方]") {
            (AudioTrack::Other, t.trim())
        } else if let Some(t) = rest.strip_prefix("[混合]") {
            (AudioTrack::Mixed, t.trim())
        } else {
            (AudioTrack::Mixed, rest.trim())
        };
        if text.is_empty() {
            continue;
        }
        out.push(TranscriptSegment {
            start_ms,
            end_ms: start_ms + 3000,
            track,
            text: text.to_string(),
        });
    }

    // 根据下一段的起点修正前一段的估计结束时间
    for i in 0..out.len().saturating_sub(1) {
        let next_start = out[i + 1].start_ms;
        if next_start > out[i].start_ms {
            out[i].end_ms = next_start.min(out[i].start_ms + 20_000);
        }
    }

    out
}

fn parse_timestamp_to_ms(ts: &str) -> Option<u64> {
    let parts: Vec<&str> = ts.trim().split(':').collect();
    match parts.as_slice() {
        [mm, ss] => {
            let m: u64 = mm.parse().ok()?;
            let s: u64 = ss.parse().ok()?;
            Some((m * 60 + s) * 1000)
        }
        [hh, mm, ss] => {
            let h: u64 = hh.parse().ok()?;
            let m: u64 = mm.parse().ok()?;
            let s: u64 = ss.parse().ok()?;
            Some((h * 3600 + m * 60 + s) * 1000)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn fbank_and_lfr_output_dimensions_and_finite_values() {
        // 1 秒 16kHz 440Hz 正弦波
        let samples: Vec<f32> = (0..ASR_SAMPLE_RATE)
            .map(|i| {
                let t = i as f32 / ASR_SAMPLE_RATE as f32;
                0.5 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
            })
            .collect();

        let extractor = FbankExtractor::default_sensevoice();
        let (num_frames, fbank) = extractor.compute_fbank(&samples);
        // 1 + (16000 - 400) / 160 = 98 帧
        assert_eq!(num_frames, 98);
        assert_eq!(fbank.len(), 98 * 80);
        assert!(fbank.iter().all(|v| v.is_finite()));

        let (t_lfr, feat_dim, lfr) = extractor.compute_lfr_features(&samples);
        // ceil(98 / 6) = 17 帧，每帧 7 * 80 = 560 维
        assert_eq!(t_lfr, 17);
        assert_eq!(feat_dim, 560);
        assert_eq!(lfr.len(), 17 * 560);
        assert!(lfr.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn ctc_decode_deduplicates_blanks_and_strips_sensevoice_tags() {
        let raw_tokens = "\
<blank> 0
<|zh|> 1
<|NEUTRAL|> 2
<|Speech|> 3
<|withitn|> 4
▁今 5
天 6
▁Redis 7
▁缓 8
存 9
▁API 10
。 11
";
        let table = load_tokens_table(raw_tokens);
        // 含重复帧与 blank(0)
        let ids = vec![1, 1, 2, 0, 3, 4, 0, 5, 5, 0, 6, 7, 7, 0, 8, 9, 0, 10, 11];
        let text = decode_ctc_ids(&ids, &table, 0);
        assert_eq!(text, "今天 Redis 缓存 API。");
    }

    #[test]
    fn dedup_dual_track_segments_removes_speaker_bleed_echo() {
        let segs = vec![
            TranscriptSegment {
                start_ms: 1_000,
                end_ms: 3_200,
                track: AudioTrack::Other,
                text: "今天下午三点评审 Redis 缓存方案。".into(),
            },
            // 外放串入麦克风的回声（延迟 400ms，略有标点差异）
            TranscriptSegment {
                start_ms: 1_400,
                end_ms: 3_500,
                track: AudioTrack::Me,
                text: "今天下午三点评审Redis缓存方案".into(),
            },
            // 真正的本人回复（内容不同，必须保留）
            TranscriptSegment {
                start_ms: 4_000,
                end_ms: 6_000,
                track: AudioTrack::Me,
                text: "好的，我来准备压测数据。".into(),
            },
        ];

        let deduped = dedup_dual_track_segments(segs);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].track, AudioTrack::Other);
        assert!(deduped[0].text.contains("Redis"));
        assert_eq!(deduped[1].track, AudioTrack::Me);
        assert!(deduped[1].text.contains("压测数据"));
    }

    #[test]
    fn transcript_markdown_format_and_parse_roundtrip() {
        let segs = vec![
            TranscriptSegment {
                start_ms: 5_000,
                end_ms: 12_000,
                track: AudioTrack::Me,
                text: "先对齐一下接口字段。".into(),
            },
            TranscriptSegment {
                start_ms: 12_000,
                end_ms: 18_000,
                track: AudioTrack::Other,
                text: "没问题，我们看下文档。".into(),
            },
        ];

        let md = format_transcript_markdown(&segs);
        assert!(md.contains("[00:05] [我] 先对齐一下接口字段。"));
        assert!(md.contains("[00:12] [对方] 没问题，我们看下文档。"));

        let parsed = parse_transcript_markdown(&md);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].start_ms, 5_000);
        assert_eq!(parsed[0].track, AudioTrack::Me);
        assert_eq!(parsed[0].text, "先对齐一下接口字段。");
        assert_eq!(parsed[1].start_ms, 12_000);
        assert_eq!(parsed[1].track, AudioTrack::Other);
        assert_eq!(parsed[1].text, "没问题，我们看下文档。");
    }

    #[test]
    fn vad_stream_segments_speech_and_silence() {
        let mut vad = SileroVadStream::energy_fallback(0.05, VadConfig::default());
        // 0.2s 静音 + 0.6s 语音 + 0.9s 静音 → 应当切出 1 段完整语音
        let mut pcm = vec![0.0f32; 3200];
        for i in 0..9600 {
            let t = i as f32 / ASR_SAMPLE_RATE as f32;
            pcm.push(0.3 * (2.0 * std::f32::consts::PI * 300.0 * t).sin());
        }
        pcm.extend(vec![0.0f32; 14_400]);

        let segs = vad.push_samples(&pcm).unwrap();
        assert_eq!(segs.len(), 1);
        assert!(segs[0].end_ms > segs[0].start_ms);
        assert!(segs[0].samples.len() >= 9600);
    }

    #[test]
    fn asr_manager_status_and_cache_detection() {
        let dir = tempdir().unwrap();
        let mgr = LocalAsrManager::new(
            dir.path().to_path_buf(),
            Some("https://hf-mirror.com".into()),
            AsrPreset::SenseVoiceSmallInt8,
        );
        let st = mgr.status();
        assert!(!st.downloaded);
        assert!(!st.loaded);
        assert_eq!(st.files.len(), 3);
        assert!(mgr
            .build_download_url(SENSEVOICE_REPO, SENSEVOICE_MODEL_REMOTE)
            .starts_with("https://hf-mirror.com/"));

        fs::create_dir_all(&st.cache_dir).unwrap();
        fs::write(st.cache_dir.join(SILERO_VAD_LOCAL_NAME), b"vad").unwrap();
        fs::write(st.cache_dir.join(SENSEVOICE_TOKENS_LOCAL), b"<blank> 0\n").unwrap();
        // 缺少 model.int8.onnx 时不能误报 downloaded = true
        assert!(!mgr.is_downloaded());

        fs::write(st.cache_dir.join(SENSEVOICE_MODEL_LOCAL), b"model").unwrap();
        let refreshed = mgr.status();
        assert!(refreshed.downloaded);
        assert_eq!(refreshed.local_size_bytes, Some(18));

        let freed = mgr.delete_cache().unwrap();
        assert_eq!(freed, 18);
        assert!(!mgr.is_downloaded());
    }

    #[test]
    fn hardware_precheck_levels_follow_contract() {
        // 1. 磁盘不足 2.5GB -> FunASR-Nano blocked
        let low_disk = SystemHardwareSummary {
            arch: "arm64".into(),
            cpu_brand: "Apple M3".into(),
            physical_cores: 8,
            total_memory_gb: 16.0,
            available_memory_gb: 8.0,
            disk_free_gb: 2.1,
        };
        let c1 = evaluate_hardware_for_preset(AsrPreset::FunAsrNano2512Int8, &low_disk);
        assert_eq!(c1.level, "blocked");
        assert!(!c1.can_download);
        assert!(!c1.requires_confirmation);

        // 2. 内存低于 8GB -> FunASR-Nano blocked
        let low_mem = SystemHardwareSummary {
            arch: "arm64".into(),
            cpu_brand: "Apple M1".into(),
            physical_cores: 8,
            total_memory_gb: 6.0,
            available_memory_gb: 3.0,
            disk_free_gb: 50.0,
        };
        let c2 = evaluate_hardware_for_preset(AsrPreset::FunAsrNano2512Int8, &low_mem);
        assert_eq!(c2.level, "blocked");
        assert!(!c2.can_download);

        // 3. arm64 + >=15.5GB + >=2.5GB -> FunASR-Nano recommended
        let good_arm = SystemHardwareSummary {
            arch: "arm64".into(),
            cpu_brand: "Apple M3".into(),
            physical_cores: 8,
            total_memory_gb: 16.0,
            available_memory_gb: 6.0,
            disk_free_gb: 100.0,
        };
        let c3 = evaluate_hardware_for_preset(AsrPreset::FunAsrNano2512Int8, &good_arm);
        assert_eq!(c3.level, "recommended");
        assert!(c3.can_download);
        assert!(!c3.requires_confirmation);

        // 4. arm64 8GB -> FunASR-Nano caution
        let arm_8g = SystemHardwareSummary {
            arch: "arm64".into(),
            cpu_brand: "Apple M2".into(),
            physical_cores: 8,
            total_memory_gb: 8.0,
            available_memory_gb: 3.0,
            disk_free_gb: 40.0,
        };
        let c4 = evaluate_hardware_for_preset(AsrPreset::FunAsrNano2512Int8, &arm_8g);
        assert_eq!(c4.level, "caution");
        assert!(c4.can_download);
        assert!(c4.requires_confirmation);

        // 5. x86_64 32GB -> FunASR-Nano caution
        let x86_32g = SystemHardwareSummary {
            arch: "x86_64".into(),
            cpu_brand: "Intel Core i9".into(),
            physical_cores: 8,
            total_memory_gb: 32.0,
            available_memory_gb: 16.0,
            disk_free_gb: 80.0,
        };
        let c5 = evaluate_hardware_for_preset(AsrPreset::FunAsrNano2512Int8, &x86_32g);
        assert_eq!(c5.level, "caution");
        assert!(c5.can_download);
        assert!(c5.requires_confirmation);

        // 6. SenseVoice: <0.6GB blocked，否则 recommended
        let sv_block = SystemHardwareSummary {
            disk_free_gb: 0.4,
            ..good_arm.clone()
        };
        assert_eq!(
            evaluate_hardware_for_preset(AsrPreset::SenseVoiceSmallInt8, &sv_block).level,
            "blocked"
        );
        assert_eq!(
            evaluate_hardware_for_preset(AsrPreset::SenseVoiceSmallInt8, &good_arm).level,
            "recommended"
        );

        // 7. 实机探测必须返回有效硬件信息
        let real_hw = detect_system_hardware(Path::new("/tmp"));
        assert!(!real_hw.arch.is_empty());
        assert!(!real_hw.cpu_brand.is_empty());
        assert!(real_hw.physical_cores >= 1);
        assert!(real_hw.total_memory_gb > 0.0);
        assert!(real_hw.disk_free_gb > 0.0);
    }

    #[test]
    fn funasr_nano_fbank_lfr_silence_and_prompt_builder() {
        let samples = generate_smoke_test_pcm_16k();
        assert_eq!(samples.len(), ASR_SAMPLE_RATE);

        let fbank = FbankExtractor::new(WindowType::Hamming, false, 7, 6);
        let (t_lfr, feat_dim, lfr) = fbank.compute_funasr_nano_lfr(&samples);
        // 1s @ 16kHz, snip_edges=false => num_frames = (16000 + 80) / 160 = 100
        // (100 - 7) / 6 + 1 = 16
        assert_eq!(t_lfr, 16);
        assert_eq!(feat_dim, 560);
        assert_eq!(lfr.len(), 16 * 560);
        assert!(lfr.iter().all(|v| v.is_finite()));
        assert!(!funasr_nano_audio_is_silent(&lfr));

        // 纯零静音必须识别为静音
        let zeros = vec![0.0f32; ASR_SAMPLE_RATE];
        let (_, _, zero_lfr) = fbank.compute_funasr_nano_lfr(&zeros);
        assert!(funasr_nano_audio_is_silent(&zero_lfr));

        // Prompt 构造与热词分隔
        assert_eq!(build_funasr_user_prompt("auto", None), "语音转写：");
        assert_eq!(build_funasr_user_prompt("zh", None), "语音转写成中文：");
        let with_hw = build_funasr_user_prompt("auto", Some("Mote，Redis; Kubernetes\nAPI"));
        assert!(with_hw.contains("热词列表：[Mote, Redis, Kubernetes, API]"));
        assert!(with_hw.ends_with("语音转写："));
    }

    #[test]
    fn remote_asr_multipart_url_wav_and_response_parsing() {
        assert_eq!(
            normalize_asr_transcriptions_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/audio/transcriptions"
        );
        assert_eq!(
            normalize_asr_transcriptions_url("https://api.groq.com/openai/v1/"),
            "https://api.groq.com/openai/v1/audio/transcriptions"
        );
        assert_eq!(
            normalize_asr_transcriptions_url("http://127.0.0.1:8000"),
            "http://127.0.0.1:8000/v1/audio/transcriptions"
        );
        assert_eq!(
            normalize_asr_transcriptions_url("http://127.0.0.1:8000/v1/audio/transcriptions"),
            "http://127.0.0.1:8000/v1/audio/transcriptions"
        );

        let pcm = generate_smoke_test_pcm_16k();
        let wav = encode_pcm16k_to_wav_bytes(&pcm).unwrap();
        let reader = hound::WavReader::new(Cursor::new(&wav)).unwrap();
        assert_eq!(reader.spec().channels, 1);
        assert_eq!(reader.spec().sample_rate, 16_000);
        assert_eq!(reader.spec().bits_per_sample, 16);

        let body_auto = build_multipart_transcription_body(
            "TESTBOUNDARY",
            &wav,
            "gpt-4o-transcribe",
            Some("auto"),
            Some("Mote, Redis"),
        );
        let body_str = String::from_utf8_lossy(&body_auto);
        assert!(body_str.contains("--TESTBOUNDARY\r\n"));
        assert!(body_str.contains("name=\"file\"; filename=\"audio.wav\""));
        assert!(body_str.contains("name=\"model\"\r\n\r\ngpt-4o-transcribe"));
        assert!(!body_str.contains("name=\"language\""));
        assert!(body_str.contains("name=\"prompt\"\r\n\r\nMote, Redis"));
        assert!(body_str.ends_with("--TESTBOUNDARY--\r\n"));

        let body_zh = build_multipart_transcription_body(
            "TESTBOUNDARY",
            b"RIFF",
            "whisper-1",
            Some("zh"),
            None,
        );
        let body_zh_str = String::from_utf8_lossy(&body_zh);
        assert!(body_zh_str.contains("name=\"language\"\r\n\r\nzh"));

        assert_eq!(
            parse_transcription_response(r#"{"text": " 今天评审 Redis 方案。 "}"#),
            "今天评审 Redis 方案。"
        );
        assert_eq!(
            parse_transcription_response(r#"{"transcript":"hello world"}"#),
            "hello world"
        );
        assert_eq!(parse_transcription_response("纯文本结果\n"), "纯文本结果");
    }

    #[test]
    fn remote_asr_dual_track_wav_and_vad_energy_fallback_end_to_end() {
        use std::io::{Read as _, Write as _};
        use std::net::{TcpListener, TcpStream};

        let dir = tempdir().unwrap();
        // 空缓存目录（无 silero_vad.onnx）下 create_vad_stream 必须自动回退到能量门控 VAD 不报错
        let mgr = LocalAsrManager::new(dir.path().to_path_buf(), None, AsrPreset::RemoteApi);
        let mut vad = mgr.create_vad_stream().unwrap();
        let mut pcm = vec![0.0f32; 3200];
        pcm.extend(generate_smoke_test_pcm_16k());
        pcm.extend(vec![0.0f32; 14_400]);
        assert_eq!(vad.push_samples(&pcm).unwrap().len(), 1);

        // presets_snapshot 必须返回 3 档位并正确反映 remote_configured
        let mut cfg = GlobalConfig::default();
        cfg.asr_preset = AsrPreset::RemoteApi;
        let snap0 = mgr.presets_snapshot(&cfg);
        assert_eq!(snap0.presets.len(), 3);
        assert!(!snap0.remote_configured);

        // 若允许 loopback，做 Mock 云端 ASR 端到端测试（含双轨 WAV 自动拆分 + 回声去重）
        let probe = TcpListener::bind("127.0.0.1:0")
            .ok()
            .and_then(|l| l.local_addr().ok().map(|a| (l, a)))
            .and_then(|(l, a)| TcpStream::connect(a).ok().map(|_| l));
        let Some(listener) = probe else {
            return;
        };

        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let _ = listener.accept(); // skip probe
            // 1. test_connection 2. 左声道 Me 3. 右声道 Other（返回相同文本验证跨轨回声去重）
            let bodies = [
                r#"{"text":"ok"}"#,
                r#"{"text":"今天下午评审 Redis 缓存方案"}"#,
                r#"{"text":"今天下午评审 Redis 缓存方案。"}"#,
            ];
            for resp_body in bodies {
                if let Ok((mut stream, _)) = listener.accept() {
                    // 完整读完 HTTP 请求头和 Content-Length 对应的 multipart body，防止客户端写半截 EPIPE
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let mut expected_total: Option<usize> = None;
                    loop {
                        match stream.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&chunk[..n]);
                                if expected_total.is_none() {
                                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                        let hdr = String::from_utf8_lossy(&raw[..pos]);
                                        let content_len = hdr
                                            .lines()
                                            .find_map(|l| {
                                                let (k, v) = l.split_once(':')?;
                                                if k.trim().eq_ignore_ascii_case("content-length") {
                                                    v.trim().parse::<usize>().ok()
                                                } else {
                                                    None
                                                }
                                            })
                                            .unwrap_or(0);
                                        expected_total = Some(pos + 4 + content_len);
                                    }
                                }
                                if let Some(total) = expected_total {
                                    if raw.len() >= total {
                                        break;
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    let _ = stream.shutdown(std::net::Shutdown::Write);
                }
            }
        });

        cfg.asr_api_base_url = Some(format!("http://{}", addr));
        cfg.asr_api_key = Some("sk-test-key".into());
        cfg.asr_api_model = Some("mock-asr".into());
        cfg.asr_api_prompt = Some("Redis".into());
        assert!(mgr.presets_snapshot(&cfg).remote_configured);

        let client = RemoteAsrClient::from_config(&cfg).unwrap();
        let conn = client.test_connection().unwrap();
        assert!(conn.ok);

        // 构造双声道 16kHz WAV（左右声道都有同一段 1 秒声音，触发双轨拆轨 + 回声去重）
        let wav_path = dir.path().join("dual.wav");
        {
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::create(&wav_path, spec).unwrap();
            let voice = generate_smoke_test_pcm_16k();
            for &s in &voice {
                let sample_i16 = (s * i16::MAX as f32).round() as i16;
                writer.write_sample(sample_i16).unwrap();
                writer.write_sample(sample_i16).unwrap();
            }
            writer.finalize().unwrap();
        }

        let segs = mgr
            .transcribe_wav_file_with_preset(&wav_path, "zh", AsrPreset::RemoteApi, &cfg)
            .unwrap();
        server.join().unwrap();

        // 双轨出现完全相同文本，回声去重应保留系统纯净原声 AudioTrack::Other 一条
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].track, AudioTrack::Other);
        assert!(segs[0].text.contains("Redis"));
    }

    #[cfg(feature = "local-onnx")]
    #[test]
    fn funasr_nano_tokenizer_special_tokens_if_cached() {
        let tok_path = models_cache_dir()
            .join(FUNASR_NANO_CACHE_SUBDIR)
            .join(FUNASR_NANO_TOKENIZER_LOCAL);
        if !tok_path.exists() {
            return;
        }
        let tok = tokenizers::Tokenizer::from_file(&tok_path).unwrap();
        assert_eq!(tok.token_to_id("<|endoftext|>"), Some(151643));
        assert_eq!(tok.token_to_id("<|im_start|>"), Some(151644));
        assert_eq!(tok.token_to_id("<|im_end|>"), Some(151645));
        let enc = tok
            .encode("<|im_start|>system\nYou are a helpful assistant.<|im_end|>\n", false)
            .unwrap();
        assert_eq!(enc.get_ids().first().copied(), Some(151644));
        assert!(enc.get_ids().contains(&151645));
    }

    #[test]
    fn load_tokens_table_ignores_oversized_ids() {
        let raw = "<blank> 0\n正常 5\n恶意 999999999999\n";
        let table = load_tokens_table(raw);
        assert_eq!(table.len(), 6);
        assert_eq!(table[0], "<blank>");
        assert_eq!(table[5], "正常");
    }

    #[test]
    fn streaming_linear_resampler_matches_batch_resample() {
        // 48kHz -> 16kHz，分块输入与整段输入结果应一致
        let src: Vec<f32> = (0..48_000)
            .map(|i| (2.0 * std::f32::consts::PI * 300.0 * (i as f32 / 48_000.0)).sin())
            .collect();
        let batch = resample_linear(&src, 48_000, 16_000);

        let mut resampler = StreamingLinearResampler::new(48_000, 16_000);
        let mut streamed = Vec::new();
        for chunk in src.chunks(1000) {
            resampler.push_chunk(chunk, &mut streamed);
        }
        resampler.finish(&mut streamed);

        assert_eq!(streamed.len(), batch.len());
        for (a, b) in streamed.iter().zip(batch.iter()) {
            assert!((a - b).abs() < 1e-4, "mismatch {} vs {}", a, b);
        }

        // 44.1kHz -> 16kHz（非整数倍比值）多块流式重采样，验证基于 out_index 无浮点累积漂移
        let src_441: Vec<f32> = (0..441_000)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * (i as f32 / 44_100.0)).sin())
            .collect();
        let batch_441 = resample_linear(&src_441, 44_100, 16_000);
        let mut resampler_441 = StreamingLinearResampler::new(44_100, 16_000);
        let mut streamed_441 = Vec::new();
        for chunk in src_441.chunks(1373) {
            resampler_441.push_chunk(chunk, &mut streamed_441);
        }
        resampler_441.finish(&mut streamed_441);
        assert_eq!(streamed_441.len(), batch_441.len());
        for (idx, (a, b)) in streamed_441.iter().zip(batch_441.iter()).enumerate() {
            assert!(
                (a - b).abs() < 1e-4,
                "44.1kHz drift at {}: {} vs {}",
                idx,
                a,
                b
            );
        }
    }

    #[test]
    fn vad_push_samples_linear_complexity_on_large_buffer() {
        // 构造 3 分钟 16kHz 音频（2,880,000 samples），验证无 O(N^2) 退化且正确切段
        let mut vad = SileroVadStream::energy_fallback(0.05, VadConfig::default());
        let mut pcm = vec![0.0f32; ASR_SAMPLE_RATE * 180];
        // 在第 10s 和第 100s 分别写入 1s 语音
        let voice = generate_smoke_test_pcm_16k();
        pcm[ASR_SAMPLE_RATE * 10..ASR_SAMPLE_RATE * 11].copy_from_slice(&voice);
        pcm[ASR_SAMPLE_RATE * 100..ASR_SAMPLE_RATE * 101].copy_from_slice(&voice);

        let start = Instant::now();
        let segs = vad.push_samples(&pcm).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(segs.len(), 2);
        assert!(
            elapsed < Duration::from_secs(2),
            "VAD push_samples took too long: {:?}",
            elapsed
        );
    }

    #[test]
    fn transcribe_wav_file_with_progress_respects_cancel_flag() {
        let dir = env::temp_dir().join(format!(
            "mote_asr_cancel_test_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let wav_path = dir.join("dummy.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: ASR_SAMPLE_RATE as u32,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&wav_path, spec).unwrap();
        for _ in 0..ASR_SAMPLE_RATE {
            writer.write_sample(0i16).unwrap();
        }
        writer.finalize().unwrap();

        let mgr = LocalAsrManager::new(
            dir.join("models"),
            None,
            AsrPreset::SenseVoiceSmallInt8,
        );
        let cfg = GlobalConfig::default();
        let cancel = AtomicBool::new(true);
        let mut callback_count = 0usize;
        let res = mgr.transcribe_wav_file_with_progress(
            &wav_path,
            "auto",
            AsrPreset::SenseVoiceSmallInt8,
            &cfg,
            Some(&cancel),
            |_| {
                callback_count += 1;
            },
        );
        let err_msg = res.unwrap_err().to_string();
        assert!(
            err_msg.contains(TRANSCRIBE_CANCELLED_MARKER),
            "expected cancel marker, got: {}",
            err_msg
        );
        assert_eq!(callback_count, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_asr_client_cancels_quickly_during_retry_backoff() {
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 5\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let client = RemoteAsrClient::new(
            format!("http://{}", addr),
            None,
            "whisper-1".into(),
            None,
        )
        .unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(180));
            cancel_trigger.store(true, Ordering::Release);
        });

        let pcm = generate_smoke_test_pcm_16k();
        let start = Instant::now();
        let err = client
            .transcribe_pcm_16k_cancellable(&pcm, "zh", Some(&cancel))
            .expect_err("must cancel during retry backoff");
        let elapsed = start.elapsed();

        trigger.join().unwrap();
        server.join().unwrap();

        assert!(
            err.to_string().contains(TRANSCRIBE_CANCELLED_MARKER),
            "expected cancel marker, got: {}",
            err
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "cancel during 5s Retry-After took too long: {:?}",
            elapsed
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1, "must not fire second attempt after cancel");
    }

    #[test]
    fn remote_asr_progress_is_monotonic_and_batch_short_circuits_on_failure() {
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;

        // 构造含 8 段短语音的 16kHz 单声道 WAV（每段 0.5s 语音 + 1.0s 静音，共 12.5s）
        let dir = env::temp_dir().join(format!(
            "mote_asr_remote_batch_test_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        let wav_path = dir.join("multi_seg.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: ASR_SAMPLE_RATE as u32,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let voice = generate_smoke_test_pcm_16k();
        let half_sec = &voice[..ASR_SAMPLE_RATE / 2];
        let mut writer = hound::WavWriter::create(&wav_path, spec).unwrap();
        for _ in 0..8 {
            for _ in 0..(ASR_SAMPLE_RATE / 2) {
                writer.write_sample(0i16).unwrap();
            }
            for &s in half_sec {
                writer
                    .write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                    .unwrap();
            }
            for _ in 0..(ASR_SAMPLE_RATE / 2) {
                writer.write_sample(0i16).unwrap();
            }
        }
        writer.finalize().unwrap();

        // 辅助函数：将 accepted socket 设为阻塞并读完整 HTTP 请求（含 Content-Length），避免 macOS 继承 nonblocking 导致半包/RST
        fn read_full_http_request(stream: &mut std::net::TcpStream) {
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut req = Vec::with_capacity(4096);
            let mut buf = [0u8; 4096];
            let mut expected_total: Option<usize> = None;
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        req.extend_from_slice(&buf[..n]);
                        if expected_total.is_none() {
                            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                let header_end = pos + 4;
                                let header_str = String::from_utf8_lossy(&req[..header_end]);
                                let content_len = header_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        if k.eq_ignore_ascii_case("content-length") {
                                            v.trim().parse::<usize>().ok()
                                        } else {
                                            None
                                        }
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(header_end + content_len);
                            }
                        }
                        if let Some(total) = expected_total {
                            if req.len() >= total {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        }

        // 1. 正常场景：验证进度严格单调不减，且在批刷出前未提前冲到 99%
        let listener_ok = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_ok = listener_ok.local_addr().unwrap();
        let stop_ok = Arc::new(AtomicBool::new(false));
        let stop_ok_srv = Arc::clone(&stop_ok);
        listener_ok.set_nonblocking(true).unwrap();

        let srv_ok = thread::spawn(move || {
            let mut idx = 0usize;
            while !stop_ok_srv.load(Ordering::Acquire) {
                match listener_ok.accept() {
                    Ok((mut stream, _)) => {
                        idx += 1;
                        read_full_http_request(&mut stream);
                        let body = format!(r#"{{"text":"第{}段内容"}}"#, idx);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let mgr = LocalAsrManager::new(dir.join("models"), None, AsrPreset::RemoteApi);
        let mut cfg = GlobalConfig::default();
        cfg.asr_api_base_url = Some(format!("http://{}", addr_ok));
        cfg.asr_api_model = Some("whisper-1".into());

        let mut updates: Vec<TranscribeProgressUpdate> = Vec::new();
        let segs = mgr
            .transcribe_wav_file_with_progress(
                &wav_path,
                "zh",
                AsrPreset::RemoteApi,
                &cfg,
                None,
                |u| updates.push(u),
            )
            .unwrap();
        stop_ok.store(true, Ordering::Release);
        srv_ok.join().unwrap();

        assert!(!segs.is_empty());
        assert!(!updates.is_empty());
        for w in updates.windows(2) {
            assert!(
                w[1].processed_ms >= w[0].processed_ms,
                "processed_ms regressed: {} -> {}",
                w[0].processed_ms,
                w[1].processed_ms
            );
            assert!(
                w[1].percent >= w[0].percent,
                "percent regressed: {} -> {}",
                w[0].percent,
                w[1].percent
            );
        }
        // 在任何一条 new_segments 出现之前，百分比绝不应提前冲到 99%
        if let Some(first_seg_pos) = updates.iter().position(|u| !u.new_segments.is_empty()) {
            for pre in &updates[..first_seg_pos] {
                assert!(
                    pre.percent < 99,
                    "remote progress jumped to {}% before first remote batch completed",
                    pre.percent
                );
            }
        }
        assert_eq!(updates.last().unwrap().percent, 100);

        // 2. 失败短路场景：首个请求返回 HTTP 400（不可重试），验证批内短路不会跑完所有 8 段
        let listener_err = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr_err = listener_err.local_addr().unwrap();
        let err_hits = Arc::new(AtomicUsize::new(0));
        let err_hits_srv = Arc::clone(&err_hits);
        let stop_err = Arc::new(AtomicBool::new(false));
        let stop_err_srv = Arc::clone(&stop_err);
        listener_err.set_nonblocking(true).unwrap();

        let srv_err = thread::spawn(move || {
            while !stop_err_srv.load(Ordering::Acquire) {
                match listener_err.accept() {
                    Ok((mut stream, _)) => {
                        let n = err_hits_srv.fetch_add(1, Ordering::SeqCst) + 1;
                        read_full_http_request(&mut stream);
                        // 第 1 个请求立刻返回 400，后续如果还有并发在途请求稍作延迟
                        if n > 1 {
                            thread::sleep(Duration::from_millis(80));
                        }
                        let body = "invalid audio";
                        let resp = format!(
                            "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        cfg.asr_api_base_url = Some(format!("http://{}", addr_err));
        let fail_res = mgr.transcribe_wav_file_with_progress(
            &wav_path,
            "zh",
            AsrPreset::RemoteApi,
            &cfg,
            None,
            |_| {},
        );
        stop_err.store(true, Ordering::Release);
        srv_err.join().unwrap();

        let err_msg = fail_res.expect_err("HTTP 400 must fail batch").to_string();
        assert!(err_msg.contains("HTTP 400"), "unexpected error: {}", err_msg);
        // 并发数最多 4，短路生效后总请求数必然严格小于全部 8 段（<= 4）
        assert!(
            err_hits.load(Ordering::SeqCst) <= 4,
            "batch did not short-circuit, hit count={}",
            err_hits.load(Ordering::SeqCst)
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
