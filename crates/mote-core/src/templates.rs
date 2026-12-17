use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use chrono::Local;
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::error::{MoteError, Result};
use crate::llm::{ChatMessage, LlmClient};
use crate::model::{AudioTrack, TranscriptSegment};
use crate::storage::write_atomic;

/// AI 纪要区块起止注释标记：用于在正文中无损隔离自动生成的纪要与用户手写笔记
pub const SUMMARY_START_MARKER: &str = "<!-- mote:summary:start -->";
pub const SUMMARY_END_MARKER: &str = "<!-- mote:summary:end -->";

/// 触发长会议两阶段 Map-Reduce 的逐字稿字符阈值
pub const MAP_REDUCE_THRESHOLD_CHARS: usize = 12_000;
/// Map 阶段每段逐字稿的目标字符数
pub const MAP_CHUNK_TARGET_CHARS: usize = 8_000;
/// 纪要流式生成的默认读取超时（秒）
pub const DEFAULT_SUMMARY_TIMEOUT_SECS: u64 = 180;

const SYSTEM_PROMPT_SECTION_MARKER: &str = "<!-- mote:template:system_prompt -->";
const OUTPUT_STRUCTURE_SECTION_MARKER: &str = "<!-- mote:template:output_structure -->";
const SYSTEM_PROMPT_HEADING: &str = "## 系统指令";
const OUTPUT_STRUCTURE_HEADING: &str = "## 输出结构";

const BUILTIN_IDS_ORDER: &[&str] = &[
    "meeting-standard",
    "tech-review",
    "one-on-one",
    "interview-research",
    "voice-to-article",
];

const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// 会议纪要与语音整理模板（对应 `.mote/templates/<id>.md`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub builtin: bool,
    pub system_prompt: String,
    pub output_structure: String,
    pub updated_at: String,
}

/// 新增或更新模板的入参
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveTemplateInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    pub system_prompt: String,
    pub output_structure: String,
}

/// 将生成纪要写回笔记正文的合并模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SummaryApplyMode {
    /// 默认：用 `<!-- mote:summary:start --> ... <!-- mote:summary:end -->` 包裹，
    /// 保留用户手写笔记在下方，再次换模板仅替换该区块
    #[default]
    ReplaceSummaryBlock,
    /// 在现有正文末尾追加纪要，不修改既有内容
    Append,
    /// 用新纪要整体替换正文
    ReplaceBody,
}

impl SummaryApplyMode {
    /// 解析可选字符串参数（供 Tauri / CLI 层便捷调用，空值或未知值回退默认无损模式）
    pub fn from_opt_str(raw: Option<&str>) -> Self {
        raw.and_then(|s| Self::from_str(s.trim()).ok())
            .unwrap_or_default()
    }
}

