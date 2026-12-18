mod mcp;
mod skill;

use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use chrono::{Duration, Local};
use clap::{Args, Parser, Subcommand, ValueEnum};
use mote_core::{
    config_file_path, format_transcript_markdown, models_cache_dir, resolve_vault_path, AsrPreset,
    CreateNoteInput, DirTopicMode, GlobalConfig, ImportOptions, ListNotesFilter, LocalAsrManager,
    LocalLexicalEmbedder, LocalModelManager, OrganizeNoteInput, ReclusterMapping, SearchMode,
    SearchQuery, TopicSource, Vault,
};

#[derive(Parser)]
#[command(
    name = "mote",
    version,
    about = "零摩擦、无文件夹、自动归类且原生支持 CLI/MCP/Skill 的本地极简笔记"
)]
struct Cli {
    /// 指定 Vault 目录路径（优先级高于 MOTE_VAULT 与 ~/.config/mote/config.toml）
    #[arg(long, global = true)]
    vault: Option<PathBuf>,

    /// 以结构化 JSON 输出，便于脚本与 Agent 解析
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 初始化 Vault 目录并写入默认全局配置
    Init {
        /// 仅初始化指定 Vault，不修改 ~/.config/mote/config.toml
        #[arg(long)]
        no_default: bool,
    },

    /// 零摩擦新建笔记（支持文本参数、--file 或管道输入）
    New {
        /// 直接传入的笔记内容
        text: Vec<String>,
        /// 从文件读入正文
        #[arg(long)]
        file: Option<PathBuf>,
        /// 可选标题（省略则自动提取）
        #[arg(long)]
        title: Option<String>,
        /// 可选主瀑布流（单流极简，兼容旧 --topics 参数仅取首项）
        #[arg(long, alias = "topics", value_delimiter = ',')]
        topic: Option<Vec<String>>,
        /// 可选标签，逗号分隔
        #[arg(long, value_delimiter = ',')]
        tags: Option<Vec<String>>,
    },

    /// 搜索笔记（支持全文、语义、混合与胶囊特征过滤）
    Search {
        /// 搜索关键词（可留空配合 --has-image 等胶囊过滤）
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        topic: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        has_image: bool,
        #[arg(long)]
        has_code: bool,
        #[arg(long)]
        has_todo: bool,
        #[arg(long)]
        has_link: bool,
        /// 仅限最近 N 天更新
        #[arg(long)]
        days: Option<i64>,
        #[arg(long, value_enum, default_value_t = CliSearchMode::Hybrid)]
        mode: CliSearchMode,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },

    /// 按时间倒序浏览笔记流
    List {
        #[arg(long)]
        topic: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        uncategorized: bool,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },

    /// 查看单篇笔记详情
    Show { id: String },

    /// 在已有笔记末尾安全追加内容
    Append { id: String, text: Vec<String> },

    /// 更新笔记正文（支持 --expected-version 乐观锁）
    Update {
        id: String,
        #[arg(long)]
        body: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        expected_version: Option<u64>,
    },

    /// 仅修改元数据区（主题/标签/摘要/标题），绝不触碰正文
    Organize {
        id: String,
        #[arg(long)]
        title: Option<String>,
        /// 可选主瀑布流（单流极简，兼容旧 --topics 参数仅取首项）
        #[arg(long, alias = "topics", value_delimiter = ',')]
        topic: Option<Vec<String>>,
        #[arg(long, value_delimiter = ',')]
        tags: Option<Vec<String>>,
        #[arg(long)]
        summary: Option<String>,
        /// 锁定主题（同时记录用户纠偏样本供自动归类学习）
        #[arg(long)]
        lock: bool,
        /// 解锁主题
        #[arg(long)]
        unlock: bool,
        /// 显式强制覆写已锁定的主题
        #[arg(long)]
        force: bool,
    },

    /// 基于 LLM 或本地规则+原型自动整理单篇笔记的标题/摘要/主题/标签（严格尊重锁死主题与用户标题）
    AiOrganize { id: String },

    /// 向本地笔记库提问，返回带 [1][2] 引用的综合回答或结构化摘录
    Ask {
        /// 要提问的问题文本
        question: Vec<String>,
        /// 最多参考的相关笔记条数
        #[arg(long, default_value_t = 6)]
        limit: usize,
    },

    /// 查看与管理全局配置
    Config(ConfigArgs),

    /// 查看与某篇笔记语义最相关的历史旧笔记
    Related {
        id: String,
        #[arg(long, default_value_t = 5)]
        limit: usize,
    },

    /// 查看活跃主题、历史归档主题与高频标签总览
    Taxonomy,

