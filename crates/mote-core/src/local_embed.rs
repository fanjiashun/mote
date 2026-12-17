use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::{models_cache_dir, EmbeddingPreset, GlobalConfig};
#[cfg(feature = "local-onnx")]
use crate::embedder::l2_normalize;
use crate::embedder::{Embedder, LocalLexicalEmbedder};
use crate::error::{MoteError, Result};
use crate::llm::RemoteHttpEmbedder;

#[cfg(feature = "local-onnx")]
use fastembed::{
    InitOptionsUserDefined, OutputKey, Pooling, QuantizationMode, TextEmbedding, TokenizerFiles,
    UserDefinedEmbeddingModel,
};

pub const DEFAULT_HF_ENDPOINT: &str = "https://huggingface.co";
pub const DEFAULT_IDLE_UNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelFileSpec {
    /// 仓库内的相对路径，如 `onnx/model_q4.onnx`
    pub remote_path: String,
    /// 保存在本地模型目录内的文件名，如 `model_q4.onnx`
    pub local_name: String,
    /// 是否必须存在才能启动本地推理
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModelPresetInfo {
    pub preset: EmbeddingPreset,
    pub id: String,
    pub display_name: String,
    pub repo_id: String,
    pub filename: String,
    pub dims: usize,
    pub max_context_tokens: usize,
    pub approx_size_mb: u32,
    pub description: String,
    pub download_url: String,
    pub cache_path: PathBuf,
    pub cache_dir: PathBuf,
    pub downloaded: bool,
    pub local_size_bytes: Option<u64>,
    pub files: Vec<ModelFileSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveEmbeddingStatus {
    /// "local-onnx" | "remote-http" | "local-lexical"
    pub active_engine: String,
    pub active_model_id: String,
    pub configured_preset: EmbeddingPreset,
    pub is_dense_semantic: bool,
    pub onnx_compiled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelPresetsSnapshot {
    pub status: ActiveEmbeddingStatus,
    pub presets: Vec<LocalModelPresetInfo>,
    pub hf_endpoint: String,
    pub cache_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDownloadProgress {
    pub preset: EmbeddingPreset,
    pub model_id: String,
    /// "downloading" | "reindexing" | "completed" | "error"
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

/// 本地轻量向量模型管理器：
/// 负责三档模型预设元信息、~/.config/mote/models/ 本地缓存校验、带进度流式下载、
/// HF_ENDPOINT 镜像源构造与按需构建真实 ONNX / 远端 HTTP / 词项兜底 Embedder。
#[derive(Debug, Clone)]
pub struct LocalModelManager {
    cache_dir: PathBuf,
    hf_endpoint: Option<String>,
}

impl LocalModelManager {
    pub fn new(cache_dir: PathBuf, hf_endpoint: Option<String>) -> Self {
        Self {
            cache_dir,
            hf_endpoint: hf_endpoint
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty()),
        }
    }

    pub fn from_config(cfg: &GlobalConfig) -> Self {
        Self::new(models_cache_dir(), cfg.hf_endpoint.clone())
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn ensure_cache_dir(&self) -> Result<PathBuf> {
        fs::create_dir_all(&self.cache_dir)?;
        Ok(self.cache_dir.clone())
    }

    /// 镜像源优先级：显式配置 > 环境变量 `HF_ENDPOINT` > 默认 `https://huggingface.co`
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

    pub fn build_download_url(&self, repo_id: &str, filename: &str) -> String {
        if repo_id.is_empty() || filename.is_empty() {
            return String::new();
        }
        let endpoint = self.effective_hf_endpoint();
        format!(
            "{}/{}/resolve/main/{}",
            endpoint.trim_end_matches('/'),
            repo_id.trim_matches('/'),
            filename.trim_start_matches('/')
        )
    }

    fn preset_files(preset: &EmbeddingPreset) -> Vec<ModelFileSpec> {
        let tokenizer_common = || {
            vec![
                ModelFileSpec {
                    remote_path: "tokenizer.json".into(),
                    local_name: "tokenizer.json".into(),
                    required: true,
                },
                ModelFileSpec {
                    remote_path: "config.json".into(),
                    local_name: "config.json".into(),
                    required: true,
                },
                ModelFileSpec {
                    remote_path: "tokenizer_config.json".into(),
                    local_name: "tokenizer_config.json".into(),
                    required: true,
                },
                ModelFileSpec {
                    remote_path: "special_tokens_map.json".into(),
                    local_name: "special_tokens_map.json".into(),
                    required: false,
                },
            ]
        };

        match preset {
            EmbeddingPreset::EmbeddingGemma300mQ4 => {
                let mut files = vec![
                    ModelFileSpec {
                        remote_path: "onnx/model_q4.onnx".into(),
                        local_name: "model_q4.onnx".into(),
                        required: true,
                    },
                    ModelFileSpec {
                        remote_path: "onnx/model_q4.onnx_data".into(),
                        local_name: "model_q4.onnx_data".into(),
                        required: true,
                    },
                ];
                files.extend(tokenizer_common());
                files
            }
            EmbeddingPreset::BgeSmallZhV15Int8 => {
                let mut files = vec![ModelFileSpec {
                    remote_path: "onnx/model_quantized.onnx".into(),
                    local_name: "model_quantized.onnx".into(),
                    required: true,
                }];
                files.extend(tokenizer_common());
                files
            }
            EmbeddingPreset::Qwen3Embedding06bQ4 => {
                let mut files = vec![ModelFileSpec {
                    remote_path: "onnx/model_q4.onnx".into(),
                    local_name: "model_q4.onnx".into(),
                    required: true,
                }];
                files.extend(tokenizer_common());
                files
            }
            EmbeddingPreset::LexicalOnly => Vec::new(),
        }
    }

    pub fn preset_info(&self, preset: &EmbeddingPreset) -> LocalModelPresetInfo {
        let (id, display_name, repo_id, filename, dims, max_context_tokens, approx_size_mb, description) =
            match preset {
                EmbeddingPreset::EmbeddingGemma300mQ4 => (
                    "embeddinggemma-300m-q4",
                    "EmbeddingGemma-300M (Q4 · 默认均衡)",
                    "onnx-community/embeddinggemma-300m-ONNX",
                    "onnx/model_q4.onnx",
                    512,
                    2048,
                    220,
                    "默认推荐：2048 长上下文覆盖 95% 笔记免切块，中英混写表现均衡，空闲 60s 自动卸载释放内存。",
                ),
                EmbeddingPreset::BgeSmallZhV15Int8 => (
                    "bge-small-zh-v1.5-int8",
                    "bge-small-zh-v1.5 (INT8 · 极致轻量)",
                    "Xenova/bge-small-zh-v1.5",
                    "onnx/model_quantized.onnx",
                    512,
                    512,
                    25,
                    "极致轻量：约 25MB 体积，极速下载与加载，适合纯中文碎片速记与低内存设备。",
                ),
                EmbeddingPreset::Qwen3Embedding06bQ4 => (
                    "qwen3-embedding-0.6b-q4",
                    "Qwen3-Embedding-0.6B (Q4 · 长文代码高精)",
                    "onnx-community/Qwen3-Embedding-0.6B-ONNX",
                    "onnx/model_q4.onnx",
                    1024,
                    32768,
                    380,
                    "高精度档：支持超长上下文与顶级中文/代码语义召回，约 380MB。",
                ),
                EmbeddingPreset::LexicalOnly => (
                    "local-lexical-hash-v1",
                    "本地词项引擎（零模型下载）",
                    "",
                    "",
                    512,
                    8192,
                    0,
                    "零权重纯离线词项+2-gram 特征向量，无模型下载开销，毫秒级响应。",
                ),
            };

        let files = Self::preset_files(preset);
        let model_dir = if *preset == EmbeddingPreset::LexicalOnly {
            self.cache_dir.clone()
        } else {
            self.cache_dir.join(id)
        };
        let cache_path = if *preset == EmbeddingPreset::LexicalOnly {
            self.cache_dir.clone()
        } else {
            model_dir.join(Path::new(filename).file_name().unwrap_or_default())
        };

        let (downloaded, local_size_bytes) = if *preset == EmbeddingPreset::LexicalOnly {
            (true, Some(0))
        } else {
            let mut all_required_ok = !files.is_empty();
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
            )
        };

        LocalModelPresetInfo {
            preset: preset.clone(),
            id: id.to_string(),
            display_name: display_name.to_string(),
            repo_id: repo_id.to_string(),
            filename: filename.to_string(),
            dims,
            max_context_tokens,
            approx_size_mb,
            description: description.to_string(),
            download_url: self.build_download_url(repo_id, filename),
            cache_path,
            cache_dir: model_dir,
            downloaded,
            local_size_bytes,
            files,
        }
    }

    /// 列出全部本地模型预设的完整元信息与当前本地缓存状态
    pub fn list_presets(&self) -> Vec<LocalModelPresetInfo> {
        vec![
            self.preset_info(&EmbeddingPreset::EmbeddingGemma300mQ4),
            self.preset_info(&EmbeddingPreset::BgeSmallZhV15Int8),
            self.preset_info(&EmbeddingPreset::Qwen3Embedding06bQ4),
            self.preset_info(&EmbeddingPreset::LexicalOnly),
        ]
    }

    pub fn is_preset_downloaded(&self, preset: &EmbeddingPreset) -> bool {
        self.preset_info(preset).downloaded
    }

    /// 返回当前实际生效的语义引擎真相状态（彻底避免 UI 误导“假就绪”）
    pub fn active_status(&self, cfg: &GlobalConfig) -> ActiveEmbeddingStatus {
        let onnx_compiled = cfg!(feature = "local-onnx");
        if let Some(remote) = RemoteHttpEmbedder::from_config(cfg) {
            return ActiveEmbeddingStatus {
                active_engine: "remote-http".to_string(),
                active_model_id: remote.model_id().to_string(),
                configured_preset: cfg.embedding_preset.clone(),
                is_dense_semantic: true,
                onnx_compiled,
                fallback_reason: None,
            };
        }

        if cfg.embedding_preset == EmbeddingPreset::LexicalOnly {
            return ActiveEmbeddingStatus {
                active_engine: "local-lexical".to_string(),
                active_model_id: "local-lexical-hash-v1".to_string(),
                configured_preset: cfg.embedding_preset.clone(),
                is_dense_semantic: false,
                onnx_compiled,
                fallback_reason: None,
            };
        }

        let info = self.preset_info(&cfg.embedding_preset);
        if onnx_compiled && info.downloaded {
            ActiveEmbeddingStatus {
                active_engine: "local-onnx".to_string(),
                active_model_id: info.id,
                configured_preset: cfg.embedding_preset.clone(),
                is_dense_semantic: true,
                onnx_compiled,
                fallback_reason: None,
            }
        } else {
            let reason = if !onnx_compiled {
                "当前构建未启用 local-onnx 特性，已降级为本地词项引擎".to_string()
            } else {
                format!(
                    "{} 尚未下载到本地，当前自动降级为 0MB 本地词项兜底引擎",
                    info.display_name
                )
            };
            ActiveEmbeddingStatus {
                active_engine: "local-lexical".to_string(),
                active_model_id: "local-lexical-hash-v1".to_string(),
                configured_preset: cfg.embedding_preset.clone(),
                is_dense_semantic: false,
                onnx_compiled,
                fallback_reason: Some(reason),
            }
        }
    }

    pub fn snapshot(&self, cfg: &GlobalConfig) -> ModelPresetsSnapshot {
        ModelPresetsSnapshot {
            status: self.active_status(cfg),
            presets: self.list_presets(),
            hf_endpoint: self.effective_hf_endpoint(),
            cache_dir: self.cache_dir.clone(),
        }
    }

    /// 流式下载指定本地模型预设（支持自定义镜像源、原子落盘、已完成文件断点跳过与实时进度回调）
    pub fn download_preset_with_progress<F>(
        &self,
        preset: &EmbeddingPreset,
        mut on_progress: F,
    ) -> Result<LocalModelPresetInfo>
    where
        F: FnMut(ModelDownloadProgress),
    {
        if *preset == EmbeddingPreset::LexicalOnly {
            return Ok(self.preset_info(preset));
        }

        let info = self.preset_info(preset);
        fs::create_dir_all(&info.cache_dir)?;

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(20))
            .timeout_read(Duration::from_secs(120))
            .build();

        let total_files = info.files.len();
        let estimated_total = (info.approx_size_mb as u64).max(1) * 1024 * 1024;
        let mut cumulative_downloaded: u64 = 0;

        for (idx, file_spec) in info.files.iter().enumerate() {
            let dest_path = info.cache_dir.join(&file_spec.local_name);
            if let Ok(meta) = fs::metadata(&dest_path) {
                if meta.is_file() && meta.len() > 0 {
                    cumulative_downloaded += meta.len();
                    on_progress(ModelDownloadProgress {
                        preset: preset.clone(),
                        model_id: info.id.clone(),
                        stage: "downloading".into(),
                        file_name: file_spec.local_name.clone(),
                        file_index: idx + 1,
                        total_files,
                        downloaded_bytes: cumulative_downloaded,
                        total_bytes: estimated_total.max(cumulative_downloaded),
                        percent: ((cumulative_downloaded as f64
                            / estimated_total.max(cumulative_downloaded) as f64)
                            * 100.0)
                            .min(99.0),
                        message: Some(format!("已存在缓存，跳过 {}", file_spec.local_name)),
                    });
                    continue;
                }
            }

            let url = self.build_download_url(&info.repo_id, &file_spec.remote_path);
            let mut last_err = None;
            let mut resp_opt = None;
            for attempt in 0..3u32 {
                match agent.get(&url).call() {
                    Ok(r) => {
                        resp_opt = Some(r);
                        break;
                    }
                    Err(ureq::Error::Status(404, _)) if !file_spec.required => {
                        resp_opt = None;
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
            if let Some(e) = last_err {
                return Err(MoteError::Llm(format!(
                    "下载模型文件 {} 失败 ({}): {}（可在设置中切换国内镜像 https://hf-mirror.com）",
                    file_spec.local_name, url, e
                )));
            }
            let Some(resp) = resp_opt else {
                // 可选文件（如部分仓库无 special_tokens_map.json）安全跳过
                continue;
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

            let tmp_path = info.cache_dir.join(format!(".{}.part", file_spec.local_name));
            let mut reader = resp.into_reader();
            let mut out = File::create(&tmp_path)?;
            let mut buf = [0u8; 64 * 1024];
            let mut last_emit = Instant::now() - Duration::from_secs(1);
            let mut file_written: u64 = 0;

            let copy_result: std::io::Result<()> = (|| {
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
                        on_progress(ModelDownloadProgress {
                            preset: preset.clone(),
                            model_id: info.id.clone(),
                            stage: "downloading".into(),
                            file_name: file_spec.local_name.clone(),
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

            if let Err(e) = copy_result {
                let _ = fs::remove_file(&tmp_path);
                return Err(e.into());
            }

            if file_written == 0 || (content_len > 0 && file_written != content_len) {
                let _ = fs::remove_file(&tmp_path);
                return Err(MoteError::Llm(format!(
                    "模型文件 {} 下载不完整（实际 {} 字节，期望 {} 字节），已清理损坏临时文件，请重试",
                    file_spec.local_name, file_written, content_len
                )));
            }

            fs::rename(&tmp_path, &dest_path)?;

            let denom = target_total.max(cumulative_downloaded).max(1);
            on_progress(ModelDownloadProgress {
                preset: preset.clone(),
                model_id: info.id.clone(),
                stage: "downloading".into(),
                file_name: file_spec.local_name.clone(),
                file_index: idx + 1,
                total_files,
                downloaded_bytes: cumulative_downloaded,
                total_bytes: denom,
                percent: ((cumulative_downloaded as f64 / denom as f64) * 100.0).min(99.0),
                message: Some(format!("已下载 {}", file_spec.local_name)),
            });
        }

        let refreshed = self.preset_info(preset);
        if !refreshed.downloaded {
            return Err(MoteError::Llm(format!(
                "模型 {} 下载完成但校验缺失必需文件，请重试",
                refreshed.display_name
            )));
        }
        Ok(refreshed)
    }

    /// 清理指定本地模型的缓存目录以释放磁盘空间
    pub fn delete_preset_cache(&self, preset: &EmbeddingPreset) -> Result<u64> {
        if *preset == EmbeddingPreset::LexicalOnly {
            return Ok(0);
        }
        let info = self.preset_info(preset);
        let freed = info.local_size_bytes.unwrap_or(0);
        if info.cache_dir.exists() {
            fs::remove_dir_all(&info.cache_dir)?;
        }
        Ok(freed)
    }

    #[cfg(feature = "local-onnx")]
    fn build_idle_onnx_embedder(&self, cfg: &GlobalConfig) -> Option<IdleManagedEmbedder> {
        if cfg.embedding_preset == EmbeddingPreset::LexicalOnly {
            return None;
        }
        let info = self.preset_info(&cfg.embedding_preset);
        if !info.downloaded {
            return None;
        }
        let preset = cfg.embedding_preset.clone();
        let model_dir = info.cache_dir.clone();
        let model_id = info.id.clone();
        let dims = info.dims;
        Some(IdleManagedEmbedder::new_fallible(
            model_id,
            dims,
            true,
            DEFAULT_IDLE_UNLOAD_TIMEOUT,
            move || match OnnxLocalEmbedder::load(&preset, &model_dir) {
                Ok(onnx) => Some(Box::new(onnx) as Box<dyn Embedder>),
                Err(err) => {
                    eprintln!(
                        "[mote-core] 加载本地 ONNX 模型 {:?} 失败，本次跳过向量写入以避免污染语义索引: {}",
                        preset, err
                    );
                    None
                }
            },
        ))
    }

    /// 根据配置构建 Embedder：
    /// 1. 若配置了远端 HTTP Embedding，直通返回 `RemoteHttpEmbedder`（零全局锁、无闲置 reaper 线程，支持高并发请求）；
    /// 2. 若所选本地 ONNX 模型已下载且启用 `local-onnx` 特性，按需装载带 60 秒空闲卸载的 `OnnxLocalEmbedder`；
    /// 3. 否则直通降级为 0MB `LocalLexicalEmbedder`（无锁无后台线程开销）。
    pub fn build_embedder(&self, cfg: &GlobalConfig) -> Box<dyn Embedder> {
        if let Some(remote) = RemoteHttpEmbedder::from_config(cfg) {
            return Box::new(remote);
        }
        #[cfg(feature = "local-onnx")]
        if let Some(idle_onnx) = self.build_idle_onnx_embedder(cfg) {
            return Box::new(idle_onnx);
        }
        Box::new(LocalLexicalEmbedder::default())
    }

    /// 构建可跨线程、跨 Vault/Watcher 共享的全局单例 `Arc<dyn Embedder>`
    pub fn build_shared_embedder(&self, cfg: &GlobalConfig) -> Arc<dyn Embedder> {
        if let Some(remote) = RemoteHttpEmbedder::from_config(cfg) {
            return Arc::new(remote);
        }
        #[cfg(feature = "local-onnx")]
        if let Some(idle_onnx) = self.build_idle_onnx_embedder(cfg) {
            return Arc::new(idle_onnx);
        }
        Arc::new(LocalLexicalEmbedder::default())
    }
}

/// 真实本地 ONNX Runtime 稠密语义向量推理器（基于 `fastembed` + Apple CoreML/CPU 自动加速）
#[cfg(feature = "local-onnx")]
pub struct OnnxLocalEmbedder {
    preset: EmbeddingPreset,
    model_id: String,
    target_dims: usize,
    engine: Mutex<TextEmbedding>,
}

#[cfg(feature = "local-onnx")]
impl OnnxLocalEmbedder {
    pub fn load(preset: &EmbeddingPreset, model_dir: &Path) -> Result<Self> {
        let (model_id, onnx_name, external_data_name, target_dims, max_length, pooling, output_key) =
            match preset {
                EmbeddingPreset::EmbeddingGemma300mQ4 => (
                    "embeddinggemma-300m-q4",
                    "model_q4.onnx",
                    Some("model_q4.onnx_data"),
                    512usize, // Matryoshka 无损截断至 512 维，省存储并提速
                    2048usize,
                    None,
                    Some(OutputKey::ByName("sentence_embedding")),
                ),
                EmbeddingPreset::BgeSmallZhV15Int8 => (
                    "bge-small-zh-v1.5-int8",
                    "model_quantized.onnx",
                    None,
                    512usize,
                    512usize,
                    Some(Pooling::Cls),
                    None,
                ),
                EmbeddingPreset::Qwen3Embedding06bQ4 => (
                    "qwen3-embedding-0.6b-q4",
                    "model_q4.onnx",
                    None,
                    1024usize,
                    2048usize, // 端侧安全上限 2048 防长文峰值 OOM
                    Some(Pooling::Mean),
                    None,
                ),
                EmbeddingPreset::LexicalOnly => {
                    return Err(MoteError::Config("LexicalOnly is not an ONNX model".into()));
                }
            };

        let onnx_bytes = fs::read(model_dir.join(onnx_name))?;
        let tokenizer_file = fs::read(model_dir.join("tokenizer.json"))?;
        let config_file = fs::read(model_dir.join("config.json"))?;
        let tokenizer_config_file = fs::read(model_dir.join("tokenizer_config.json"))?;
        let special_tokens_map_file = fs::read(model_dir.join("special_tokens_map.json"))
            .unwrap_or_else(|_| b"{}".to_vec());

        let tokenizer_files = TokenizerFiles {
            tokenizer_file,
            config_file,
            special_tokens_map_file,
            tokenizer_config_file,
        };

        let mut user_model = UserDefinedEmbeddingModel::new(onnx_bytes, tokenizer_files)
            .with_quantization(QuantizationMode::None);
        if let Some(p) = pooling {
            user_model = user_model.with_pooling(p);
        }
        user_model.output_key = output_key;

        if let Some(ext_name) = external_data_name {
            let ext_bytes = fs::read(model_dir.join(ext_name))?;
            user_model = user_model.with_external_initializer(ext_name.to_string(), ext_bytes);
        }

        let ort_env = crate::local_asr::shared_ort_environment()?;
        let options = InitOptionsUserDefined::new()
            .with_max_length(max_length)
            .with_environment(ort_env);
        let engine = TextEmbedding::try_new_from_user_defined(user_model, options)
            .map_err(|e| MoteError::Llm(format!("初始化本地 ONNX 推理引擎失败: {}", e)))?;

        Ok(Self {
            preset: preset.clone(),
            model_id: model_id.to_string(),
            target_dims,
            engine: Mutex::new(engine),
        })
    }

    fn format_document(&self, text: &str) -> String {
        let trimmed = text.trim();
        match self.preset {
            EmbeddingPreset::EmbeddingGemma300mQ4 => format!("title: none | text: {}", trimmed),
            _ => trimmed.to_string(),
        }
    }

    fn format_query(&self, query: &str) -> String {
        let trimmed = query.trim();
        match self.preset {
            EmbeddingPreset::EmbeddingGemma300mQ4 => {
                format!("task: search result | query: {}", trimmed)
            }
            EmbeddingPreset::BgeSmallZhV15Int8 => {
                format!("为这个句子生成表示以用于检索相关文章：{}", trimmed)
            }
            EmbeddingPreset::Qwen3Embedding06bQ4 => {
                format!(
                    "Instruct: Given a personal note query, retrieve relevant notes\nQuery: {}",
                    trimmed
                )
            }
            EmbeddingPreset::LexicalOnly => trimmed.to_string(),
        }
    }

    fn try_embed_formatted(&self, formatted: String) -> Option<Vec<f32>> {
        let Ok(mut engine) = self.engine.lock() else {
            return None;
        };
        match engine.embed(vec![formatted], Some(1)) {
            Ok(mut out) if !out.is_empty() => {
                let mut vec = out.swap_remove(0);
                if vec.len() > self.target_dims {
                    vec.truncate(self.target_dims);
                }
                l2_normalize(&mut vec);
                if crate::embedder::is_valid_vector(&vec) {
                    Some(vec)
                } else {
                    None
                }
            }
            Err(err) => {
                eprintln!("[mote-core] ONNX 推理异常 ({}): {}", self.model_id, err);
                None
            }
            _ => None,
        }
    }
}

#[cfg(feature = "local-onnx")]
impl Embedder for OnnxLocalEmbedder {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dims(&self) -> usize {
        self.target_dims
    }

    fn is_dense_semantic(&self) -> bool {
        true
    }

    fn embed_document(&self, text: &str) -> Vec<f32> {
        self.try_embed_document(text)
            .unwrap_or_else(|| vec![0.0; self.target_dims])
    }

    fn embed_query(&self, query: &str) -> Vec<f32> {
        self.try_embed_query(query)
            .unwrap_or_else(|| vec![0.0; self.target_dims])
    }

    fn try_embed_document(&self, text: &str) -> Option<Vec<f32>> {
        if text.trim().is_empty() {
            return None;
        }
        self.try_embed_formatted(self.format_document(text))
    }

    fn try_embed_query(&self, query: &str) -> Option<Vec<f32>> {
        if query.trim().is_empty() {
            return None;
        }
        self.try_embed_formatted(self.format_query(query))
    }

    fn try_embed_documents_batch(&self, texts: &[String]) -> Vec<Option<Vec<f32>>> {
        if texts.is_empty() {
            return Vec::new();
        }
        let mut results: Vec<Option<Vec<f32>>> = vec![None; texts.len()];
        let mut valid: Vec<(usize, String, usize)> = Vec::with_capacity(texts.len());
        for (idx, text) in texts.iter().enumerate() {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let est_tokens = estimate_embedding_tokens(trimmed);
            valid.push((idx, self.format_document(trimmed), est_tokens));
        }
        if valid.is_empty() {
            return results;
        }

        // 按估算长度升序排序 + token 预算动态分桶（Length-Sorted Dynamic Batching），
        // 避免长短文本混排导致 Transformer O(L^2) 无效 Padding 浪费。
        valid.sort_unstable_by_key(|&(_, _, est)| est);
        let lengths: Vec<usize> = valid.iter().map(|&(_, _, est)| est).collect();
        let ranges = plan_length_sorted_batches(&lengths, 32, 8192);

        let Ok(mut engine) = self.engine.lock() else {
            return results;
        };

        for (start, end) in ranges {
            let slice = &valid[start..end];
            let batch_size = slice.len();
            let batch_inputs: Vec<String> = slice.iter().map(|(_, s, _)| s.clone()).collect();

            match engine.embed(batch_inputs, Some(batch_size)) {
                Ok(vecs) if vecs.len() == batch_size => {
                    for ((orig_idx, _, _), mut vec) in slice.iter().zip(vecs.into_iter()) {
                        if vec.len() > self.target_dims {
                            vec.truncate(self.target_dims);
                        }
                        l2_normalize(&mut vec);
                        if crate::embedder::is_valid_vector(&vec) {
                            results[*orig_idx] = Some(vec);
                        }
                    }
                }
                Ok(vecs) => {
                    eprintln!(
                        "[mote-core] ONNX 批推理返回条数不匹配 ({}): expected {}, got {}",
                        self.model_id,
                        batch_size,
                        vecs.len()
                    );
                    let mut consecutive_failures = 0usize;
                    for (orig_idx, formatted, _) in slice {
                        match engine.embed(vec![formatted.clone()], Some(1)) {
                            Ok(mut out) if !out.is_empty() => {
                                consecutive_failures = 0;
                                let mut vec = out.swap_remove(0);
                                if vec.len() > self.target_dims {
                                    vec.truncate(self.target_dims);
                                }
                                l2_normalize(&mut vec);
                                if crate::embedder::is_valid_vector(&vec) {
                                    results[*orig_idx] = Some(vec);
                                }
                            }
                            _ => {
                                consecutive_failures += 1;
                                if consecutive_failures >= 2 {
                                    break;
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    eprintln!(
                        "[mote-core] ONNX 批推理异常 ({}): {}，尝试单条降级",
                        self.model_id, err
                    );
                    let mut consecutive_failures = 0usize;
                    for (orig_idx, formatted, _) in slice {
                        match engine.embed(vec![formatted.clone()], Some(1)) {
                            Ok(mut out) if !out.is_empty() => {
                                consecutive_failures = 0;
                                let mut vec = out.swap_remove(0);
                                if vec.len() > self.target_dims {
                                    vec.truncate(self.target_dims);
                                }
                                l2_normalize(&mut vec);
                                if crate::embedder::is_valid_vector(&vec) {
                                    results[*orig_idx] = Some(vec);
                                }
                            }
                            Err(single_err) => {
                                eprintln!(
                                    "[mote-core] ONNX 单条降级推理失败 ({}): {}",
                                    self.model_id, single_err
                                );
                                consecutive_failures += 1;
                                if consecutive_failures >= 2 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        results
    }
}

/// 估算用于动态分桶的近似 token 数（中文/多字节字符接近 1 token，ASCII 约 0.35 token）
#[cfg_attr(not(feature = "local-onnx"), allow(dead_code))]
fn estimate_embedding_tokens(text: &str) -> usize {
    let mut non_ascii = 0usize;
    let mut ascii = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    let est = non_ascii + (ascii + 2) / 3;
    est.clamp(8, 2048)
}

/// 针对已按估算长度升序排列的样本列表，按 `max_items` 与 `max_padded_tokens`（批内最大长度 × 批大小）
/// 规划动态分桶区间 `[start, end)`，防止长文本把大量短文本拖进高额 Padding 计算。
#[cfg_attr(not(feature = "local-onnx"), allow(dead_code))]
fn plan_length_sorted_batches(
    sorted_lengths: &[usize],
    max_items: usize,
    max_padded_tokens: usize,
) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let cap_items = max_items.max(1);
    let cap_tokens = max_padded_tokens.max(1);
    let mut cursor = 0usize;

    while cursor < sorted_lengths.len() {
        let mut end = cursor + 1;
        while end < sorted_lengths.len() && (end - cursor) < cap_items {
            let next_count = end - cursor + 1;
            // sorted_lengths 非递减，因此 sorted_lengths[end] 即该批最长样本
            let padded_cost = sorted_lengths[end].saturating_mul(next_count);
            if padded_cost > cap_tokens {
                break;
            }
            end += 1;
        }
        ranges.push((cursor, end));
        cursor = end;
    }

    ranges
}

struct IdleState {
    backend: Option<Arc<dyn Embedder>>,
    last_used: Option<Instant>,
    active_calls: usize,
    idle_timeout: Duration,
    loader: Box<dyn Fn() -> Option<Arc<dyn Embedder>> + Send + Sync>,
}

struct ActiveCallGuard {
    state: Arc<Mutex<IdleState>>,
}

impl Drop for ActiveCallGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.active_calls = guard.active_calls.saturating_sub(1);
            guard.last_used = Some(Instant::now());
        }
    }
}

/// 带空闲自动卸载能力的 Embedder 封装（默认 60 秒空闲释放底层 ONNX 模型内存，按需热加载；
/// 推理阶段释放外层状态锁并在调用结束后刷新 `last_used`，避免长批次阻塞前台或刚结束即被误卸载）
pub struct IdleManagedEmbedder {
    model_id: String,
    dims: usize,
    dense_semantic: bool,
    remote: bool,
    state: Arc<Mutex<IdleState>>,
}

impl IdleManagedEmbedder {
    pub fn new<F>(
        model_id: impl Into<String>,
        dims: usize,
        idle_timeout: Duration,
        loader: F,
    ) -> Self
    where
        F: Fn() -> Box<dyn Embedder> + Send + Sync + 'static,
    {
        Self::new_with_dense(model_id, dims, false, idle_timeout, loader)
    }

    pub fn new_with_dense<F>(
        model_id: impl Into<String>,
        dims: usize,
        dense_semantic: bool,
        idle_timeout: Duration,
        loader: F,
    ) -> Self
    where
        F: Fn() -> Box<dyn Embedder> + Send + Sync + 'static,
    {
        Self::new_fallible(model_id, dims, dense_semantic, idle_timeout, move || {
            Some(loader())
        })
    }

    pub fn new_fallible<F>(
        model_id: impl Into<String>,
        dims: usize,
        dense_semantic: bool,
        idle_timeout: Duration,
        loader: F,
    ) -> Self
    where
        F: Fn() -> Option<Box<dyn Embedder>> + Send + Sync + 'static,
    {
        let state = Arc::new(Mutex::new(IdleState {
            backend: None,
            last_used: None,
            active_calls: 0,
            idle_timeout,
            loader: Box::new(move || loader().map(Arc::<dyn Embedder>::from)),
        }));

        // 启动轻量弱引用守护线程：空闲超限且无在途推理时自动释放底层模型，对象 Drop 后线程自然退出
        let weak_state = Arc::downgrade(&state);
        let check_interval = (idle_timeout / 2)
            .max(Duration::from_millis(20))
            .min(Duration::from_secs(5));
        let _ = thread::Builder::new()
            .name("mote-embed-idle-reaper".to_string())
            .spawn(move || loop {
                thread::sleep(check_interval);
                let Some(strong) = weak_state.upgrade() else {
                    break;
                };
                let dropped = if let Ok(mut guard) = strong.lock() {
                    if guard.active_calls == 0 {
                        if let Some(last) = guard.last_used {
                            if guard.backend.is_some() && last.elapsed() >= guard.idle_timeout {
                                guard.backend.take()
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(old_backend) = dropped {
                    drop(old_backend);
                    crate::storage::release_unused_heap_memory();
                }
            });

        Self {
            model_id: model_id.into(),
            dims,
            dense_semantic,
            remote: false,
            state,
        }
    }

    pub fn with_remote(mut self, remote: bool) -> Self {
        self.remote = remote;
        self
    }

    pub fn with_default_lexical(idle_timeout: Duration) -> Self {
        let sample = LocalLexicalEmbedder::default();
        let model_id = sample.model_id().to_string();
        let dims = sample.dims();
        Self::new_with_dense(model_id, dims, false, idle_timeout, || {
            Box::new(LocalLexicalEmbedder::default())
        })
    }

    pub fn is_loaded(&self) -> bool {
        self.state
            .lock()
            .map(|g| g.backend.is_some())
            .unwrap_or(false)
    }

    pub fn idle_timeout(&self) -> Duration {
        self.state
            .lock()
            .map(|g| g.idle_timeout)
            .unwrap_or(DEFAULT_IDLE_UNLOAD_TIMEOUT)
    }

    pub fn unload_if_idle(&self) -> bool {
        let dropped = if let Ok(mut guard) = self.state.lock() {
            if guard.active_calls == 0 {
                if let Some(last) = guard.last_used {
                    if guard.backend.is_some() && last.elapsed() >= guard.idle_timeout {
                        guard.backend.take()
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(old_backend) = dropped {
            drop(old_backend);
            crate::storage::release_unused_heap_memory();
            true
        } else {
            false
        }
    }

    pub fn force_unload(&self) {
        let dropped = if let Ok(mut guard) = self.state.lock() {
            guard.backend.take()
        } else {
            None
        };
        if let Some(old_backend) = dropped {
            drop(old_backend);
            crate::storage::release_unused_heap_memory();
        }
    }

    fn try_with_backend<R>(&self, f: impl FnOnce(&dyn Embedder) -> Option<R>) -> Option<R> {
        // 仅在状态检查与按需冷加载时持锁，clone Arc 后立即释放锁再执行推理
        let backend = {
            let mut guard = self.state.lock().ok()?;
            if guard.backend.is_none() {
                let loaded = (guard.loader)()?;
                guard.backend = Some(loaded);
            }
            guard.active_calls += 1;
            guard.last_used = Some(Instant::now());
            guard.backend.as_ref().map(Arc::clone)?
        };
        let _active_guard = ActiveCallGuard {
            state: Arc::clone(&self.state),
        };
        f(backend.as_ref())
    }
}

impl Embedder for IdleManagedEmbedder {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dims(&self) -> usize {
        self.dims
    }

    fn is_dense_semantic(&self) -> bool {
        self.dense_semantic
    }

    fn is_remote(&self) -> bool {
        self.remote
    }

    fn force_unload(&self) {
        IdleManagedEmbedder::force_unload(self);
    }

    fn embed_document(&self, text: &str) -> Vec<f32> {
        self.try_embed_document(text)
            .unwrap_or_else(|| vec![0.0; self.dims])
    }

    fn embed_query(&self, query: &str) -> Vec<f32> {
        self.try_embed_query(query)
            .unwrap_or_else(|| vec![0.0; self.dims])
    }

    fn try_embed_document(&self, text: &str) -> Option<Vec<f32>> {
        self.try_with_backend(|b| b.try_embed_document(text))
    }

    fn try_embed_query(&self, query: &str) -> Option<Vec<f32>> {
        self.try_with_backend(|b| b.try_embed_query(query))
    }

    fn try_embed_documents_batch(&self, texts: &[String]) -> Vec<Option<Vec<f32>>> {
        if texts.is_empty() {
            return Vec::new();
        }
        self.try_with_backend(|b| Some(b.try_embed_documents_batch(texts)))
            .unwrap_or_else(|| vec![None; texts.len()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::tempdir;

    #[test]
    fn lists_model_presets_with_mirror_urls_and_strict_cache_detection() {
        let dir = tempdir().unwrap();
        let manager = LocalModelManager::new(
            dir.path().to_path_buf(),
            Some("https://hf-mirror.com/".to_string()),
        );

        let presets = manager.list_presets();
        assert_eq!(presets.len(), 4);
        assert_eq!(presets[0].preset, EmbeddingPreset::EmbeddingGemma300mQ4);
        assert_eq!(presets[0].max_context_tokens, 2048);
        assert_eq!(presets[0].approx_size_mb, 220);
        assert!(presets[0].download_url.starts_with("https://hf-mirror.com/"));
        assert!(!presets[0].downloaded);

        assert_eq!(presets[1].preset, EmbeddingPreset::BgeSmallZhV15Int8);
        assert_eq!(presets[1].approx_size_mb, 25);

        assert_eq!(presets[2].preset, EmbeddingPreset::Qwen3Embedding06bQ4);
        assert_eq!(presets[2].approx_size_mb, 380);

        assert_eq!(presets[3].preset, EmbeddingPreset::LexicalOnly);
        assert!(presets[3].downloaded);

        // 只放一个 ONNX 文件但缺 tokenizer 文件时，不能误报 downloaded = true
        let bge_dir = &presets[1].cache_dir;
        fs::create_dir_all(bge_dir).unwrap();
        fs::write(bge_dir.join("model_quantized.onnx"), b"mock-onnx-weights").unwrap();
        assert!(!manager.preset_info(&EmbeddingPreset::BgeSmallZhV15Int8).downloaded);

        // 补齐必需的 tokenizer 配置文件后，状态变为 downloaded = true
        fs::write(bge_dir.join("tokenizer.json"), b"{}").unwrap();
        fs::write(bge_dir.join("config.json"), b"{}").unwrap();
        fs::write(bge_dir.join("tokenizer_config.json"), b"{}").unwrap();
        let refreshed = manager.preset_info(&EmbeddingPreset::BgeSmallZhV15Int8);
        assert!(refreshed.downloaded);
        assert_eq!(refreshed.local_size_bytes, Some(23));

        // 清理缓存验证
        let freed = manager
            .delete_preset_cache(&EmbeddingPreset::BgeSmallZhV15Int8)
            .unwrap();
        assert_eq!(freed, 23);
        assert!(!manager.preset_info(&EmbeddingPreset::BgeSmallZhV15Int8).downloaded);
    }

    #[test]
    fn active_status_reports_honest_fallback_when_not_downloaded() {
        let dir = tempdir().unwrap();
        let manager = LocalModelManager::new(dir.path().to_path_buf(), None);
        let cfg = GlobalConfig::default();
        let status = manager.active_status(&cfg);
        assert_eq!(status.active_engine, "local-lexical");
        assert!(!status.is_dense_semantic);
        assert!(status.fallback_reason.is_some());
    }

    #[test]
    fn idle_managed_embedder_lazy_loads_unloads_and_reloads() {
        let load_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&load_count);

        let emb = IdleManagedEmbedder::new(
            "local-lexical-hash-v1",
            512,
            Duration::from_millis(60),
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                Box::new(LocalLexicalEmbedder::default())
            },
        );

        assert!(!emb.is_loaded());
        assert_eq!(load_count.load(Ordering::SeqCst), 0);

        let v1 = emb.embed_document("本地轻量向量模型测试");
        assert_eq!(v1.len(), 512);
        assert!(emb.is_loaded());
        assert_eq!(load_count.load(Ordering::SeqCst), 1);

        thread::sleep(Duration::from_millis(140));
        let _ = emb.unload_if_idle();
        assert!(!emb.is_loaded());

        let v2 = emb.embed_query("本地轻量向量模型测试");
        assert_eq!(v1, v2);
        assert!(emb.is_loaded());
        assert_eq!(load_count.load(Ordering::SeqCst), 2);

        // 通过 trait 的 force_unload 释放底层模型，并验证 batch 与 is_remote 透传
        let dyn_emb: &dyn Embedder = &emb;
        assert!(!dyn_emb.is_remote());
        dyn_emb.force_unload();
        assert!(!emb.is_loaded());

        let batch = dyn_emb.try_embed_documents_batch(&[
            "批量测试文本一".to_string(),
            "".to_string(),
            "批量测试文本二".to_string(),
        ]);
        assert_eq!(batch.len(), 3);
        assert!(batch[0].is_some());
        assert!(batch[1].is_none());
        assert!(batch[2].is_some());
        assert!(emb.is_loaded());
        assert_eq!(load_count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn build_shared_embedder_propagates_remote_flag() {
        let dir = tempdir().unwrap();
        let manager = LocalModelManager::new(dir.path().to_path_buf(), None);

        let local_cfg = GlobalConfig::default();
        let local_shared = manager.build_shared_embedder(&local_cfg);
        assert!(!local_shared.is_remote());

        let mut remote_cfg = GlobalConfig::default();
        remote_cfg.embedding_base_url = Some("https://api.openai.com/v1".to_string());
        remote_cfg.embedding_api_model = Some("text-embedding-3-small".to_string());
        let remote_shared = manager.build_shared_embedder(&remote_cfg);
        assert!(remote_shared.is_remote());
        assert!(remote_shared.is_dense_semantic());
    }

    #[test]
    fn length_sorted_dynamic_batching_respects_token_and_item_caps() {
        // 混合 10 条短文本(20 token)与 3 条长文本(1800 token)
        let sorted = vec![20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 1800, 1800, 1800];
        let ranges = plan_length_sorted_batches(&sorted, 32, 4096);
        // 前 10 条短文本 (10 * 20 = 200 <= 4096) 不会把 1800 的长文本塞进同一批 (11 * 1800 = 19800 > 4096)
        assert_eq!(ranges[0], (0, 10));
        // 后 3 条 1800 token 长文本：2 * 1800 = 3600 <= 4096，第 3 条独立成批
        assert_eq!(ranges[1], (10, 12));
        assert_eq!(ranges[2], (12, 13));
    }

    #[test]
    fn idle_managed_embedder_keeps_model_loaded_after_long_inference() {
        struct SlowEmbedder;
        impl Embedder for SlowEmbedder {
            fn model_id(&self) -> &str {
                "slow-test"
            }
            fn dims(&self) -> usize {
                4
            }
            fn embed_document(&self, _text: &str) -> Vec<f32> {
                thread::sleep(Duration::from_millis(120));
                vec![1.0, 0.0, 0.0, 0.0]
            }
        }

        let emb = IdleManagedEmbedder::new(
            "slow-test",
            4,
            Duration::from_millis(70),
            || Box::new(SlowEmbedder),
        );
        // 推理耗时 120ms > idle_timeout(70ms)，结束后 last_used 必须刷新，不能立刻被误卸载
        let v = emb.try_embed_document("long batch").unwrap();
        assert_eq!(v.len(), 4);
        assert!(emb.is_loaded());
        assert!(!emb.unload_if_idle());

        // 真正空闲超过 70ms 后才卸载
        thread::sleep(Duration::from_millis(100));
        let _ = emb.unload_if_idle();
        assert!(!emb.is_loaded());
    }
}