impl FromStr for SummaryApplyMode {
    type Err = MoteError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_lowercase().as_str() {
            "replace-summary-block" | "replace_summary_block" | "default" | "" => {
                Ok(Self::ReplaceSummaryBlock)
            }
            "append" => Ok(Self::Append),
            "replace-body" | "replace_body" => Ok(Self::ReplaceBody),
            other => Err(MoteError::Config(format!(
                "unsupported summary apply mode: {}",
                other
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TemplateFrontmatter {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub updated_at: String,
    /// 兼容用户直接在 Frontmatter 中内联撰写 prompt 的情况
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_structure: Option<String>,
}

/// 返回 Vault 下的模板目录路径：`<vault_root>/.mote/templates`
pub fn templates_dir(vault_root: &Path) -> PathBuf {
    vault_root.join(".mote").join("templates")
}

/// 判断是否为内置预设模板 ID
pub fn is_builtin_template_id(id: &str) -> bool {
    BUILTIN_IDS_ORDER.contains(&id)
}

/// 返回内置的 5 套高质量中文模板定义
pub fn builtin_templates() -> Vec<MeetingTemplate> {
    let default_ts = "2026-01-01T00:00:00+08:00".to_string();
    vec![
        MeetingTemplate {
            id: "meeting-standard".to_string(),
            name: "标准会议纪要".to_string(),
            description: "适用于项目同步、例会与跨团队沟通，快速提炼概览、核心结论、行动项与待决风险。".to_string(),
            category: "会议".to_string(),
            builtin: true,
            system_prompt: concat!(
                "你是一位严谨高效的中文高级会议秘书。请基于用户会中手写要点与双轨语音逐字稿，输出结构清晰、可直接归档与分发的标准会议纪要。\n",
                "撰写要点：\n",
                "- 去芜存菁：剔除寒暄、重复口语和无关插曲，保留核心事实、关键数据、决策依据与责任分工；\n",
                "- 行动项必须具象到「负责人（区分我/对方或具体人名）+ 动作 + 截止时间（如有）」，使用 Markdown 复选框 `- [ ]`；\n",
                "- 每条关键结论、行动项与待决风险均附带 `[mm:ss]` 时间戳，方便一键回听原音。"
            )
            .to_string(),
            output_structure: concat!(
                "## 会议概览\n",
                "- **主题**：用一句话概括本次会议的核心议题\n",
                "- **核心焦点**：提炼 2~4 个最关键的讨论方向\n\n",
                "## 核心结论\n",
                "- 列出已达成共识的决策与关键结论，每条后附 `[mm:ss]`\n\n",
                "## 行动项与负责人\n",
                "- [ ] **[我 / 负责人]** 具体待办事项（截止时间/交付物） `[mm:ss]`\n",
                "- [ ] **[对方 / 负责人]** 具体待办事项（截止时间/交付物） `[mm:ss]`\n\n",
                "## 待决风险与后续跟进\n",
                "- 列出尚未拍板的问题、阻塞点或潜在风险，附 `[mm:ss]`"
            )
            .to_string(),
            updated_at: default_ts.clone(),
        },
        MeetingTemplate {
            id: "tech-review".to_string(),
            name: "需求与技术评审".to_string(),
            description: "适用于 PRD 评审、架构设计与技术方案讨论，聚焦背景目标、方案共识、争议决策与接口排期。".to_string(),
            category: "研发".to_string(),
            builtin: true,
            system_prompt: concat!(
                "你是一位资深系统架构师兼技术 PM。请基于用户手写笔记与评审逐字稿，提炼专业准确的需求与技术评审纪要。\n",
                "撰写要点：\n",
                "- 严格纠正本地 ASR 对英文技术术语、组件名、协议名与字段名的误识别（如 Redis、SQLite、API、ONNX、gRPC、K8s 等）；\n",
                "- 重点还原技术权衡（Trade-off）：不仅写「选了什么」，更要简明写清「为什么不选备选方案」以及遗留边界条件；\n",
                "- 明确接口变更、依赖关系、风险回滚策略与排期里程碑，关键条目附 `[mm:ss]` 时间戳。"
            )
            .to_string(),
            output_structure: concat!(
                "## 背景与目标\n",
                "- 本次评审解决的核心业务/技术问题与验收指标 `[mm:ss]`\n\n",
                "## 方案共识\n",
                "- 确定的架构选型、数据模型、核心流程或边界约束 `[mm:ss]`\n\n",
                "## 争议与决策\n",
                "- **议题**：描述分歧点 → **各方观点（[我]/[对方]）** → **最终拍板与理由** `[mm:ss]`\n\n",
                "## 接口、依赖与排期\n",
                "- **接口/契约变更**：列出涉及的服务、接口或数据结构变更 `[mm:ss]`\n",
                "- [ ] **排期与里程碑**：负责人、节点时间与提测/上线计划 `[mm:ss]`"
            )
            .to_string(),
            updated_at: default_ts.clone(),
        },
        MeetingTemplate {
            id: "one-on-one".to_string(),
            name: "1-on-1 沟通记录".to_string(),
            description: "适用于主管与成员、导师或核心伙伴的一对一沟通，沉淀进展、卡点支持、坦诚反馈与下周期行动。".to_string(),
            category: "沟通".to_string(),
            builtin: true,
            system_prompt: concat!(
                "你是一位细腻客观的管理者沟通助理。请基于用户手写记录与 1-on-1 语音逐字稿，整理克制、温和且有行动指向的沟通记录。\n",
                "撰写要点：\n",
                "- 忠实区分 `[我]` 与 `[对方]` 的诉求、情绪信号与承诺，避免过度主观评判；\n",
                "- 突出具体卡点与明确需要的资源/协助，确保每项反馈都有可落地的下周期跟进动作；\n",
                "- 关键节点附 `[mm:ss]` 时间戳，便于后续复盘核对。"
            )
            .to_string(),
            output_structure: concat!(
                "## 进展同步\n",
                "- 近期关键成果、已完成事项与状态更新 `[mm:ss]`\n\n",
                "## 卡点与需要支持\n",
                "- 当前遇到的阻塞、协作难题或需要协调的资源 `[mm:ss]`\n\n",
                "## 反馈与建议\n",
                "- **[我] 的反馈/建议**：... `[mm:ss]`\n",
                "- **[对方] 的反馈/诉求**：... `[mm:ss]`\n\n",
                "## 下周期行动\n",
                "- [ ] **[我]** 承诺推进或支持的事项 `[mm:ss]`\n",
                "- [ ] **[对方]** 下阶段聚焦目标与交付项 `[mm:ss]`"
            )
            .to_string(),
            updated_at: default_ts.clone(),
        },
        MeetingTemplate {
            id: "interview-research".to_string(),
            name: "客户与用户访谈".to_string(),
            description: "适用于客户拜访、用户调研与需求深访，提炼受访背景、核心痛点、关键原话摘录与产品启示。".to_string(),
            category: "访谈".to_string(),
            builtin: true,
            system_prompt: concat!(
                "你是一位资深用户研究与产品洞察专家。请基于用户会中笔记与访谈逐字稿，输出证据扎实、洞察敏锐的访谈纪要。\n",
                "撰写要点：\n",
                "- 严格区分「受访者陈述的客观事实/原话」与「提炼出的产品洞察/假设」，禁止把推测伪装成原话；\n",
                "- 「关键原话摘录」需保留受访者最能体现痛点或使用场景的真实表达（仅做必要错字纠偏），并标注 `[mm:ss]`；\n",
                "- 结合 `[对方]` 的现有工作流与替代方案，提炼可验证的产品机会与优先级建议。"
            )
            .to_string(),
            output_structure: concat!(
                "## 受访背景\n",
                "- 受访者角色、使用场景、当前工具链与业务规模 `[mm:ss]`\n\n",
                "## 核心痛点\n",
                "- 按痛点频次与严重度提炼，写明触发场景与当前绕行做法 `[mm:ss]`\n\n",
                "## 关键原话摘录\n",
                "> 「高信息密度的受访者原话摘录」 `[mm:ss]`\n\n",
                "## 产品启示与后续验证\n",
                "- 提炼可执行的产品改进方向、需求优先级及待验证假设 `[mm:ss]`\n",
                "- [ ] 后续跟进动作（如回访、方案验证、需求入池） `[mm:ss]`"
            )
            .to_string(),
            updated_at: default_ts.clone(),
        },
        MeetingTemplate {
            id: "voice-to-article".to_string(),
            name: "口述成文与思路整理".to_string(),
            description: "适用于个人语音速记、播客草稿与灵感口述，去除口水词与口语重复，重组为结构清晰的流畅正文。".to_string(),
            category: "写作".to_string(),
            builtin: true,
            system_prompt: concat!(
                "你是一位克制而功底深厚的中文非虚构编辑。请将口语化的语音逐字稿与用户的手写提纲，整理为流畅、精准、结构清晰的书面文章/笔记。\n",
                "撰写要点：\n",
                "- 彻底清除「嗯、啊、那个、然后、就是说」等口水词，合并重复兜圈子的表达，修正病句与本地 ASR 同音错字；\n",
                "- 保留口述者原本的思想锋芒、独特比喻与核心论证逻辑，绝不擅自掺入空洞套话或违背原意的发挥；\n",
                "- 自动提炼自然的小标题组织段落，并在关键观点或金句段落后轻量标注 `[mm:ss]` 便于回听校验。"
            )
            .to_string(),
            output_structure: concat!(
                "## 核心主旨\n",
                "用 1~2 句精炼文字概括这段口述的核心观点。\n\n",
                "## 整理正文\n",
                "按逻辑脉络划分 2~4 个自然小节（使用 `### 小标题`），输出可直接阅读或发布的流畅中文段落，关键论断处附 `[mm:ss]`。\n\n",
                "## 关键要点速览\n",
                "- 提炼 3~5 条核心论点或可复用金句 `[mm:ss]`"
            )
            .to_string(),
            updated_at: default_ts,
        },
    ]
}

/// 首次加载或初始化 Vault 时自动补齐缺失的 5 套内置模板；
/// 绝不覆盖用户已经修改过的同名文件。
pub fn ensure_builtin_templates(vault_root: &Path) -> Result<()> {
    let dir = templates_dir(vault_root);
    fs::create_dir_all(&dir)?;
    for tpl in builtin_templates() {
        let path = dir.join(format!("{}.md", tpl.id));
        if !path.exists() {
            let content = serialize_template(&tpl)?;
            write_atomic(&path, content.as_bytes())?;
        }
    }
    Ok(())
}

/// 列出 Vault 中全部模板（自动补齐缺失内置模板；内置模板按预设顺序置顶，自定义模板按更新时间倒序排列）
pub fn list_templates(vault_root: &Path) -> Result<Vec<MeetingTemplate>> {
    ensure_builtin_templates(vault_root)?;
    let dir = templates_dir(vault_root);
    let mut templates = Vec::new();

    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if validate_template_id(stem).is_err() {
            continue;
        }
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if let Ok(tpl) = parse_template_file(stem, &raw) {
            templates.push(tpl);
        }
    }

    templates.sort_by(|a, b| {
        let rank_a = builtin_rank(&a.id);
        let rank_b = builtin_rank(&b.id);
        rank_a
            .cmp(&rank_b)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(templates)
}

/// 按 ID 读取单个模板
pub fn get_template(vault_root: &Path, id: &str) -> Result<MeetingTemplate> {
    validate_template_id(id)?;
    ensure_builtin_templates(vault_root)?;
    let path = templates_dir(vault_root).join(format!("{}.md", id));
    if !path.exists() {
        return Err(MoteError::Config(format!("template not found: {}", id)));
    }
    let raw = fs::read_to_string(&path)?;
    parse_template_file(id, &raw)
}

/// 新建或更新模板，原子写入 `.mote/templates/<id>.md`
pub fn save_template(vault_root: &Path, input: SaveTemplateInput) -> Result<MeetingTemplate> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err(MoteError::Config("模板名称不能为空".to_string()));
    }

    ensure_builtin_templates(vault_root)?;

    let id = match input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(existing_id) => {
            validate_template_id(existing_id)?;
            existing_id.to_string()
        }
        None => generate_template_id(name),
    };

    let template = MeetingTemplate {
        builtin: is_builtin_template_id(&id),
        id: id.clone(),
        name: name.to_string(),
        description: input.description.trim().to_string(),
        category: if input.category.trim().is_empty() {
            "自定义".to_string()
        } else {
            input.category.trim().to_string()
        },
        system_prompt: input.system_prompt.trim().to_string(),
        output_structure: input.output_structure.trim().to_string(),
        updated_at: Local::now().to_rfc3339(),
    };

    let content = serialize_template(&template)?;
    let path = templates_dir(vault_root).join(format!("{}.md", id));
    write_atomic(&path, content.as_bytes())?;
    Ok(template)
}

/// 删除自定义模板并返回剩余模板列表。
/// 内置预设模板不允许直接删除（请改用 `reset_builtin_template` 恢复默认）。
pub fn delete_template(vault_root: &Path, id: &str) -> Result<Vec<MeetingTemplate>> {
    validate_template_id(id)?;
    if is_builtin_template_id(id) {
        return Err(MoteError::Config(format!(
            "内置模板 '{}' 不可删除，如需还原请使用恢复默认功能",
            id
        )));
    }
    let path = templates_dir(vault_root).join(format!("{}.md", id));
    if !path.exists() {
        return Err(MoteError::Config(format!("template not found: {}", id)));
    }
    fs::remove_file(&path)?;
    list_templates(vault_root)
}

/// 将指定的内置模板重置为系统默认版本
pub fn reset_builtin_template(vault_root: &Path, id: &str) -> Result<MeetingTemplate> {
    validate_template_id(id)?;
    let mut tpl = builtin_templates()
        .into_iter()
        .find(|t| t.id == id)
        .ok_or_else(|| MoteError::Config(format!("'{}' 不是内置预设模板，无法恢复默认", id)))?;
    tpl.updated_at = Local::now().to_rfc3339();
    let dir = templates_dir(vault_root);
    fs::create_dir_all(&dir)?;
    let content = serialize_template(&tpl)?;
    write_atomic(&dir.join(format!("{}.md", tpl.id)), content.as_bytes())?;
    Ok(tpl)
}

/// 将毫秒格式化为 `[mm:ss]`（达到 1 小时时为 `[hh:mm:ss]`）
pub fn format_timestamp_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("[{:02}:{:02}:{:02}]", hours, mins, secs)
    } else {
        format!("[{:02}:{:02}]", mins, secs)
    }
}

/// 将结构化双轨转写片段格式化为带时间戳与说话人标记的纯文本（供 Prompt 与展示复用）
pub fn format_segments_for_prompt(segments: &[TranscriptSegment]) -> String {
    let mut lines = Vec::with_capacity(segments.len());
    for seg in segments {
        let text = seg.text.trim();
        if text.is_empty() {
            continue;
        }
        let speaker = match seg.track {
            AudioTrack::Me => "[我]",
            AudioTrack::Other => "[对方]",
            AudioTrack::Mixed => "[混合]",
        };
        lines.push(format!("{} {} {}", format_timestamp_ms(seg.start_ms), speaker, text));
    }
    lines.join("\n")
}

/// 便捷重载：直接基于 `TranscriptSegment` 切片构建三明治上下文消息
pub fn build_meeting_summary_messages(
    template: &MeetingTemplate,
    user_notes: &str,
    segments: &[TranscriptSegment],
) -> Vec<ChatMessage> {
    let transcript_text = format_segments_for_prompt(segments);
    build_summary_messages(template, user_notes, &transcript_text)
}

/// 三明治上下文拼装器：
/// 将「模板系统指令 + 四大强约束」放在 System，
/// 将「用户会中手写笔记（最高权重锚点）+ 双轨带时间戳逐字稿 + 底部强收束」放在 User。
pub fn build_summary_messages(
    template: &MeetingTemplate,
    user_notes: &str,
    transcript_text: &str,
) -> Vec<ChatMessage> {
    let clean_notes = extract_user_notes_without_summary(user_notes);
    let notes_section = if clean_notes.is_empty() {
        "（用户会中未手写额外笔记，请直接依据逐字稿提炼重点）".to_string()
    } else {
        clean_notes
    };

    let system_content = format!(
        concat!(
            "你是本地笔记应用 Mote 的专业会议纪要与语音整理助手。\n",
            "当前选用模板：{name}\n\n",
            "【模板专属要求】\n",
            "{system_prompt}\n\n",
            "【必须严格遵守的四项核心规则】\n",
            "1. 用户会中手写笔记是最高权重锚点：用户在会议过程中手写的关键词、结论、问题与待办，代表用户最关心的核心信息，必须完整吸收并重点展开，不得遗漏或与之矛盾；当逐字稿与手写笔记在专有名词、数字或人名上有细微出入时，优先采信用户手写笔记。\n",
            "2. 自动纠正本地离线语音识别（ASR）错误：原始逐字稿来自离线语音识别，可能存在中文同音错字、中英混说拼写偏差、断句标点瑕疵或轻微重复，请结合上下文与用户手写笔记自动纠偏，输出准确、自然的书面中文。\n",
            "3. 关键结论与待办必须附带 `[mm:ss]` 时间戳引用：凡属核心结论、重要决策、原话摘录、风险点与行动项，请在句末附带其来源的 `[mm:ss]`（超过 1 小时用 `[hh:mm:ss]`）时间戳，以便一键跳转回听原音；严禁编造逐字稿中不存在的时间戳。\n",
            "4. 清晰区分双轨说话人：逐字稿中 `[我]` 代表笔记作者本人（本地麦克风），`[对方]` 代表其他参会方/外部会议声音（系统音频），`[混合]` 代表单轨录音。整理观点归属与行动项时，须明确区分「我」与「对方」的观点与待办。\n\n",
            "【目标输出 Markdown 结构】\n",
            "{output_structure}\n\n",
            "输出格式约束：请直接输出符合上述结构的干净 Markdown 正文，不要在最外层包裹 ```markdown 代码块，不要输出开场寒暄或结束语，不要输出 `<!-- mote:summary:start -->` 注释标记。"
        ),
        name = template.name,
        system_prompt = template.system_prompt.trim(),
        output_structure = template.output_structure.trim()
    );

    let user_content = format!(
        concat!(
            "请严格按照「{name}」模板整理本次录音内容。\n\n",
            "=== 一、用户会中手写笔记（最高权重锚点）===\n",
            "{notes}\n\n",
            "=== 二、双轨原始逐字稿（含 [mm:ss] 时间戳与 [我]/[对方] 标记）===\n",
            "{transcript}\n\n",
            "=== 三、输出收束提醒 ===\n",
            "请融合上述手写笔记与逐字稿，自动修正同音错字，在关键结论与待办后标注 `[mm:ss]` 时间戳，明确区分 `[我]` 与 `[对方]`，直接输出结构清晰的 Markdown 纪要正文："
        ),
        name = template.name,
        notes = notes_section,
        transcript = transcript_text.trim()
    );

    vec![
        ChatMessage::system(system_content),
        ChatMessage::user(user_content),
    ]
}

/// 将超长逐字稿按行边界安全切分为若干块（每块不超过 `max_chunk_chars` 字符，且不截断 UTF-8 字符）
pub fn split_transcript_chunks(transcript_text: &str, max_chunk_chars: usize) -> Vec<String> {
    let target = max_chunk_chars.max(200);
    let trimmed = transcript_text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.chars().count() <= target {
        return vec![trimmed.to_string()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_chars = 0usize;

    for raw_line in trimmed.lines() {
        let line = raw_line.trim_end();
        let line_chars = line.chars().count();

        // 若单行本身超过 target（极端无换行逐字稿），按标点/字符安全切分
        if line_chars > target {
            if !current.is_empty() {
                chunks.push(current.trim().to_string());
                current.clear();
                current_chars = 0;
            }
            for sub in split_long_line_safely(line, target) {
                chunks.push(sub);
            }
            continue;
        }

        let extra = if current.is_empty() { 0 } else { 1 };
        if current_chars + extra + line_chars > target && !current.is_empty() {
            chunks.push(current.trim().to_string());
            current.clear();
            current_chars = 0;
        }

        if !current.is_empty() {
            current.push('\n');
            current_chars += 1;
        }
        current.push_str(line);
        current_chars += line_chars;
    }

    if !current.trim().is_empty() {
        chunks.push(current.trim().to_string());
    }

    chunks
}

fn split_long_line_safely(line: &str, target: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut start = 0usize;

    while start < chars.len() {
        let hard_end = (start + target).min(chars.len());
        if hard_end == chars.len() {
            let s: String = chars[start..hard_end].iter().collect();
            let s = s.trim();
            if !s.is_empty() {
                out.push(s.to_string());
            }
            break;
        }

        // 在后 25% 区间内优先寻找自然句末标点或空白切分
        let search_floor = start + (target * 3 / 4);
        let mut split_at = hard_end;
        for idx in (search_floor..hard_end).rev() {
            let ch = chars[idx];
            if matches!(
                ch,
                '。' | '！' | '？' | '；' | '.' | '!' | '?' | ';' | '，' | ',' | ' '
            ) {
                split_at = idx + 1;
                break;
            }
        }

        let piece: String = chars[start..split_at].iter().collect();
        let piece = piece.trim();
        if !piece.is_empty() {
            out.push(piece.to_string());
        }
        start = split_at;
    }

    out
}

/// 流式生成会议纪要（短/中会议单轮流式直出；超过 12,000 字符的长会议自动启用 Map-Reduce 分段提炼 + 流式总装）
///
/// - `on_delta`：实时推送阶段进度提示（长会议 Map 阶段）以及最终纪要的流式增量文本；
/// - 返回值：最终可写入卡片正文的纯净 Markdown 纪要（不包含 Map 阶段进度提示或外层代码块围栏）。
pub fn generate_meeting_summary_streaming(
    client: &LlmClient,
    template: &MeetingTemplate,
    user_notes: &str,
    transcript_text: &str,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let trimmed_transcript = transcript_text.trim();
    if trimmed_transcript.is_empty() {
        return Err(MoteError::Llm(
            "原始逐字稿为空，无法生成会议纪要".to_string(),
        ));
    }

    let clean_notes = extract_user_notes_without_summary(user_notes);
    let total_chars = trimmed_transcript.chars().count();

    if total_chars <= MAP_REDUCE_THRESHOLD_CHARS {
        let messages = build_summary_messages(template, &clean_notes, trimmed_transcript);
        let raw = client.stream_chat_completion(&messages, DEFAULT_SUMMARY_TIMEOUT_SECS, on_delta)?;
        return Ok(normalize_generated_summary(&raw));
    }

    // 长会议两阶段 Map-Reduce：按 ~8,000 字/段先提炼各段高密度事实要点，再流式总装
    let chunks = split_transcript_chunks(trimmed_transcript, MAP_CHUNK_TARGET_CHARS);
    let total_chunks = chunks.len();

    let partial_summaries: Vec<String> = if total_chunks >= 3 {
        // 3 段及以上使用 std::thread::scope 配合最多 3 个并发工作线程执行 Map 阶段，
        // 通过 mpsc channel 将进度与结果回传至主线程，安全有序地调用非 Send 的 on_delta 回调。
        const MAX_MAP_CONCURRENCY: usize = 3;
        let worker_count = total_chunks.min(MAX_MAP_CONCURRENCY);
        on_delta(&format!(
            "> 正在分段提炼长会议内容（共 {} 段，{} 路并发）...\n",
            total_chunks, worker_count
        ));

        let next_idx = AtomicUsize::new(0);
        let cancelled = AtomicBool::new(false);
        let mut ordered_slots: Vec<Option<String>> = vec![None; total_chunks];
        let mut first_err: Option<MoteError> = None;

        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel::<(usize, Result<String>)>();

            for _ in 0..worker_count {
                let worker_tx = tx.clone();
                let next_idx_ref = &next_idx;
                let cancelled_ref = &cancelled;
                let chunks_ref = &chunks;
                let clean_notes_ref = &clean_notes;

                scope.spawn(move || loop {
                    if cancelled_ref.load(Ordering::Acquire) {
                        break;
                    }
                    let idx = next_idx_ref.fetch_add(1, Ordering::AcqRel);
                    if idx >= total_chunks {
                        break;
                    }
                    let step = idx + 1;
                    let map_messages = build_map_chunk_messages(
                        template,
                        clean_notes_ref,
                        &chunks_ref[idx],
                        step,
                        total_chunks,
                    );
                    let mut noop = |_d: &str| {};
                    let res = client.stream_chat_completion(
                        &map_messages,
                        DEFAULT_SUMMARY_TIMEOUT_SECS,
                        &mut noop,
                    );
                    if res.is_err() {
                        cancelled_ref.store(true, Ordering::Release);
                    }
                    if worker_tx.send((idx, res)).is_err() {
                        break;
                    }
                });
            }
            drop(tx);

            let mut completed = 0usize;
            for (idx, res) in rx {
                match res {
                    Ok(extracted) => {
                        completed += 1;
                        ordered_slots[idx] = Some(format!(
                            "### 第 {}/{} 段提炼要点\n{}",
                            idx + 1,
                            total_chunks,
                            normalize_generated_summary(&extracted)
                        ));
                        on_delta(&format!(
                            "> 正在分段提炼长会议内容（{}/{}）...\n",
                            completed, total_chunks
                        ));
                    }
                    Err(err) => {
                        cancelled.store(true, Ordering::Release);
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
            }
        });

        if let Some(err) = first_err {
            return Err(err);
        }

        ordered_slots
            .into_iter()
            .enumerate()
            .map(|(idx, slot)| {
                slot.ok_or_else(|| {
                    MoteError::Llm(format!(
                        "missing map summary for chunk {}/{}",
                        idx + 1,
                        total_chunks
                    ))
                })
            })
            .collect::<Result<Vec<String>>>()?
    } else {
        let mut summaries = Vec::with_capacity(total_chunks);
        for (idx, chunk) in chunks.iter().enumerate() {
            let step = idx + 1;
            on_delta(&format!(
                "> 正在分段提炼长会议内容（{}/{}）...\n",
                step, total_chunks
            ));

            let map_messages = build_map_chunk_messages(
                template,
                &clean_notes,
                chunk,
                step,
                total_chunks,
            );
            let mut noop = |_d: &str| {};
            let extracted = client.stream_chat_completion(
                &map_messages,
                DEFAULT_SUMMARY_TIMEOUT_SECS,
                &mut noop,
            )?;
            summaries.push(format!(
                "### 第 {}/{} 段提炼要点\n{}",
                step,
                total_chunks,
                normalize_generated_summary(&extracted)
            ));
        }
        summaries
    };

    on_delta("\n");

    let combined_map = partial_summaries.join("\n\n---\n\n");
    let reduce_messages = build_reduce_summary_messages(template, &clean_notes, &combined_map);
    let final_raw =
        client.stream_chat_completion(&reduce_messages, DEFAULT_SUMMARY_TIMEOUT_SECS, on_delta)?;
    Ok(normalize_generated_summary(&final_raw))
}

fn build_map_chunk_messages(
    template: &MeetingTemplate,
    clean_user_notes: &str,
    chunk_text: &str,
    chunk_index: usize,
    total_chunks: usize,
) -> Vec<ChatMessage> {
    let notes_hint = if clean_user_notes.is_empty() {
        "（无额外手写笔记）"
    } else {
        clean_user_notes
    };

    let system = concat!(
        "你是长会议分段提炼助手。你的任务是从长会议的一段原始语音逐字稿中，高保真提炼出所有关键信息，供下一阶段总装为完整纪要。\n",
        "硬性要求：\n",
        "1. 保留所有关键事实、数据、决策、争议点、风险、重要原话与行动项，不要过度压缩丢失细节；\n",
        "2. 每条要点必须保留原始 `[mm:ss]`（或 `[hh:mm:ss]`）时间戳，严禁编造或丢弃时间戳；\n",
        "3. 严格保留 `[我]` 与 `[对方]` 的说话人归属；\n",
        "4. 结合上下文与用户手写笔记中的专有名词，顺手纠正本地语音识别的同音错字；\n",
        "5. 直接输出精炼的 Markdown 列表，不要加开场白。"
    );

    let user = format!(
        concat!(
            "最终目标模板：{tpl_name}\n",
            "当前正在提炼：第 {idx}/{total} 段逐字稿\n\n",
            "【用户会中手写笔记（重点关注词与事实锚点）】\n",
            "{notes}\n\n",
            "【本段双轨逐字稿】\n",
            "{chunk}\n\n",
            "请提炼本段全部关键要点（务必保留 `[mm:ss]` 与 `[我]/[对方]`）："
        ),
        tpl_name = template.name,
        idx = chunk_index,
        total = total_chunks,
        notes = notes_hint,
        chunk = chunk_text
    );

    vec![ChatMessage::system(system), ChatMessage::user(user)]
}

fn build_reduce_summary_messages(
    template: &MeetingTemplate,
    clean_user_notes: &str,
    combined_map_notes: &str,
) -> Vec<ChatMessage> {
    let mut messages = build_summary_messages(template, clean_user_notes, combined_map_notes);
    if let Some(user_msg) = messages.last_mut() {
        user_msg.content = user_msg.content.replace(
            "=== 二、双轨原始逐字稿（含 [mm:ss] 时间戳与 [我]/[对方] 标记）===",
            "=== 二、长会议分段提炼汇总（已保留 [mm:ss] 时间戳与 [我]/[对方] 标记）===",
        );
    }
    messages
}

/// 剥离 LLM 偶发包裹的最外层 ```markdown ... ``` 代码块围栏与多余的 summary marker
fn normalize_generated_summary(raw: &str) -> String {
    let mut s = raw.replace("\r\n", "\n").trim().to_string();
    if let Some(rest) = s
        .strip_prefix("```markdown\n")
        .or_else(|| s.strip_prefix("```md\n"))
        .or_else(|| s.strip_prefix("```\n"))
    {
        if let Some(inner) = rest.strip_suffix("\n```") {
            s = inner.trim().to_string();
        }
    }
    s = s
        .replace(SUMMARY_START_MARKER, "")
        .replace(SUMMARY_END_MARKER, "")
        .trim()
        .to_string();
    s
}

/// 从卡片正文中剥离上次 AI 生成的 `<!-- mote:summary:start --> ... <!-- mote:summary:end -->` 区块，
/// 返回纯净的用户手写笔记，确保换模板重生成时不会把旧 AI 纪要误当成用户手写要点。
pub fn extract_user_notes_without_summary(body: &str) -> String {
    let normalized = body.replace("\r\n", "\n");
    let mut rest = normalized.as_str();
    let mut out = String::with_capacity(normalized.len());

    while let Some(start_idx) = rest.find(SUMMARY_START_MARKER) {
        let before = &rest[..start_idx];
        let after_start = &rest[start_idx + SUMMARY_START_MARKER.len()..];
        let Some(rel_end_idx) = after_start.find(SUMMARY_END_MARKER) else {
            // 若仅有孤立开始标记而无结束标记，保守保留原内容避免误删用户文字
            out.push_str(rest);
            return collapse_edge_blank_lines(&out);
        };

        out.push_str(before.trim_end_matches('\n'));
        let after_end = &after_start[rel_end_idx + SUMMARY_END_MARKER.len()..];
        let after_trimmed = after_end.trim_start_matches('\n');
        if !out.trim().is_empty() && !after_trimmed.is_empty() {
            out.push_str("\n\n");
        }
        rest = after_trimmed;
    }

    out.push_str(rest);
    collapse_edge_blank_lines(&out)
}

fn collapse_edge_blank_lines(text: &str) -> String {
    let trimmed = text.trim_matches('\n');
    if trimmed.trim().is_empty() {
        String::new()
    } else {
        trimmed.to_string()
    }
}

/// 按指定模式将新生成的纪要 Markdown 无损合并到现有笔记正文：
/// - `ReplaceSummaryBlock`（默认）：用 `<!-- mote:summary:start --> ... <!-- mote:summary:end -->` 包裹；
///   若正文中已存在该区块，原地精准替换该区块并原样保留区块前后的用户手写笔记；
///   若不存在，则将纪要区块置于正文顶部，用户手写笔记完整保留在下方。
/// - `Append`：保留全部原有正文，在末尾用分隔线追加新纪要。
/// - `ReplaceBody`：用新纪要整体替换正文。
pub fn apply_summary_to_body(
    existing_body: &str,
    summary_md: &str,
    mode: SummaryApplyMode,
) -> String {
    let clean_summary = normalize_generated_summary(summary_md);
    let normalized_existing = existing_body.replace("\r\n", "\n");

    match mode {
        SummaryApplyMode::ReplaceSummaryBlock => {
            let wrapped = format!(
                "{}\n{}\n{}",
                SUMMARY_START_MARKER, clean_summary, SUMMARY_END_MARKER
            );

            if let Some((start_idx, end_idx)) = find_summary_block_span(&normalized_existing) {
                let before = &normalized_existing[..start_idx];
                let after = &normalized_existing[end_idx..];
                let mut result = String::with_capacity(
                    before.len() + wrapped.len() + after.len() + 2,
                );
                result.push_str(before);
                result.push_str(&wrapped);
                result.push_str(after);
                ensure_trailing_newline(result)
            } else if normalized_existing.trim().is_empty() {
                format!("{}\n", wrapped)
            } else {
                let preserved = normalized_existing.trim_matches('\n');
                format!("{}\n\n{}\n", wrapped, preserved)
            }
        }
        SummaryApplyMode::Append => {
            if normalized_existing.trim().is_empty() {
                format!("{}\n", clean_summary)
            } else {
                format!(
                    "{}\n\n---\n\n{}\n",
                    normalized_existing.trim_end_matches('\n'),
                    clean_summary
                )
            }
        }
        SummaryApplyMode::ReplaceBody => {
            if clean_summary.is_empty() {
                String::new()
            } else {
                format!("{}\n", clean_summary)
            }
        }
    }
}

fn find_summary_block_span(text: &str) -> Option<(usize, usize)> {
    let start_idx = text.find(SUMMARY_START_MARKER)?;
    let search_from = start_idx + SUMMARY_START_MARKER.len();
    let rel_end = text[search_from..].find(SUMMARY_END_MARKER)?;
    let end_idx = search_from + rel_end + SUMMARY_END_MARKER.len();
    Some((start_idx, end_idx))
}

fn ensure_trailing_newline(mut s: String) -> String {
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

fn builtin_rank(id: &str) -> usize {
    BUILTIN_IDS_ORDER
        .iter()
        .position(|&x| x == id)
        .unwrap_or(usize::MAX)
}

fn validate_template_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 64 {
        return Err(MoteError::InvalidId(id.to_string()));
    }
    let valid = id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid || id.starts_with('.') || id.contains("..") {
        return Err(MoteError::InvalidId(id.to_string()));
    }
    Ok(())
}

fn generate_template_id(name: &str) -> String {
    let mut rng = rand::thread_rng();
    let suffix: String = (0..4)
        .map(|_| {
            let idx = rng.gen_range(0..ID_ALPHABET.len());
            ID_ALPHABET[idx] as char
        })
        .collect();

    let ascii_slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else if c.is_whitespace() || c == '-' || c == '_' {
                '-'
            } else {
                '\0'
            }
        })
        .filter(|&c| c != '\0')
        .collect();

    let compact_slug: String = ascii_slug
        .split('-')
        .filter(|seg| !seg.is_empty())
        .collect::<Vec<_>>()
        .join("-");

    if !compact_slug.is_empty() {
        let prefix: String = compact_slug.chars().take(32).collect();
        format!("{}-{}", prefix, suffix)
    } else {
        format!("tpl-{}-{}", Local::now().format("%Y%m%d%H%M%S"), suffix)
    }
}

fn serialize_template(tpl: &MeetingTemplate) -> Result<String> {
    let fm = TemplateFrontmatter {
        id: tpl.id.clone(),
        name: tpl.name.clone(),
        description: tpl.description.clone(),
        category: tpl.category.clone(),
        builtin: tpl.builtin,
        updated_at: tpl.updated_at.clone(),
        system_prompt: None,
        output_structure: None,
    };
    let yaml = serde_yaml::to_string(&fm)?;
    let yaml_trimmed = yaml.trim_start_matches("---\n").trim_end();

    // 若 system_prompt 本身碰巧包含独立行 `## 输出结构`，自动附加不可见注释分隔符确保 100% 无损回读
    let needs_explicit_markers = tpl
        .system_prompt
        .lines()
        .any(|l| l.trim() == OUTPUT_STRUCTURE_HEADING);

    let body = if needs_explicit_markers {
        format!(
            "{}\n{}\n\n{}\n{}",
            SYSTEM_PROMPT_SECTION_MARKER,
            tpl.system_prompt.trim(),
            OUTPUT_STRUCTURE_SECTION_MARKER,
            tpl.output_structure.trim()
        )
    } else {
        format!(
            "{}\n\n{}\n\n{}\n\n{}",
            SYSTEM_PROMPT_HEADING,
            tpl.system_prompt.trim(),
            OUTPUT_STRUCTURE_HEADING,
            tpl.output_structure.trim()
        )
    };

    Ok(format!("---\n{}\n---\n\n{}\n", yaml_trimmed, body))
}

fn parse_template_file(fallback_id: &str, raw: &str) -> Result<MeetingTemplate> {
    let stripped_bom = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized = stripped_bom.replace("\r\n", "\n");
    let (fm_opt, body) = split_yaml_frontmatter(&normalized)?;

    let (system_from_body, structure_from_body) = split_template_body(&body);

    if let Some(fm) = fm_opt {
        // 文件名 stem 始终是模板文件的权威 ID，防止外部复制文件未改 YAML id 产生重复幽灵模板
        let id = fallback_id.trim().to_string();
        validate_template_id(&id)?;
        let name = if fm.name.trim().is_empty() {
            id.clone()
        } else {
            fm.name.trim().to_string()
        };
        let system_prompt = fm
            .system_prompt
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(system_from_body);
        let output_structure = fm
            .output_structure
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or(structure_from_body);

        Ok(MeetingTemplate {
            builtin: fm.builtin || is_builtin_template_id(&id),
            id,
            name,
            description: fm.description.trim().to_string(),
            category: if fm.category.trim().is_empty() {
                "自定义".to_string()
            } else {
                fm.category.trim().to_string()
            },
            system_prompt,
            output_structure,
            updated_at: fm.updated_at,
        })
    } else {
        // 兼容用户直接放入 `.mote/templates/` 的无 Frontmatter 纯 Markdown 模板文件
        validate_template_id(fallback_id)?;
        Ok(MeetingTemplate {
            builtin: is_builtin_template_id(fallback_id),
            id: fallback_id.to_string(),
            name: fallback_id.to_string(),
            description: String::new(),
            category: "自定义".to_string(),
            system_prompt: system_from_body,
            output_structure: structure_from_body,
            updated_at: String::new(),
        })
    }
}

fn split_yaml_frontmatter(normalized: &str) -> Result<(Option<TemplateFrontmatter>, String)> {
    let Some(first_nl) = normalized.find('\n') else {
        return Ok((None, normalized.to_string()));
    };
    if normalized[..first_nl].trim_end() != "---" {
        return Ok((None, normalized.to_string()));
    }
    let rest = &normalized[first_nl + 1..];
    let mut offset = 0usize;
    let mut end_idx = None;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches('\n').trim_end();
        if trimmed == "---" || trimmed == "..." {
            end_idx = Some((offset, offset + line.len()));
            break;
        }
        offset += line.len();
    }
    let Some((yaml_end, body_start)) = end_idx else {
        return Err(MoteError::Frontmatter(
            "unterminated template YAML frontmatter".to_string(),
        ));
    };
    let yaml_str = &rest[..yaml_end];
    let fm: TemplateFrontmatter = serde_yaml::from_str(yaml_str)
        .map_err(|e| MoteError::Frontmatter(e.to_string()))?;
    let body = rest[body_start..].trim_start_matches('\n').to_string();
    Ok((Some(fm), body))
}