    /// 显式合并/重命名瀑布流（如 --merge "产品想法,灵感=产品设计"；旧版全量自动重洗已下线，请使用分类体检）
    Recluster {
        /// 显式合并规则，如 --merge "产品想法,灵感=产品设计"（可重复传，必填）
        #[arg(long)]
        merge: Vec<String>,
    },

    /// 软删除笔记至回收站
    Trash { id: String },

    /// 从回收站恢复笔记
    Restore { id: String },

    /// 查看回收站列表
    TrashList,

    /// 彻底删除回收站中的笔记及专属附件（必须显式传 --force）
    Purge {
        id: String,
        #[arg(long)]
        force: bool,
    },

    /// 从 Markdown 真相源重建 SQLite 索引
    Reindex,

    /// 回收未被任何笔记引用的孤儿图片附件
    Gc {
        #[arg(long)]
        dry_run: bool,
    },

    /// 批量导入旧 Markdown / Obsidian 目录（默认保留源文件时间并自动搬运改写 ![[...]] 附件）
    Import {
        dir: PathBuf,
        /// 将目录映射为单流极简主瀑布流（取最具体的非泛词子目录作唯一主瀑布流，上层目录降级为 tags）
        #[arg(long)]
        dirs_as_topics: bool,
        /// 不保留源文件真实创建时间/修改时间（改用导入当前时间）
        #[arg(long)]
        no_preserve_timestamps: bool,
        /// 关闭 Obsidian ![[...]] 及本地相对图片附件自动搬运改写
        #[arg(long)]
        no_obsidian_assets: bool,
        /// 排除指定子目录名或相对路径（可重复传入）
        #[arg(long = "exclude")]
        exclude_dirs: Vec<String>,
        /// 仅预演检查，不写入任何笔记、附件或索引
        #[arg(long)]
        dry_run: bool,
    },

    /// 原生 MCP Server 管理
    Mcp(McpArgs),

    /// 配套 Agent SKILL.md 管理
    Skill(SkillArgs),

    /// 本地离线语音识别（ASR）模型管理与 WAV 转写评测
    Asr(AsrArgs),
}

#[derive(Args)]
struct AsrArgs {
    #[command(subcommand)]
    command: AsrCommands,
}

#[derive(Subcommand)]
enum AsrCommands {
    /// 查看本机硬件体检结果与各 ASR 档位（轻量/高精度/云端 API）就绪状态
    Status,
    /// 下载本地离线语音模型到本地缓存（支持 --preset sensevoice | funasr-nano）
    Download {
        /// 目标模型档位：sensevoice | funasr-nano（默认使用 config.toml 中的配置）
        #[arg(long, value_enum)]
        preset: Option<CliAsrPreset>,
        /// 在硬件预检为「谨慎运行」时强制继续下载
        #[arg(long)]
        force: bool,
    },
    /// 对本地离线模型执行冷启动加载与 1 秒推理自检
    SmokeTest {
        /// 目标模型档位：sensevoice | funasr-nano
        #[arg(long, value_enum)]
        preset: Option<CliAsrPreset>,
    },
    /// 对指定 WAV 文件执行转写（支持单声道或 L=我/R=对方 双声道，支持多档位切换）
    Transcribe {
        /// 输入 WAV 文件路径
        wav_path: PathBuf,
        /// 识别语言：auto | zh | en | yue | ja | ko
        #[arg(long, default_value = "auto")]
        language: String,
        /// 覆盖本次转写使用的档位：sensevoice | funasr-nano | remote
        #[arg(long, value_enum)]
        preset: Option<CliAsrPreset>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum CliAsrPreset {
    #[value(name = "sensevoice", alias = "sense-voice-small-int8")]
    SenseVoice,
    #[value(name = "funasr-nano", alias = "fun-asr-nano-2512-int8")]
    FunAsrNano,
    #[value(name = "remote", alias = "remote-api")]
    Remote,
}

impl From<CliAsrPreset> for AsrPreset {
    fn from(p: CliAsrPreset) -> Self {
        match p {
            CliAsrPreset::SenseVoice => AsrPreset::SenseVoiceSmallInt8,
            CliAsrPreset::FunAsrNano => AsrPreset::FunAsrNano2512Int8,
            CliAsrPreset::Remote => AsrPreset::RemoteApi,
        }
    }
}

#[derive(Args)]
struct McpArgs {
    #[command(subcommand)]
    command: McpCommands,
}

#[derive(Subcommand)]
enum McpCommands {
    /// 启动标准 stdio JSON-RPC 2.0 MCP Server
    Serve,
}

#[derive(Args)]
struct SkillArgs {
    #[command(subcommand)]
    command: SkillCommands,
}

#[derive(Subcommand)]
enum SkillCommands {
    /// 打印内置 SKILL.md 内容
    Show,
    /// 将配套 SKILL.md 安装到本地 Agent 技能目录（默认 ~/.agents/skills/mote/SKILL.md）
    Install {
        #[arg(long)]
        target: Option<PathBuf>,
    },
}

#[derive(Args)]
struct ConfigArgs {
    #[command(subcommand)]
    command: ConfigCommands,
}

#[derive(Subcommand)]
enum ConfigCommands {
    /// 查看当前全局配置、路径与本地模型预设状态
    Show {
        /// 输出未脱敏的原始配置（默认隐藏 API Key）
        #[arg(long)]
        raw: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum CliSearchMode {
    Keyword,
    Semantic,
    Hybrid,
}

impl From<CliSearchMode> for SearchMode {
    fn from(m: CliSearchMode) -> Self {
        match m {
            CliSearchMode::Keyword => SearchMode::Keyword,
            CliSearchMode::Semantic => SearchMode::Semantic,
            CliSearchMode::Hybrid => SearchMode::Hybrid,
        }
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let json_mode = cli.json;

    // 无需打开 Vault 的子命令优先处理
    if let Commands::Skill(ref sargs) = cli.command {
        match &sargs.command {
            SkillCommands::Show => {
                print!("{}", skill::EMBEDDED_SKILL_MD);
                return Ok(());
            }
            SkillCommands::Install { target } => {
                let installed = skill::install_skill(target.as_deref())?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "installed_path": installed
                        }))?
                    );
                } else {
                    println!("已安装 mote SKILL.md 到: {}", installed.display());
                }
                return Ok(());
            }
        }
    }