fn split_template_body(body: &str) -> (String, String) {
    // 1. 优先识别显式注释分隔符
    if let (Some(sys_pos), Some(out_pos)) = (
        body.find(SYSTEM_PROMPT_SECTION_MARKER),
        body.find(OUTPUT_STRUCTURE_SECTION_MARKER),
    ) {
        if sys_pos < out_pos {
            let sys_start = sys_pos + SYSTEM_PROMPT_SECTION_MARKER.len();
            let out_start = out_pos + OUTPUT_STRUCTURE_SECTION_MARKER.len();
            return (
                body[sys_start..out_pos].trim().to_string(),
                body[out_start..].trim().to_string(),
            );
        }
    }

    // 2. 识别标准可读标题 `## 系统指令` 与 `## 输出结构`
    let mut sys_lines = Vec::new();
    let mut out_lines = Vec::new();
    let mut mode = 0u8; // 0=未进入, 1=系统指令, 2=输出结构
    let mut found_explicit_heading = false;

    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed == SYSTEM_PROMPT_HEADING && mode == 0 {
            mode = 1;
            found_explicit_heading = true;
            continue;
        }
        if trimmed == OUTPUT_STRUCTURE_HEADING && mode != 2 {
            mode = 2;
            found_explicit_heading = true;
            continue;
        }
        match mode {
            1 => sys_lines.push(line),
            2 => out_lines.push(line),
            _ => {}
        }
    }

    if found_explicit_heading {
        return (
            sys_lines.join("\n").trim().to_string(),
            out_lines.join("\n").trim().to_string(),
        );
    }

    // 3. 兜底：若用户手写的模板没有分段标题，则整个正文作为输出结构
    (
        "请根据提供的模板结构整理会议纪要。".to_string(),
        body.trim().to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use tempfile::tempdir;

    fn loopback_allowed() -> bool {
        let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
            return false;
        };
        let Ok(addr) = listener.local_addr() else {
            return false;
        };
        TcpStream::connect(addr).is_ok()
    }

    #[test]
    fn ensure_builtin_templates_creates_five_and_never_overwrites_user_edits() {
        let dir = tempdir().unwrap();
        let list = list_templates(dir.path()).unwrap();
        assert_eq!(list.len(), 5);
        assert_eq!(
            list.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec![
                "meeting-standard",
                "tech-review",
                "one-on-one",
                "interview-research",
                "voice-to-article",
            ]
        );
        assert!(list.iter().all(|t| t.builtin));

        // 用户修改内置模板后，再次 ensure/list 绝不可覆盖
        let edited = save_template(
            dir.path(),
            SaveTemplateInput {
                id: Some("meeting-standard".into()),
                name: "我的团队标准会议纪要".into(),
                description: "定制版描述".into(),
                category: "会议".into(),
                system_prompt: "自定义系统指令，含特殊行\n## 输出结构\n不应破坏解析".into(),
                output_structure: "## 团队结论\n- 要点".into(),
            },
        )
        .unwrap();
        assert!(edited.builtin);

        ensure_builtin_templates(dir.path()).unwrap();
        let reloaded = get_template(dir.path(), "meeting-standard").unwrap();
        assert_eq!(reloaded.name, "我的团队标准会议纪要");
        assert_eq!(reloaded.system_prompt, edited.system_prompt);
        assert_eq!(reloaded.output_structure, "## 团队结论\n- 要点");

        // 恢复默认后还原内置文案
        let reset = reset_builtin_template(dir.path(), "meeting-standard").unwrap();
        assert_eq!(reset.name, "标准会议纪要");
        assert!(reset.output_structure.contains("行动项与负责人"));
    }

    #[test]
    fn template_crud_and_security_validation() {
        let dir = tempdir().unwrap();

        // 新增自定义模板（中文名自动生成安全 ID）
        let created = save_template(
            dir.path(),
            SaveTemplateInput {
                id: None,
                name: "周报速写模板".into(),
                description: "将口述周进展整理成周报".into(),
                category: "周报".into(),
                system_prompt: "提炼本周产出与下周计划".into(),
                output_structure: "## 本周完成\n## 下周计划".into(),
            },
        )
        .unwrap();
        assert!(!created.builtin);
        assert!(created.id.starts_with("tpl-"));

        let all = list_templates(dir.path()).unwrap();
        assert_eq!(all.len(), 6);

        // 内置模板不可直接删除
        assert!(delete_template(dir.path(), "tech-review").is_err());

        // 路径穿越必须被拦截
        assert!(get_template(dir.path(), "../secret").is_err());
        assert!(delete_template(dir.path(), "../../etc/passwd").is_err());

        // 删除自定义模板后恢复为 5 套内置模板
        let after_del = delete_template(dir.path(), &created.id).unwrap();
        assert_eq!(after_del.len(), 5);
        assert!(get_template(dir.path(), &created.id).is_err());
    }

    #[test]
    fn lossless_summary_block_apply_and_extract() {
        let user_notes = "我的会中手写要点：\n- 确认 Redis 过期时间设为 30m\n- 提醒张三更新接口文档";
        let summary_v1 = "## 会议概览\n- 讨论缓存策略 [00:35]\n\n## 行动项\n- [ ] [我] 提交 PR [02:10]";

        // 1. 首次写入（默认 ReplaceSummaryBlock）：纪要置顶，用户手写笔记完好保留在下方
        let body_v1 = apply_summary_to_body(user_notes, summary_v1, SummaryApplyMode::ReplaceSummaryBlock);
        assert!(body_v1.starts_with(SUMMARY_START_MARKER));
        assert!(body_v1.contains(summary_v1));
        assert!(body_v1.contains("确认 Redis 过期时间设为 30m"));

        // 2. 提取纯净手写笔记：必须 100% 还原，不包含上次 AI 纪要
        let extracted = extract_user_notes_without_summary(&body_v1);
        assert_eq!(extracted, user_notes);

        // 3. 换模板二次生成：仅替换纪要区块，绝不破坏用户手写笔记
        let summary_v2 = "## 技术方案共识\n- 采用本地缓存 + Redis 双层架构 [01:15]";
        let body_v2 = apply_summary_to_body(&body_v1, summary_v2, SummaryApplyMode::ReplaceSummaryBlock);
        assert!(!body_v2.contains("讨论缓存策略"));
        assert!(body_v2.contains("采用本地缓存 + Redis 双层架构 [01:15]"));
        assert_eq!(extract_user_notes_without_summary(&body_v2), user_notes);

        // 4. 用户在纪要区块上方和下方都写了手写笔记时，换模板仍原地精准替换
        let custom_pos_body = format!(
            "上方手写标题\n\n{}\n旧纪要\n{}\n\n下方手写补充",
            SUMMARY_START_MARKER, SUMMARY_END_MARKER
        );
        let replaced_in_place =
            apply_summary_to_body(&custom_pos_body, "新纪要内容", SummaryApplyMode::ReplaceSummaryBlock);
        assert!(replaced_in_place.contains("上方手写标题"));
        assert!(replaced_in_place.contains("新纪要内容"));
        assert!(replaced_in_place.contains("下方手写补充"));
        assert!(!replaced_in_place.contains("旧纪要"));
        assert_eq!(
            extract_user_notes_without_summary(&replaced_in_place),
            "上方手写标题\n\n下方手写补充"
        );

        // 5. Append 与 ReplaceBody 模式
        let appended = apply_summary_to_body(user_notes, "追加纪要", SummaryApplyMode::Append);
        assert!(appended.starts_with("我的会中手写要点："));
        assert!(appended.contains("\n\n---\n\n追加纪要\n"));

        let replaced_all =
            apply_summary_to_body(user_notes, "```markdown\n全新正文\n```", SummaryApplyMode::ReplaceBody);
        assert_eq!(replaced_all, "全新正文\n");
    }

    #[test]
    fn build_summary_messages_includes_all_four_anchors_and_formats_segments() {
        let tpl = builtin_templates().remove(0);
        let segments = vec![
            TranscriptSegment {
                start_ms: 15_000,
                end_ms: 21_000,
                track: AudioTrack::Me,
                text: "今天我们先确认 Redis 缓存穿透方案".into(),
            },
            TranscriptSegment {
                start_ms: 85_000,
                end_ms: 92_000,
                track: AudioTrack::Other,
                text: "好的，我周三前把接口文档补齐".into(),
            },
        ];

        // 传入带有旧纪要块的正文，确认拼装时会自动剥离旧纪要、只保留纯净手写笔记
        let dirty_body = format!(
            "{}\n旧的错误纪要\n{}\n\n重点核对布隆过滤器内存占用",
            SUMMARY_START_MARKER, SUMMARY_END_MARKER
        );
        let msgs = build_meeting_summary_messages(&tpl, &dirty_body, &segments);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "system");
        assert_eq!(msgs[1].role, "user");

        assert!(msgs[0].content.contains("最高权重锚点"));
        assert!(msgs[0].content.contains("同音错字"));
        assert!(msgs[0].content.contains("[mm:ss]"));
        assert!(msgs[0].content.contains("[我]"));
        assert!(msgs[0].content.contains("[对方]"));

        assert!(msgs[1].content.contains("重点核对布隆过滤器内存占用"));
        assert!(!msgs[1].content.contains("旧的错误纪要"));
        assert!(msgs[1].content.contains("[00:15] [我] 今天我们先确认 Redis 缓存穿透方案"));
        assert!(msgs[1].content.contains("[01:25] [对方] 好的，我周三前把接口文档补齐"));
    }

    #[test]
    fn split_transcript_chunks_respects_line_and_utf8_boundaries() {
        // 构造超过 12,000 字符的带换行双轨逐字稿
        let mut long_transcript = String::new();
        for i in 0..450 {
            let mins = i / 6;
            let secs = (i % 6) * 10;
            let speaker = if i % 2 == 0 { "[我]" } else { "[对方]" };
            long_transcript.push_str(&format!(
                "[{:02}:{:02}] {} 这是第 {} 条详细的会议讨论内容，用于验证长文本自动分块不会破坏任意一条发言行。\n",
                mins, secs, speaker, i
            ));
        }
        assert!(long_transcript.chars().count() > MAP_REDUCE_THRESHOLD_CHARS);

        let chunks = split_transcript_chunks(&long_transcript, MAP_CHUNK_TARGET_CHARS);
        assert!(chunks.len() >= 2);
        for chunk in &chunks {
            assert!(chunk.chars().count() <= MAP_CHUNK_TARGET_CHARS);
            // 每一块的每一行都必须以 '[' 开头，证明没有拦腰截断行
            for line in chunk.lines() {
                assert!(line.starts_with('['));
            }
        }

        // 极端测试：无换行超长纯中文行，不能 UTF-8 panic
        let no_newline = "测试中文长句不断句安全切分。".repeat(300);
        let sub_chunks = split_transcript_chunks(&no_newline, 500);
        assert!(sub_chunks.len() >= 8);
        for c in &sub_chunks {
            assert!(c.chars().count() <= 500);
        }
    }

    #[test]
    fn map_reduce_streaming_runs_map_then_reduce_on_long_transcript() {
        if !loopback_allowed() {
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        // 超过 12,000 字且约 15,000 字 -> 按 8,000 字切分为 2 段 Map + 1 次 Reduce = 共 3 次请求
        let mut long_transcript = String::new();
        for i in 0..320 {
            long_transcript.push_str(&format!(
                "[{:02}:{:02}] [我] 这是第 {} 条长会议测试记录，包含核心决策与排期节点确认信息。\n",
                i / 60,
                i % 60,
                i
            ));
        }
        let expected_chunks =
            split_transcript_chunks(&long_transcript, MAP_CHUNK_TARGET_CHARS).len();
        assert!(expected_chunks >= 2);
        let total_requests = expected_chunks + 1;

        let server = thread::spawn(move || {
            for req_idx in 0..total_requests {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 32768];
                    let _ = stream.read(&mut buf);
                    let sse = if req_idx < expected_chunks {
                        format!(
                            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"- 第{}段核心要点 [01:00]\"}}}}]}}\n\ndata: [DONE]\n",
                            req_idx + 1
                        )
                    } else {
                        concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"## 会议概览\\n\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"- 长会议最终总装纪要 [01:00]\"}}]}\n\n",
                            "data: [DONE]\n"
                        )
                        .to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse.len(),
                        sse
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    let _ = stream.shutdown(std::net::Shutdown::Write);
                    let mut drain = [0u8; 256];
                    while let Ok(n) = stream.read(&mut drain) {
                        if n == 0 {
                            break;
                        }
                    }
                }
            }
        });

        let client = LlmClient::new(format!("http://{}/v1", addr), None, "mock-long-model");
        let tpl = builtin_templates().remove(0);
        let mut streamed = String::new();
        let final_md = generate_meeting_summary_streaming(
            &client,
            &tpl,
            "重点关注排期节点",
            &long_transcript,
            &mut |delta| streamed.push_str(delta),
        )
        .unwrap();

        server.join().unwrap();

        // 流式回调包含阶段进度提示与最终总装内容
        assert!(streamed.contains("正在分段提炼长会议内容（1/"));
        assert!(streamed.contains("长会议最终总装纪要 [01:00]"));
        // 最终返回值必须纯净，不含 Map 阶段进度提示
        assert!(!final_md.contains("正在分段提炼"));
        assert_eq!(final_md, "## 会议概览\n- 长会议最终总装纪要 [01:00]");
    }

    #[test]
    fn map_reduce_concurrent_caps_at_three_workers_and_preserves_chunk_order() {
        if !loopback_allowed() {
            return;
        }
        use std::sync::Arc;
        use std::time::Duration;

        // 构造 >= 36,000 字 -> 切分为 >= 5 段 Map，验证并发度 <= 3、乱序返回仍按原段序号拼装 Reduce 输入
        let mut long_transcript = String::new();
        for i in 0..820 {
            long_transcript.push_str(&format!(
                "[{:02}:{:02}] [我] 这是第 {} 条超长会议并发 Map-Reduce 测试记录，用于验证分段顺序与并发上限控制。\n",
                i / 60,
                i % 60,
                i
            ));
        }
        let expected_chunks =
            split_transcript_chunks(&long_transcript, MAP_CHUNK_TARGET_CHARS).len();
        assert!(expected_chunks >= 4, "expected >= 4 chunks, got {}", expected_chunks);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let total_requests = expected_chunks + 1;

        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let reduce_payload = Arc::new(std::sync::Mutex::new(String::new()));

        let active_srv = Arc::clone(&active);
        let max_seen_srv = Arc::clone(&max_seen);
        let reduce_payload_srv = Arc::clone(&reduce_payload);

        let server = thread::spawn(move || {
            let mut handles = Vec::new();
            for _ in 0..total_requests {
                if let Ok((mut stream, _)) = listener.accept() {
                    let active_c = Arc::clone(&active_srv);
                    let max_c = Arc::clone(&max_seen_srv);
                    let reduce_c = Arc::clone(&reduce_payload_srv);
                    handles.push(thread::spawn(move || {
                        // 读取完整 HTTP 请求
                        let mut req_bytes = Vec::new();
                        let mut buf = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        while let Ok(n) = stream.read(&mut buf) {
                            if n == 0 {
                                break;
                            }
                            req_bytes.extend_from_slice(&buf[..n]);
                            if expected_total.is_none() {
                                if let Some(pos) = req_bytes
                                    .windows(4)
                                    .position(|w| w == b"\r\n\r\n")
                                {
                                    let header_str =
                                        String::from_utf8_lossy(&req_bytes[..pos]);
                                    let cl = header_str
                                        .lines()
                                        .find_map(|l| {
                                            let lower = l.to_lowercase();
                                            lower
                                                .strip_prefix("content-length:")
                                                .and_then(|v| v.trim().parse::<usize>().ok())
                                        })
                                        .unwrap_or(0);
                                    expected_total = Some(pos + 4 + cl);
                                }
                            }
                            if let Some(tot) = expected_total {
                                if req_bytes.len() >= tot {
                                    break;
                                }
                            }
                        }
                        let req_text = String::from_utf8_lossy(&req_bytes).to_string();

                        let sse = if let Some(marker_pos) = req_text.find("当前正在提炼：第 ") {
                            let cur = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                            max_c.fetch_max(cur, Ordering::SeqCst);

                            let rest = &req_text[marker_pos + "当前正在提炼：第 ".len()..];
                            let step: usize = rest
                                .split('/')
                                .next()
                                .and_then(|s| s.trim().parse().ok())
                                .unwrap_or(0);
                            // 刻意让先到的段睡更久，验证乱序完成但最终顺序严格保序
                            let delay_ms = ((expected_chunks + 1).saturating_sub(step) as u64) * 25;
                            thread::sleep(Duration::from_millis(delay_ms));
                            // 在写回响应前释放计数，杜绝客户端收到响应后立即发下一请求导致的计数竞态
                            active_c.fetch_sub(1, Ordering::SeqCst);
                            format!(
                                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"- MARKER_CHUNK_{} [01:00]\"}}}}]}}\n\ndata: [DONE]\n",
                                step
                            )
                        } else {
                            *reduce_c.lock().unwrap() = req_text;
                            "data: {\"choices\":[{\"delta\":{\"content\":\"## 并发汇总\\n- 全部完成 [01:00]\"}}]}\n\ndata: [DONE]\n".to_string()
                        };

                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            sse.len(),
                            sse
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        let _ = stream.shutdown(std::net::Shutdown::Write);
                    }));
                }
            }
            for h in handles {
                let _ = h.join();
            }
        });

        let client = LlmClient::new(format!("http://{}/v1", addr), None, "mock-concurrent");
        let tpl = builtin_templates().remove(0);
        let mut progress_deltas = Vec::new();
        let final_md = generate_meeting_summary_streaming(
            &client,
            &tpl,
            "并发验收要点",
            &long_transcript,
            &mut |delta| progress_deltas.push(delta.to_string()),
        )
        .unwrap();

        server.join().unwrap();

        // 并发数严格不超过 3 且确实并发（> 1）
        let observed_max = max_seen.load(Ordering::SeqCst);
        assert!(
            observed_max <= 3,
            "concurrency must not exceed 3, got {}",
            observed_max
        );
        assert!(
            observed_max >= 2,
            "expected concurrent map workers, got {}",
            observed_max
        );

        // Reduce 收到的汇总中，各段标记必须严格按 1..=expected_chunks 递增排列
        let reduce_req = reduce_payload.lock().unwrap().clone();
        let mut last_pos = 0usize;
        for step in 1..=expected_chunks {
            let needle = format!("MARKER_CHUNK_{}", step);
            let pos = reduce_req
                .find(&needle)
                .unwrap_or_else(|| panic!("missing {} in reduce request", needle));
            assert!(
                pos >= last_pos,
                "chunk {} appeared out of order (pos={} < last_pos={})",
                step,
                pos,
                last_pos
            );
            last_pos = pos;
        }

        // 进度回调必须有序出现 1/N .. N/N
        let joined = progress_deltas.join("");
        for step in 1..=expected_chunks {
            assert!(
                joined.contains(&format!("（{}/{}）", step, expected_chunks)),
                "missing ordered progress ({}/{})",
                step,
                expected_chunks
            );
        }
        assert_eq!(final_md, "## 并发汇总\n- 全部完成 [01:00]");
    }
}