    if let Commands::Asr(ref aargs) = cli.command {
        let cfg = GlobalConfig::load().unwrap_or_default();
        let manager = LocalAsrManager::from_config(&cfg);
        match &aargs.command {
            AsrCommands::Status => {
                let snapshot = manager.presets_snapshot(&cfg);
                if json_mode {
                    println!("{}", serde_json::to_string_pretty(&snapshot)?);
                } else {
                    let hw = &snapshot.hardware;
                    println!(
                        "本机硬件: {} ({}, {} 核) | 内存 {:.1} GB（可用 {:.1} GB）| 模型目录剩余磁盘 {:.1} GB",
                        hw.cpu_brand,
                        hw.arch,
                        hw.physical_cores,
                        hw.total_memory_gb,
                        hw.available_memory_gb,
                        hw.disk_free_gb
                    );
                    println!(
                        "当前激活档位: {:?} | ONNX 编译: {} | 镜像: {}",
                        snapshot.active_preset,
                        if snapshot.onnx_compiled { "是" } else { "否" },
                        snapshot.hf_endpoint
                    );
                    println!("模型缓存根目录: {}", snapshot.cache_dir.display());
                    println!();
                    for p in &snapshot.presets {
                        let ready_label = if p.preset == AsrPreset::RemoteApi {
                            if snapshot.remote_configured {
                                "已配置"
                            } else {
                                "未配置"
                            }
                        } else if p.downloaded {
                            "已下载"
                        } else {
                            "未下载"
                        };
                        let size_label = if p.preset == AsrPreset::RemoteApi {
                            "云端零占用".to_string()
                        } else {
                            p.local_size_bytes
                                .map(|b| format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)))
                                .unwrap_or_else(|| format!("约 {} MB", p.approx_size_mb))
                        };
                        println!(
                            "- [{}] {} ({:?}) | {} | {} | 预检: {} ({})",
                            p.badge,
                            p.display_name,
                            p.preset,
                            ready_label,
                            size_label,
                            p.hardware_check.level,
                            p.hardware_check.headline
                        );
                        for reason in &p.hardware_check.reasons {
                            println!("    · {}", reason);
                        }
                    }
                }
                return Ok(());
            }
            AsrCommands::Download { preset, force } => {
                let target_preset = preset.map(AsrPreset::from).unwrap_or(cfg.asr_preset);
                if matches!(target_preset, AsrPreset::RemoteApi | AsrPreset::Disabled) {
                    bail!("当前激活档位为 {:?}，无需下载本地模型；如需下载离线模型请显式指定 --preset sensevoice 或 --preset funasr-nano", target_preset);
                }
                let (_hw, check) = manager.hardware_check_for_preset(target_preset);
                if check.level == "blocked" {
                    bail!(
                        "硬件预检未通过（{}）：{}",
                        check.headline,
                        check.reasons.join("；")
                    );
                }
                if check.requires_confirmation && !force {
                    bail!(
                        "硬件预检提示谨慎运行（{}）：{}。如确认继续请追加 --force 参数。",
                        check.headline,
                        check.reasons.join("；")
                    );
                }

                let status = manager.download_preset_with_progress(target_preset, |p| {
                    if !json_mode {
                        if let Some(ref msg) = p.message {
                            eprintln!(
                                "[{}/{}] {:>5.1}%  {}",
                                p.file_index, p.total_files, p.percent, msg
                            );
                        } else {
                            eprint!(
                                "\r[{}/{}] {:>5.1}%  {} ({:.1} MB)",
                                p.file_index,
                                p.total_files,
                                p.percent,
                                p.file_name,
                                p.downloaded_bytes as f64 / (1024.0 * 1024.0)
                            );
                            let _ = io::stderr().flush();
                        }
                    }
                })?;
                if !json_mode {
                    eprintln!();
                }
                let smoke = manager.smoke_test_preset(target_preset)?;
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": status,
                            "smoke_test": smoke,
                        }))?
                    );
                } else {
                    println!(
                        "离线语音模型已就绪: {} ({:.2} MB)",
                        status.cache_dir.display(),
                        status.local_size_bytes.unwrap_or(0) as f64 / (1024.0 * 1024.0)
                    );
                    println!(
                        "冷启动自检: {} | {}",
                        if smoke.ok { "通过" } else { "失败" },
                        smoke.message
                    );
                }
                if !smoke.ok {
                    bail!("模型已下载但冷启动自检失败：{}", smoke.message);
                }
                return Ok(());
            }
            AsrCommands::SmokeTest { preset } => {
                let target_preset = preset.map(AsrPreset::from).unwrap_or(cfg.asr_preset);
                let smoke = manager.smoke_test_preset(target_preset)?;
                if json_mode {
                    println!("{}", serde_json::to_string_pretty(&smoke)?);
                } else {
                    println!(
                        "档位 {:?} 自检{}: {}",
                        smoke.preset,
                        if smoke.ok { "通过" } else { "失败" },
                        smoke.message
                    );
                }
                if !smoke.ok {
                    bail!("{}", smoke.message);
                }
                return Ok(());
            }
            AsrCommands::Transcribe {
                wav_path,
                language,
                preset,
            } => {
                if !wav_path.exists() {
                    bail!("WAV 文件不存在: {}", wav_path.display());
                }
                let target_preset = preset.map(AsrPreset::from).unwrap_or(cfg.asr_preset);
                let load_start = Instant::now();
                manager.warmup_preset(target_preset)?;
                let load_secs = load_start.elapsed().as_secs_f64();

                let infer_start = Instant::now();
                let segments =
                    manager.transcribe_wav_file_with_preset(wav_path, language, target_preset, &cfg)?;
                let elapsed_secs = infer_start.elapsed().as_secs_f64();
                let audio_secs = segments
                    .iter()
                    .map(|s| s.end_ms)
                    .max()
                    .unwrap_or(0) as f64
                    / 1000.0;
                let rtf = if audio_secs > 0.0 {
                    elapsed_secs / audio_secs
                } else {
                    0.0
                };
                let markdown = format_transcript_markdown(&segments);
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "wav_path": wav_path,
                            "preset": target_preset,
                            "language": language,
                            "load_secs": load_secs,
                            "elapsed_secs": elapsed_secs,
                            "audio_secs": audio_secs,
                            "rtf": rtf,
                            "segments": segments,
                            "markdown": markdown,
                        }))?
                    );
                } else {
                    if markdown.is_empty() {
                        println!("（未检测到有效语音内容）");
                    } else {
                        print!("{}", markdown);
                    }
                    eprintln!(
                        "转写完成 [{:?}]：{} 段，推理耗时 {:.2}s（模型冷加载 {:.2}s，音频 {:.2}s，RTF = {:.3}）",
                        target_preset,
                        segments.len(),
                        elapsed_secs,
                        load_secs,
                        audio_secs,
                        rtf
                    );
                }
                return Ok(());
            }
        }
    }

    if let Commands::Config(ref cargs) = cli.command {
        match &cargs.command {
            ConfigCommands::Show { raw } => {
                let cfg = GlobalConfig::load()?;
                let display_cfg = if *raw { cfg.clone() } else { cfg.masked() };
                let cfg_path = config_file_path();
                let models_dir = models_cache_dir();
                let presets = LocalModelManager::from_config(&cfg).list_presets();
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "config_path": cfg_path,
                            "models_dir": models_dir,
                            "llm_configured": cfg.has_llm_config(),
                            "remote_embedding_configured": cfg.has_remote_embedding_config(),
                            "remote_asr_configured": cfg.has_remote_asr_config(),
                            "config": display_cfg,
                            "local_model_presets": presets,
                        }))?
                    );
                } else {
                    println!("配置文件: {}", cfg_path.display());
                    println!("Vault 路径: {}", display_cfg.vault_path.display());
                    println!("外观主题: {:?}", display_cfg.theme);
                    println!(
                        "全局速记快捷键: {} | 全局瞬查快捷键: {}",
                        display_cfg.quick_capture_shortcut,
                        display_cfg
                            .quick_search_shortcut
                            .as_deref()
                            .unwrap_or("未启用")
                    );
                    println!(
                        "自动归类: {} | 回收站保留: {} 天 | 活跃主题窗口: {} 天",
                        if display_cfg.auto_organize_enabled {
                            "开启"
                        } else {
                            "关闭"
                        },
                        display_cfg.trash_retention_days,
                        display_cfg.active_topic_days
                    );
                    println!(
                        "LLM 配置: {} (base_url={}, model={}, api_key={})",
                        if cfg.has_llm_config() { "已配置" } else { "未配置" },
                        display_cfg.llm_base_url.as_deref().unwrap_or("-"),
                        display_cfg.llm_model.as_deref().unwrap_or("-"),
                        display_cfg.llm_api_key.as_deref().unwrap_or("-")
                    );
                    println!(
                        "远端 Embedding: {} (base_url={}, model={})",
                        if cfg.has_remote_embedding_config() {
                            "已配置"
                        } else {
                            "未配置"
                        },
                        display_cfg.embedding_base_url.as_deref().unwrap_or("-"),
                        display_cfg.embedding_api_model.as_deref().unwrap_or("-")
                    );
                    println!(
                        "本地向量预设: {:?} | 模型缓存目录: {}",
                        display_cfg.embedding_preset,
                        models_dir.display()
                    );
                }
                return Ok(());
            }
        }
    }

    let vault_path = resolve_vault_path(cli.vault.as_deref())?;

    match cli.command {
        Commands::Init { no_default } => {
            let vault = Vault::init(&vault_path)?;
            let mut config_saved = None;
            if !no_default {
                let mut cfg = GlobalConfig::load().unwrap_or_default();
                cfg.vault_path = vault.root().to_path_buf();
                config_saved = Some(cfg.save()?);
            }
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "vault_path": vault.root(),
                        "config_path": config_saved
                    }))?
                );
            } else {
                println!("已初始化 mote Vault: {}", vault.root().display());
                if let Some(p) = config_saved {
                    println!("默认配置已保存至: {}", p.display());
                }
            }
        }
        Commands::Mcp(margs) => match margs.command {
            McpCommands::Serve => {
                let vault = open_configured_vault(&vault_path)?;
                mcp::serve_stdio(&vault)?;
            }
        },
        Commands::New {
            text,
            file,
            title,
            topic,
            tags,
        } => {
            let vault = open_configured_vault(&vault_path)?;
            let body = read_text_input(&text, file.as_deref())?;
            if body.trim().is_empty() {
                bail!("笔记内容不能为空（可通过参数、--file 或管道输入传入）");
            }
            let single_topics = topic.map(|v| v.into_iter().take(1).collect());
            let note = vault.create_note(CreateNoteInput {
                body,
                title,
                topics: single_topics,
                tags,
                summary: None,
                lock_topics: false,
            })?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&note)?);
            } else {
                println!(
                    "已创建 [{}] {}\n主题: {}  标签: {}",
                    note.meta.id,
                    note.meta.title,
                    format_vec(&note.meta.topics),
                    format_vec(&note.meta.tags)
                );
            }
        }
        Commands::Search {
            query,
            topic,
            tag,
            has_image,
            has_code,
            has_todo,
            has_link,
            days,
            mode,
            limit,
        } => {
            let vault = if matches!(mode, CliSearchMode::Keyword) {
                open_lightweight_vault(&vault_path)?
            } else {
                open_configured_vault(&vault_path)?
            };
            let since = days.and_then(safe_days_since);
            let hits = vault.search_notes(&SearchQuery {
                query,
                topic,
                topics: Vec::new(),
                tag,
                uncategorized_only: false,
                has_image: has_image.then_some(true),
                has_code: has_code.then_some(true),
                has_todo: has_todo.then_some(true),
                has_link: has_link.then_some(true),
                note_kind: None,
                since,
                until: None,
                limit: Some(limit),
                offset: None,
                mode: mode.into(),
                soft_topics: false,
            })?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&hits)?);
            } else if hits.is_empty() {
                println!("未找到匹配笔记。");
            } else {
                for h in hits {
                    let line_hint = h
                        .match_line
                        .map(|l| format!("L{}", l))
                        .unwrap_or_else(|| "-".into());
                    println!(
                        "[{}] {}  ({} · {:?} · {})",
                        h.note.id,
                        h.note.title,
                        format_vec(&h.note.topics),
                        h.match_kind,
                        line_hint
                    );
                    println!("  {}\n", h.snippet);
                }
            }
        }
        Commands::List {
            topic,
            tag,
            uncategorized,
            limit,
        } => {
            let vault = open_lightweight_vault(&vault_path)?;
            let notes = vault.list_notes(&ListNotesFilter {
                topic,
                topics: Vec::new(),
                tag,
                note_kind: None,
                uncategorized_only: uncategorized,
                limit: Some(limit),
                offset: None,
            })?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&notes)?);
            } else if notes.is_empty() {
                println!("暂无笔记。");
            } else {
                for n in notes {
                    println!(
                        "[{}] {}  ({})  {}",
                        n.id,
                        n.title,
                        format_vec(&n.topics),
                        n.updated_at.format("%Y-%m-%d %H:%M")
                    );
                }
            }
        }
        Commands::Show { id } => {
            let vault = open_lightweight_vault(&vault_path)?;
            let note = vault.get_note(&id)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&note)?);
            } else {
                println!(
                    "# {} [{} v{}]\n主题: {} | 标签: {} | 锁定: {}\n---\n{}",
                    note.meta.title,
                    note.meta.id,
                    note.meta.version,
                    format_vec(&note.meta.topics),
                    format_vec(&note.meta.tags),
                    note.meta.topics_locked,
                    note.body
                );
            }
        }
        Commands::Append { id, text } => {
            let vault = open_configured_vault(&vault_path)?;
            let content = read_text_input(&text, None)?;
            let note = vault.append_note(&id, &content)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&note)?);
            } else {
                println!("已追加至 [{}] (v{})", note.meta.id, note.meta.version);
            }
        }
        Commands::Update {
            id,
            body,
            file,
            title,
            expected_version,
        } => {
            let vault = open_configured_vault(&vault_path)?;
            let new_body = match body {
                Some(b) => b,
                None => read_text_input(&[], file.as_deref())?,
            };
            let note = vault.update_note_content(&id, new_body, title, expected_version)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&note)?);
            } else {
                println!("已更新 [{}] (v{})", note.meta.id, note.meta.version);
            }
        }
        Commands::Organize {
            id,
            title,
            topic,
            tags,
            summary,
            lock,
            unlock,
            force,
        } => {
            let vault = open_configured_vault(&vault_path)?;
            let lock_topics = if lock {
                Some(true)
            } else if unlock {
                Some(false)
            } else {
                None
            };
            let single_topics = topic.map(|v| v.into_iter().take(1).collect());
            let note = vault.organize_note(
                &id,
                OrganizeNoteInput {
                    title,
                    topics: single_topics,
                    tags,
                    summary,
                    lock_topics,
                    force_override_locked: force,
                    source: Some(TopicSource::Manual),
                },
            )?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&note)?);
            } else {
                println!(
                    "已整理 [{}] 主题: {} | 锁定: {} | 标签: {}",
                    note.meta.id,
                    format_vec(&note.meta.topics),
                    note.meta.topics_locked,
                    format_vec(&note.meta.tags)
                );
            }
        }
        Commands::AiOrganize { id } => {
            let cfg = GlobalConfig::load().unwrap_or_default();
            let vault = open_configured_vault(&vault_path)?;
            let note = vault.ai_organize_note(&id, &cfg)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&note)?);
            } else {
                println!(
                    "智能整理完成 [{}] {}\n主题: {} (锁定: {})\n标签: {}\n摘要: {}",
                    note.meta.id,
                    note.meta.title,
                    format_vec(&note.meta.topics),
                    note.meta.topics_locked,
                    format_vec(&note.meta.tags),
                    note.meta.summary
                );
            }
        }
        Commands::Ask { question, limit } => {
            let q = question.join(" ").trim().to_string();
            if q.is_empty() {
                bail!("请提供要提问的问题，例如: mote ask \"我之前记录过哪些搜索方案？\"");
            }
            let cfg = GlobalConfig::load().unwrap_or_default();
            let vault = open_configured_vault(&vault_path)?;
            let resp = vault.ask_notes(&q, limit, &cfg)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!(
                    "{}\n",
                    resp.answer
                );
                if !resp.citations.is_empty() {
                    println!(
                        "引用来源（{}）：",
                        if resp.used_llm {
                            "LLM 综合综述"
                        } else {
                            "本地混合检索摘录"
                        }
                    );
                    for c in &resp.citations {
                        println!("  [{}] [{}] {}", c.index, c.note_id, c.title);
                    }
                }
            }
        }
        Commands::Config(_) => unreachable!(),
        Commands::Related { id, limit } => {
            let vault = open_configured_vault(&vault_path)?;
            let rel = vault.related_notes(&id, limit)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&rel)?);
            } else if rel.is_empty() {
                println!("暂无显著相关的历史笔记。");
            } else {
                for r in rel {
                    println!("[{}] {}  ({})", r.note.id, r.note.title, r.reason);
                }
            }
        }
        Commands::Taxonomy => {
            let vault = open_lightweight_vault(&vault_path)?;
            let overview = vault.list_taxonomy()?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&overview)?);
            } else {
                println!(
                    "总笔记: {} | 未归类: {} | 用户纠偏样本: {}",
                    overview.total_notes, overview.uncategorized_count, overview.correction_count
                );
                println!("\n活跃主题:");
                for t in &overview.active_topics {
                    println!("  · {} ({})", t.name, t.note_count);
                }
                if !overview.archived_topics.is_empty() {
                    println!("\n历史主题:");
                    for t in &overview.archived_topics {
                        println!("  · {} ({})", t.name, t.note_count);
                    }
                }
            }
        }
        Commands::Recluster { merge } => {
            if merge.is_empty() {
                bail!("旧版全量自动重洗已下线，请传入显式合并规则（如 --merge \"旧流1,旧流2=目标流\"）或在桌面端使用「智能分类体检」");
            }
            let mut mappings = Vec::new();
            for spec in merge {
                mappings.push(parse_merge_spec(&spec)?);
            }
            let vault = open_lightweight_vault(&vault_path)?;
            let mut updated_notes = 0usize;
            let mut merged_aliases = 0usize;
            for m in &mappings {
                for src in &m.from {
                    let count = vault.rename_stream(src, &m.to)?;
                    updated_notes += count;
                    if src.trim() != m.to.trim() {
                        merged_aliases += 1;
                    }
                }
            }
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "updated_notes": updated_notes,
                        "merged_aliases": merged_aliases,
                    }))?
                );
            } else {
                println!(
                    "流合并完成：更新 {} 篇笔记，沉淀别名 {} 条",
                    updated_notes, merged_aliases
                );
            }
        }
        Commands::Trash { id } => {
            let vault = open_lightweight_vault(&vault_path)?;
            let summary = vault.trash_note(&id)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                println!("已移入回收站: [{}] {}", summary.id, summary.title);
            }
        }
        Commands::Restore { id } => {
            let vault = open_configured_vault(&vault_path)?;
            let note = vault.restore_note(&id)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&note)?);
            } else {
                println!("已从回收站恢复: [{}] {}", note.meta.id, note.meta.title);
            }
        }
        Commands::TrashList => {
            let vault = open_lightweight_vault(&vault_path)?;
            let items = vault.list_trash()?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&items)?);
            } else if items.is_empty() {
                println!("回收站为空。");
            } else {
                for n in items {
                    let del = n
                        .deleted_at
                        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_default();
                    println!("[{}] {}  (删除于 {})", n.id, n.title, del);
                }
            }
        }
        Commands::Purge { id, force } => {
            if !force {
                bail!("彻底删除会永久销毁笔记及专属附件，请显式添加 --force 确认");
            }
            let vault = open_lightweight_vault(&vault_path)?;
            vault.purge_note(&id)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "purged": id
                    }))?
                );
            } else {
                println!("已彻底删除: {}", id);
            }
        }
        Commands::Reindex => {
            let vault = open_configured_vault(&vault_path)?;
            let count = vault.reindex()?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "indexed_notes": count
                    }))?
                );
            } else {
                println!("索引重建完成，共索引 {} 篇笔记。", count);
            }
        }
        Commands::Gc { dry_run } => {
            let vault = open_lightweight_vault(&vault_path)?;
            let report = vault.gc_assets(dry_run)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "{}孤儿附件 {} 个，释放 {} 字节",
                    if dry_run { "[演练] 将清理" } else { "已清理" },
                    report.removed_files.len(),
                    report.freed_bytes
                );
            }
        }
        Commands::Import {
            dir,
            dirs_as_topics,
            no_preserve_timestamps,
            no_obsidian_assets,
            exclude_dirs,
            dry_run,
        } => {
            let options = ImportOptions {
                preserve_timestamps: !no_preserve_timestamps,
                resolve_obsidian_embeds: !no_obsidian_assets,
                dir_topic_mode: if dirs_as_topics {
                    DirTopicMode::AllLevels
                } else {
                    DirTopicMode::None
                },
                skip_hidden: true,
                exclude_dirs,
                dry_run,
            };
            let vault = if dry_run {
                open_lightweight_vault(&vault_path)?
            } else {
                open_configured_vault(&vault_path)?
            };
            let report = vault.import_markdown_dir_with_options(&dir, &options)?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let prefix = if dry_run { "[演练] " } else { "" };
                println!(
                    "{}导入{}：成功 {} 篇，跳过 {} 篇，搬运附件 {} 个",
                    prefix,
                    if dry_run { "预览" } else { "完成" },
                    report.imported,
                    report.skipped,
                    report.copied_assets
                );
                if !report.topics_summary.is_empty() {
                    println!("扁平瀑布流（topics）分布：");
                    let mut pairs: Vec<(&String, &usize)> =
                        report.topics_summary.iter().collect();
                    pairs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
                    for (topic, count) in pairs {
                        println!("  - {} ({} 篇)", topic, count);
                    }
                }
                if !report.missing_assets.is_empty() {
                    println!("未找到的本地附件引用 ({} 处)：", report.missing_assets.len());
                    for item in &report.missing_assets {
                        println!("  - {}", item);
                    }
                }
            }
        }
        Commands::Skill(_) => unreachable!(),
        Commands::Asr(_) => unreachable!(),
    }

    Ok(())
}

fn open_configured_vault(vault_path: &std::path::Path) -> Result<Vault> {
    let mut cfg = GlobalConfig::load().unwrap_or_default();
    cfg.vault_path = vault_path.to_path_buf();
    Ok(Vault::open_with_config(&cfg)?)
}

/// 轻量打开 Vault（供 list/show/taxonomy/trash/purge/gc/keyword-search 等无需语义向量的 CLI 命令使用），
/// 跳过本地 ONNX 模型缓存探测与后台空闲卸载线程，大幅降低短命令冷启动开销。
fn open_lightweight_vault(vault_path: &std::path::Path) -> Result<Vault> {
    let cfg = GlobalConfig::load().unwrap_or_default();
    let embedder = Arc::new(LocalLexicalEmbedder::default());
    Ok(Vault::open_with_shared_embedder(
        vault_path,
        embedder,
        cfg.active_topic_days.max(1),
        cfg.pinned_streams,
    )?)
}

fn read_text_input(args: &[String], file: Option<&std::path::Path>) -> Result<String> {
    if let Some(path) = file {
        return Ok(fs::read_to_string(path)?);
    }
    if !args.is_empty() {
        return Ok(args.join(" "));
    }
    if !io::stdin().is_terminal() {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        return Ok(buf);
    }
    Ok(String::new())
}

fn safe_days_since(days: i64) -> Option<chrono::DateTime<Local>> {
    let clamped = days.clamp(1, 36_500);
    Duration::try_days(clamped).and_then(|dur| Local::now().checked_sub_signed(dur))
}

fn parse_merge_spec(spec: &str) -> Result<ReclusterMapping> {
    let (lhs, rhs) = spec
        .split_once('=')
        .with_context(|| format!("--merge 格式应为 '旧主题1,旧主题2=新主题'，收到: {}", spec))?;
    let from: Vec<String> = lhs
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let to = rhs.trim().to_string();
    if from.is_empty() || to.is_empty() {
        bail!(
            "--merge 源主题与目标主题均不能为空，应为 '旧主题1,旧主题2=新主题'，收到: {}",
            spec
        );
    }
    Ok(ReclusterMapping { from, to })
}

fn format_vec(items: &[String]) -> String {
    if items.is_empty() {
        "未归类".to_string()
    } else {
        items.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_merge_spec_rejects_empty_source_or_target() {
        assert!(parse_merge_spec("a,b=").is_err());
        assert!(parse_merge_spec("=target").is_err());
        assert!(parse_merge_spec(" , =target").is_err());
        assert!(parse_merge_spec("no_equals").is_err());

        let m = parse_merge_spec("产品想法, 灵感 = 产品设计").unwrap();
        assert_eq!(m.from, vec!["产品想法", "灵感"]);
        assert_eq!(m.to, "产品设计");
    }

    #[test]
    fn safe_days_since_never_panics_on_extreme_values() {
        assert!(safe_days_since(i64::MAX).is_some());
        assert!(safe_days_since(i64::MIN).is_some());
        assert!(safe_days_since(0).is_some());
        assert!(safe_days_since(7).is_some());
    }
}
