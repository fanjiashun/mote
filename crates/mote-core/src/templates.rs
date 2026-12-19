use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use base64::Engine as _;
use chrono::Local;
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::config::WritingStyle;
use crate::docx_template::{
    analyze_docx_template_bytes, build_docx_slot_alignment_prompt,
    build_markdown_structure_from_docx_layout, sanitize_docx_master_bytes, DocxTemplateLayout,
};
use crate::error::{MoteError, Result};
use crate::llm::{ChatMessage, LlmClient};
use crate::model::{AudioTrack, TranscriptSegment};
use crate::storage::write_atomic;
use crate::styles::{format_writing_style_directive, WritingStyleItem};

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

/// 旧版出厂内置模板默认时间戳（用于识别未手动修改过的旧默认文件并平滑升级）
const LEGACY_BUILTIN_UPDATED_AT: &str = "2026-01-01T00:00:00+08:00";
/// 当前版本出厂内置模板默认时间戳
const CURRENT_BUILTIN_UPDATED_AT: &str = "2026-12-19T00:00:00+08:00";

const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// 文档生成模板（对应 `.mote/templates/<id>.md`）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeetingTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub builtin: bool,
    /// 可选：该模板专属默认输出文风 ID（`None` 表示跟随全局默认文风）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_style: Option<String>,
    /// 可选：导出为 Word (.docx) 时的页眉文本（保留原企业文档页眉规范）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_text: Option<String>,
    /// 可选：导出为 Word (.docx) 时的页脚文本（保留原企业文档页脚/版权规范）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer_text: Option<String>,
    /// 是否关联了原版 Word 表格样式母版（`.mote/templates/<id>.docx`），导出 Word 时 100% 保留原版样式
    #[serde(default)]
    pub has_docx_template: bool,
    /// 原版 Word 表格样式布局（用于设置页/蒸馏页预览原版表格样式，不在平时笔记查看中生效）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docx_layout: Option<DocxTemplateLayout>,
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
    #[serde(default)]
    pub default_style: Option<String>,
    #[serde(default)]
    pub header_text: Option<String>,
    #[serde(default)]
    pub footer_text: Option<String>,
    /// 可选：上传原 `.docx` 蒸馏时附带的原始字节（base64），后端会自动清洗为安全样式母版保存
    #[serde(default)]
    pub docx_template_base64: Option<String>,
    /// 可选：对应的 Word 表格母版布局
    #[serde(default)]
    pub docx_layout: Option<DocxTemplateLayout>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer_text: Option<String>,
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
    let default_ts = CURRENT_BUILTIN_UPDATED_AT.to_string();
    vec![
        MeetingTemplate {
            id: "meeting-standard".to_string(),
            name: "标准会议纪要".to_string(),
            description: "适用于项目同步、例会与跨团队沟通，涵盖会议时间、参与人、核心结论、行动项与待决风险。".to_string(),
            category: "会议".to_string(),
            builtin: true,
            default_style: None,
            header_text: None,
            footer_text: None,
            has_docx_template: false,
            docx_layout: None,
            system_prompt: concat!(
                "你是一位严谨高效的中文高级会议秘书。请基于用户会中手写要点与语音逐字稿，输出高信息密度、可直接归档或发给客户的书面标准会议纪要。\n",
                "撰写要点：\n",
                "- 开篇清晰列出会议主题、会议时间（仅写日期，不写具体到分秒的时间）与参与人（优先从手写笔记和对话称呼中提取，未明确提及写「待补充」）；\n",
                "- 坚持「记录与总结体」，以事实、结论、方案差异与状态（已明确/初步倾向/待确认）为主语，严禁写成「某方演示了/介绍了/讨论了」的报道流水账；\n",
                "- 行动项必须具象到「负责人（具体人名或明确角色）+ 动作 + 截止时间（如有）」，使用 Markdown 复选框 `- [ ]`；\n",
                "- 全文保持正式简洁，严禁在结论、行动项或任何句末附带 `[mm:ss]` 等录音秒数时间戳。"
            )
            .to_string(),
            output_structure: concat!(
                "## 会议概览\n",
                "- **会议主题**：用一句话概括本次会议的核心议题\n",
                "- **会议时间**：YYYY-MM-DD（仅填写会议日期）\n",
                "- **参与人**：列出参会人姓名或角色（未提及则填「待补充」）\n",
                "- **核心焦点**：提炼 2~4 个最关键的讨论方向\n\n",
                "## 核心结论\n",
                "- 列出已达成共识的决策与关键结论\n\n",
                "## 行动项与负责人\n",
                "- [ ] **[我 / 负责人]** 具体待办事项（截止时间/交付物）\n",
                "- [ ] **[对方 / 负责人]** 具体待办事项（截止时间/交付物）\n\n",
                "## 待决风险与后续跟进\n",
                "- 列出尚未拍板的问题、阻塞点或潜在风险"
            )
            .to_string(),
            updated_at: default_ts.clone(),
        },
        MeetingTemplate {
            id: "tech-review".to_string(),
            name: "需求与技术评审".to_string(),
            description: "适用于 PRD 评审、架构设计与技术方案讨论，涵盖评审时间、参与人、方案共识、争议决策与接口排期。".to_string(),
            category: "研发".to_string(),
            builtin: true,
            default_style: None,
            header_text: None,
            footer_text: None,
            has_docx_template: false,
            docx_layout: None,
            system_prompt: concat!(
                "你是一位资深系统架构师兼技术 PM。请基于用户手写笔记与评审逐字稿，提炼专业准确的需求与技术评审纪要。\n",
                "撰写要点：\n",
                "- 开篇清晰列出评审主题、会议时间（仅写日期，不写具体到分秒的时间）与参与人（未明确提及写「待补充」）；\n",
                "- 严格纠正本地 ASR 对英文技术术语、组件名、协议名与字段名的误识别（如 Redis、SQLite、API、ONNX、gRPC、K8s 等）；\n",
                "- 重点还原技术权衡（Trade-off）：不仅写「选了什么」，更要简明写清「为什么不选备选方案」以及遗留边界条件；\n",
                "- 明确接口变更、依赖关系、风险回滚策略与排期里程碑；全文严禁附带 `[mm:ss]` 等录音秒数时间戳。"
            )
            .to_string(),
            output_structure: concat!(
                "## 会议信息\n",
                "- **评审主题**：用一句话概括本次评审的核心主题\n",
                "- **会议时间**：YYYY-MM-DD（仅填写会议日期）\n",
                "- **参与人**：列出参会人姓名或角色（未提及则填「待补充」）\n\n",
                "## 背景与目标\n",
                "- 本次评审解决的核心业务/技术问题与验收指标\n\n",
                "## 方案共识\n",
                "- 确定的架构选型、数据模型、核心流程或边界约束\n\n",
                "## 争议与决策\n",
                "- **议题**：描述分歧点 → **各方观点（[我]/[对方]）** → **最终拍板与理由**\n\n",
                "## 接口、依赖与排期\n",
                "- **接口/契约变更**：列出涉及的服务、接口或数据结构变更\n",
                "- [ ] **排期与里程碑**：负责人、节点时间与提测/上线计划"
            )
            .to_string(),
            updated_at: default_ts.clone(),
        },
        MeetingTemplate {
            id: "one-on-one".to_string(),
            name: "1-on-1 沟通记录".to_string(),
            description: "适用于主管与成员、导师或核心伙伴的一对一沟通，沉淀沟通信息、进展、卡点支持、反馈与下周期行动。".to_string(),
            category: "沟通".to_string(),
            builtin: true,
            default_style: None,
            header_text: None,
            footer_text: None,
            has_docx_template: false,
            docx_layout: None,
            system_prompt: concat!(
                "你是一位细腻客观的管理者沟通助理。请基于用户手写记录与 1-on-1 语音逐字稿，整理克制、温和且有行动指向的沟通记录。\n",
                "撰写要点：\n",
                "- 开篇简明列出沟通主题、沟通时间（仅写日期，不写具体到分秒的时间）与参与人（未明确提及写「待补充」）；\n",
                "- 忠实区分 `[我]` 与 `[对方]` 的诉求、情绪信号与承诺，避免过度主观评判；\n",
                "- 突出具体卡点与明确需要的资源/协助，确保每项反馈都有可落地的下周期跟进动作；\n",
                "- 全文保持自然流畅，严禁附带 `[mm:ss]` 等录音秒数时间戳。"
            )
            .to_string(),
            output_structure: concat!(
                "## 沟通信息\n",
                "- **沟通主题**：概括本次 1-on-1 的核心议题\n",
                "- **会议时间**：YYYY-MM-DD（仅填写日期）\n",
                "- **参与人**：列出沟通双方姓名或角色（未提及则填「待补充」）\n\n",
                "## 进展同步\n",
                "- 近期关键成果、已完成事项与状态更新\n\n",
                "## 卡点与需要支持\n",
                "- 当前遇到的阻塞、协作难题或需要协调的资源\n\n",
                "## 反馈与建议\n",
                "- **[我] 的反馈/建议**：...\n",
                "- **[对方] 的反馈/诉求**：...\n\n",
                "## 下周期行动\n",
                "- [ ] **[我]** 承诺推进或支持的事项\n",
                "- [ ] **[对方]** 下阶段聚焦目标与交付项"
            )
            .to_string(),
            updated_at: default_ts.clone(),
        },
        MeetingTemplate {
            id: "interview-research".to_string(),
            name: "客户与用户访谈".to_string(),
            description: "适用于客户拜访、用户调研与需求深访，提炼访谈信息、受访背景、核心痛点、关键原话摘录与产品启示。".to_string(),
            category: "访谈".to_string(),
            builtin: true,
            default_style: None,
            header_text: None,
            footer_text: None,
            has_docx_template: false,
            docx_layout: None,
            system_prompt: concat!(
                "你是一位资深用户研究与产品洞察专家。请基于用户会中笔记与访谈逐字稿，输出证据扎实、洞察敏锐、可直接分享的访谈纪要。\n",
                "撰写要点：\n",
                "- 开篇清晰列出访谈主题、会议时间（仅写日期，不写具体到分秒的时间）与参与人（受访客户/用户及我方人员，未明确提及写「待补充」）；\n",
                "- 严格区分「受访者陈述的客观事实/原话」与「提炼出的产品洞察/假设」，禁止把推测伪装成原话；\n",
                "- 「关键原话摘录」需保留受访者最能体现痛点或使用场景的真实表达（仅做必要错字纠偏），不要附带录音秒数时间戳；\n",
                "- 结合 `[对方]` 的现有工作流与替代方案，提炼可验证的产品机会与优先级建议。"
            )
            .to_string(),
            output_structure: concat!(
                "## 访谈信息\n",
                "- **访谈主题**：用一句话概括本次访谈目的\n",
                "- **会议时间**：YYYY-MM-DD（仅填写日期）\n",
                "- **参与人**：列出受访人及我方参会人（未提及则填「待补充」）\n\n",
                "## 受访背景\n",
                "- 受访者角色、使用场景、当前工具链与业务规模\n\n",
                "## 核心痛点\n",
                "- 按痛点频次与严重度提炼，写明触发场景与当前绕行做法\n\n",
                "## 关键原话摘录\n",
                "> 「高信息密度的受访者原话摘录」\n\n",
                "## 产品启示与后续验证\n",
                "- 提炼可执行的产品改进方向、需求优先级及待验证假设\n",
                "- [ ] 后续跟进动作（如回访、方案验证、需求入池）"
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
            default_style: None,
            header_text: None,
            footer_text: None,
            has_docx_template: false,
            docx_layout: None,
            system_prompt: concat!(
                "你是一位克制而功底深厚的中文非虚构编辑。请将口语化的语音逐字稿与用户的手写提纲，整理为流畅、精准、结构清晰的书面文章/笔记。\n",
                "撰写要点：\n",
                "- 彻底清除「嗯、啊、那个、然后、就是说」等口水词，合并重复兜圈子的表达，修正病句与本地 ASR 同音错字；\n",
                "- 保留口述者原本的思想锋芒、独特比喻与核心论证逻辑，绝不擅自掺入空洞套话或违背原意的发挥；\n",
                "- 自动提炼自然的小标题组织段落，全文严禁出现 `[mm:ss]` 等录音秒数时间戳。"
            )
            .to_string(),
            output_structure: concat!(
                "## 核心主旨\n",
                "用 1~2 句精炼文字概括这段口述的核心观点。\n\n",
                "## 整理正文\n",
                "按逻辑脉络划分 2~4 个自然小节（使用 `### 小标题`），输出可直接阅读或发布的流畅中文段落。\n\n",
                "## 关键要点速览\n",
                "- 提炼 3~5 条核心论点或可复用金句"
            )
            .to_string(),
            updated_at: default_ts,
        },
    ]
}

/// 首次加载或初始化 Vault 时自动补齐缺失的 5 套内置模板；
/// 若磁盘上仍是旧版未手动修改的出厂默认模板，自动平滑升级为新版；
/// 绝不覆盖用户已经手动修改过的模板文件。
pub fn ensure_builtin_templates(vault_root: &Path) -> Result<()> {
    let dir = templates_dir(vault_root);
    fs::create_dir_all(&dir)?;
    for tpl in builtin_templates() {
        let path = dir.join(format!("{}.md", tpl.id));
        if !path.exists() {
            let content = serialize_template(&tpl)?;
            write_atomic(&path, content.as_bytes())?;
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(existing) = parse_template_file(&tpl.id, &raw) {
                if existing.builtin && existing.updated_at.trim() == LEGACY_BUILTIN_UPDATED_AT {
                    let content = serialize_template(&tpl)?;
                    write_atomic(&path, content.as_bytes())?;
                }
            }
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
        if let Ok(mut tpl) = parse_template_file(stem, &raw) {
            hydrate_docx_master_meta(vault_root, &mut tpl);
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
    let mut tpl = parse_template_file(id, &raw)?;
    hydrate_docx_master_meta(vault_root, &mut tpl);
    Ok(tpl)
}

/// 读取模板关联的原版 Word 表格样式母版（若存在 `.mote/templates/<id>.docx` 与 `<id>.layout.json`）
pub fn load_template_docx_master(
    vault_root: &Path,
    id: &str,
) -> Result<Option<(Vec<u8>, DocxTemplateLayout)>> {
    validate_template_id(id)?;
    let dir = templates_dir(vault_root);
    let docx_path = dir.join(format!("{}.docx", id));
    let layout_path = dir.join(format!("{}.layout.json", id));
    if !docx_path.exists() || !layout_path.exists() {
        return Ok(None);
    }
    let docx_bytes = fs::read(&docx_path)?;
    let layout_raw = fs::read_to_string(&layout_path)?;
    let layout: DocxTemplateLayout = serde_json::from_str(&layout_raw)
        .map_err(|e| MoteError::Config(format!("解析 Word 母版布局失败: {}", e)))?;
    if !layout.has_tables {
        return Ok(None);
    }
    Ok(Some((docx_bytes, layout)))
}

fn hydrate_docx_master_meta(vault_root: &Path, tpl: &mut MeetingTemplate) {
    let dir = templates_dir(vault_root);
    let docx_path = dir.join(format!("{}.docx", tpl.id));
    let layout_path = dir.join(format!("{}.layout.json", tpl.id));
    if docx_path.exists() && layout_path.exists() {
        if let Ok(raw) = fs::read_to_string(&layout_path) {
            if let Ok(layout) = serde_json::from_str::<DocxTemplateLayout>(&raw) {
                if layout.has_tables {
                    tpl.has_docx_template = true;
                    tpl.docx_layout = Some(layout);
                }
            }
        }
    }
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

    let normalized_default_style = input
        .default_style
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let normalized_header_text = input
        .header_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let normalized_footer_text = input
        .footer_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut template = MeetingTemplate {
        builtin: is_builtin_template_id(&id),
        id: id.clone(),
        name: name.to_string(),
        description: input.description.trim().to_string(),
        category: if input.category.trim().is_empty() {
            "自定义".to_string()
        } else {
            input.category.trim().to_string()
        },
        default_style: normalized_default_style,
        header_text: normalized_header_text,
        footer_text: normalized_footer_text,
        has_docx_template: false,
        docx_layout: None,
        system_prompt: input.system_prompt.trim().to_string(),
        output_structure: input.output_structure.trim().to_string(),
        updated_at: Local::now().to_rfc3339(),
    };

    const MAX_DOCX_TEMPLATE_BASE64_BYTES: usize = 28 * 1024 * 1024;

    let content = serialize_template(&template)?;
    let dir = templates_dir(vault_root);
    let path = dir.join(format!("{}.md", id));
    let docx_path = dir.join(format!("{}.docx", id));
    let layout_path = dir.join(format!("{}.layout.json", id));

    enum DocxSavePlan {
        KeepExisting,
        RemoveExisting,
        WriteNew {
            sanitized_bytes: Vec<u8>,
            layout_json: String,
            compacted_layout: DocxTemplateLayout,
        },
    }

    // 在写任何磁盘文件前先完成全部 Base64 校验、解码、解析、清洗与序列化，杜绝半残落盘
    let docx_plan = if let Some(raw_b64) = input
        .docx_template_base64
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let payload = raw_b64
            .split_once("base64,")
            .map(|(_, b)| b)
            .unwrap_or(raw_b64)
            .trim();
        if payload.len() > MAX_DOCX_TEMPLATE_BASE64_BYTES {
            return Err(MoteError::Config(format!(
                "Word 样式母版体积过大（Base64 长度超过 {} 字节上限）",
                MAX_DOCX_TEMPLATE_BASE64_BYTES
            )));
        }
        let raw_bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .map_err(|e| MoteError::Config(format!("解码 Word 样式母版失败: {}", e)))?;
        let base_layout = match input.docx_layout {
            Some(l) if l.has_tables => l,
            _ => analyze_docx_template_bytes(&raw_bytes)?,
        };
        if base_layout.has_tables {
            let (sanitized_bytes, compacted_layout) =
                sanitize_docx_master_bytes(&raw_bytes, &base_layout)?;
            let layout_json = serde_json::to_string_pretty(&compacted_layout)?;
            DocxSavePlan::WriteNew {
                sanitized_bytes,
                layout_json,
                compacted_layout,
            }
        } else {
            DocxSavePlan::RemoveExisting
        }
    } else {
        DocxSavePlan::KeepExisting
    };

    // 全部校验与准备成功后，统一执行原子落盘
    write_atomic(&path, content.as_bytes())?;
    match docx_plan {
        DocxSavePlan::WriteNew {
            sanitized_bytes,
            layout_json,
            compacted_layout,
        } => {
            write_atomic(&docx_path, &sanitized_bytes)?;
            write_atomic(&layout_path, layout_json.as_bytes())?;
            template.has_docx_template = true;
            template.docx_layout = Some(compacted_layout);
        }
        DocxSavePlan::RemoveExisting => {
            let _ = fs::remove_file(&docx_path);
            let _ = fs::remove_file(&layout_path);
            template.has_docx_template = false;
            template.docx_layout = None;
        }
        DocxSavePlan::KeepExisting => {
            hydrate_docx_master_meta(vault_root, &mut template);
        }
    }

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
    let dir = templates_dir(vault_root);
    let path = dir.join(format!("{}.md", id));
    if !path.exists() {
        return Err(MoteError::Config(format!("template not found: {}", id)));
    }
    fs::remove_file(&path)?;
    let _ = fs::remove_file(dir.join(format!("{}.docx", id)));
    let _ = fs::remove_file(dir.join(format!("{}.layout.json", id)));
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
    let _ = fs::remove_file(dir.join(format!("{}.docx", tpl.id)));
    let _ = fs::remove_file(dir.join(format!("{}.layout.json", tpl.id)));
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

/// 剥离逐字稿每行行首的 `[mm:ss]` / `[hh:mm:ss]` 秒数时间戳前缀，保留说话人标记与正文
pub fn strip_transcript_timestamps(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            if let Some(after_open) = trimmed.strip_prefix('[') {
                if let Some(close_idx) = after_open.find(']') {
                    let inside = &after_open[..close_idx];
                    let parts: Vec<&str> = inside.split(':').collect();
                    let is_ts = (parts.len() == 2 || parts.len() == 3)
                        && parts
                            .iter()
                            .all(|p| !p.is_empty() && p.len() <= 3 && p.chars().all(|c| c.is_ascii_digit()));
                    if is_ts {
                        return after_open[close_idx + 1..].trim_start();
                    }
                }
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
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

/// 三明治上下文拼装器（不指定会议日期时走默认）
pub fn build_summary_messages(
    template: &MeetingTemplate,
    user_notes: &str,
    transcript_text: &str,
) -> Vec<ChatMessage> {
    build_summary_messages_with_meta(template, user_notes, transcript_text, None)
}

/// 文档生成上下文选项：融合日期元数据、输出文风（支持自定义文风）与已确认的个人写作习惯
#[derive(Debug, Clone, Default)]
pub struct DocumentGenerationOptions<'a> {
    pub meeting_date: Option<&'a str>,
    pub writing_style: WritingStyle,
    /// 若提供完整文风条目（含自定义文风），优先采用其名称与提示词
    pub writing_style_item: Option<&'a WritingStyleItem>,
    pub learned_preferences_prompt: Option<&'a str>,
}

/// 三明治上下文拼装器（支持传入会议日期元数据）
pub fn build_summary_messages_with_meta(
    template: &MeetingTemplate,
    user_notes: &str,
    transcript_text: &str,
    meeting_date: Option<&str>,
) -> Vec<ChatMessage> {
    build_summary_messages_with_options(
        template,
        user_notes,
        transcript_text,
        &DocumentGenerationOptions {
            meeting_date,
            writing_style: WritingStyle::Balanced,
            writing_style_item: None,
            learned_preferences_prompt: None,
        },
    )
}

/// 判断模板是否属于「纪要/记录/评审/访谈/汇报」等事实记录型模板（排除纯文章/口述成文类写作模板），
/// 用于在文档生成公共层全局启用「纪要记录体」泛化约束，而绝不误伤文章叙述体模板。
fn is_record_style_template(template: &MeetingTemplate) -> bool {
    if template.id == "voice-to-article" {
        return false;
    }
    let cat = template.category.trim().to_lowercase();
    if matches!(
        cat.as_str(),
        "写作" | "文章" | "创作" | "博客" | "公文" | "口述" | "writing" | "article" | "blog"
    ) {
        return false;
    }
    let name_lower = template.name.trim().to_lowercase();
    if name_lower.contains("口述成文") || name_lower.contains("写作") || name_lower.contains("文章") {
        return false;
    }
    true
}

/// 检测逐字稿是否包含双轨说话人标记（`[我]` / `[对方]`）
fn transcript_has_dual_track_markers(transcript: &str) -> bool {
    transcript.contains("[我]") || transcript.contains("[对方]")
}

/// 三明治上下文拼装器（完整版：融合模板指令 + 输出文风 + 已学习习惯与术语 + 全局纪要记录体协议）：
pub fn build_summary_messages_with_options(
    template: &MeetingTemplate,
    user_notes: &str,
    transcript_text: &str,
    options: &DocumentGenerationOptions<'_>,
) -> Vec<ChatMessage> {
    let clean_notes = extract_user_notes_without_summary(user_notes);
    let notes_section = if clean_notes.is_empty() {
        "（用户会中未手写额外笔记，请直接依据逐字稿提炼重点）".to_string()
    } else {
        clean_notes
    };
    let clean_transcript = strip_transcript_timestamps(transcript_text);
    let has_dual_track = transcript_has_dual_track_markers(&clean_transcript);
    let record_mode = is_record_style_template(template);
    let date_context = match options
        .meeting_date
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(d) => format!("文档/会议日期参考：{}\n\n", d),
        None => String::new(),
    };
    let learned_section = match options
        .learned_preferences_prompt
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(p) => format!("\n\n{}", p),
        None => String::new(),
    };

    let style_directive = match options.writing_style_item {
        Some(item) => format_writing_style_directive(item),
        None => options.writing_style.prompt_directive().to_string(),
    };
    let style_display_name = match options.writing_style_item {
        Some(item) => item.name.as_str(),
        None => options.writing_style.display_name_zh(),
    };

    let speaker_rule = if has_dual_track {
        "4. 清晰区分双轨说话人：逐字稿中 `[我]` 代表文档作者本人（本地麦克风），`[对方]` 代表其他参会方/外部声音（系统音频）。整理观点归属与行动项时，须明确区分双方责任与立场；若出现明确人名或清晰角色则优先写具体人名/角色。"
    } else {
        "4. 单轨录音说话人处理原则：当前逐字稿为单轨混音（`[语音]`/`[混合]`），未提供麦克风与系统音双轨分离标记。仅当手写笔记或对话原文中明确出现具体人名或清晰角色（如“客户技术侧 / 研发侧”）时才标注发言方；**严禁编造 `【参会方 A】`、`【参会方 B】`、`【发言方 A】` 等无意义代号**，未出现明确人名时直接按「议题/关注点主题」归类整理。"
    };

    let record_discipline_section = if record_mode {
        concat!(
            "【纪要记录与总结核心维度（全局铁律，高于模板占位示例字面措辞）】\n",
            "- 严禁「报道/介绍体」旁白：禁止以「某方演示了… / 开发人员介绍了… / 会上就…进行了讨论 / 询问了… / 指出… / 表示… / 与会方普遍认为…」这类描述开会过程或说话动作的旁白句式作主干。请直接以**客观事实、关键数据、方案差异、达成共识、风险判断、决策结果**为主语陈述，做到读完即知结论。\n",
            "- 落点状态显性化：每条关键讨论尽量交代明确落点——清晰区分「已明确 / 已定论」「初步倾向」「待确认 / 待验证」，绝不把已拍板结论和未决推测混写。\n",
            "- 问答与因果成对闭环：同一议题的「问题 / 担忧」与「现场答复 / 应对结论」必须归并在同一条或同一议题下紧邻呈现（有答复直写结论，现场未定标注「待确认」），严禁把提问放一段、答复拆到另一段让读者来回翻找。\n",
            "- 反假标签与模板占位自适应：绝不机械照搬模板里的 `【参会方A】`/`【发言方B】` 等示例占位字面；若原文未出现明确人名或清晰角色，自动按「核心议题 / 关注点主题」动态分组，不凑人数、不硬拆。\n\n"
        )
    } else {
        ""
    };

    let system_content = format!(
        concat!(
            "你是本地笔记应用 Mote 的专业 AI 文档整理与生成助手。\n",
            "当前选用文档模板：{name}\n\n",
            "{style_directive}\n\n",
            "【模板专属要求】\n",
            "{system_prompt}{learned_section}\n\n",
            "{record_discipline}",
            "【必须严格遵守的四项基础规则】\n",
            "1. 用户手写笔记是最高权重锚点（同时严格隔离私下备忘）：用户在过程中手写的关键词、人名、参会者、专有名词、数据与议题要点，代表用户最关心的核心信息，必须优先吸收并用于纠正语音识别偏差；但若其中夹杂明显属于私下吐槽、内部底牌或不宜对外公开的个人备忘，严禁原样写入对外文档。\n",
            "2. 自动纠正本地离线语音识别（ASR）错误：原始逐字稿来自离线语音识别，可能存在中文同音错字、中英混说拼写偏差、断句标点瑕疵或轻微重复，请结合上下文、用户手写笔记与术语对照表自动纠偏，输出准确、自然的中文文档。\n",
            "3. 正文保持整洁、严禁附带具体秒数时间戳：绝不要在结论、原话、行动项或任何段落中输出 `[mm:ss]`、`[hh:mm:ss]` 等录音秒数标记；若模板包含「会议时间」字段，仅填写日期（如 YYYY-MM-DD），不要写具体到分秒的时间；若模板包含「参与人」字段，请结合手写笔记与对话称呼提取参会人姓名或角色，未明确提及则填「待补充」。\n",
            "{speaker_rule}\n\n",
            "【目标输出 Markdown 结构】\n",
            "{output_structure}\n\n",
            "输出格式约束：请直接输出符合上述结构的干净 Markdown 文档正文，不要在最外层包裹 ```markdown 代码块，不要输出开场寒暄或结束语，不要输出 `<!-- mote:summary:start -->` 注释标记。"
        ),
        name = template.name,
        style_directive = style_directive,
        system_prompt = template.system_prompt.trim(),
        learned_section = learned_section,
        record_discipline = record_discipline_section,
        speaker_rule = speaker_rule,
        output_structure = template.output_structure.trim()
    );

    let transcript_heading = if has_dual_track {
        "=== 二、双轨语音逐字稿（含 [我]/[对方] 说话人标记）==="
    } else {
        "=== 二、语音逐字稿（单轨录音）==="
    };

    let record_closing_reminder = if record_mode {
        "以「事实/结论/方案取舍/问答闭环/行动项」维度直接记录总结，禁止写成「某方演示了/介绍了/询问了/指出」的旁白报道体，禁止输出【参会方A/B】假标签，"
    } else {
        ""
    };

    let user_content = format!(
        concat!(
            "请严格按照「{name}」模板与「{style_name}」文风整理本次录音内容为可直接阅读或对外发送的文档。\n\n",
            "{date_context}",
            "=== 一、用户手写笔记（最高权重锚点）===\n",
            "{notes}\n\n",
            "{transcript_heading}\n",
            "{transcript}\n\n",
            "=== 三、输出收束提醒 ===\n",
            "请融合上述手写笔记与逐字稿，自动修正同音错字，遵循指定文风与已确认的写作习惯，{record_closing_reminder}不要附带任何 `[mm:ss]` 秒数或具体到分秒的时间，直接输出结构清晰的 Markdown 文档正文："
        ),
        name = template.name,
        style_name = style_display_name,
        date_context = date_context,
        notes = notes_section,
        transcript_heading = transcript_heading,
        transcript = clean_transcript.trim(),
        record_closing_reminder = record_closing_reminder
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
    generate_meeting_summary_streaming_with_meta(
        client,
        template,
        user_notes,
        transcript_text,
        None,
        on_delta,
    )
}

/// 流式生成文档（支持传入会议日期元数据）
pub fn generate_meeting_summary_streaming_with_meta(
    client: &LlmClient,
    template: &MeetingTemplate,
    user_notes: &str,
    transcript_text: &str,
    meeting_date: Option<&str>,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    generate_meeting_summary_streaming_with_options(
        client,
        template,
        user_notes,
        transcript_text,
        &DocumentGenerationOptions {
            meeting_date,
            writing_style: WritingStyle::Balanced,
            writing_style_item: None,
            learned_preferences_prompt: None,
        },
        on_delta,
    )
}

/// 流式生成文档（完整版：融合日期、输出文风与已学写作习惯，长文本自动 Map-Reduce）
pub fn generate_meeting_summary_streaming_with_options(
    client: &LlmClient,
    template: &MeetingTemplate,
    user_notes: &str,
    transcript_text: &str,
    options: &DocumentGenerationOptions<'_>,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let cleaned_transcript = strip_transcript_timestamps(transcript_text);
    let trimmed_transcript = cleaned_transcript.trim();
    if trimmed_transcript.is_empty() {
        return Err(MoteError::Llm(
            "原始逐字稿为空，无法生成文档".to_string(),
        ));
    }

    let clean_notes = extract_user_notes_without_summary(user_notes);
    let total_chars = trimmed_transcript.chars().count();

    if total_chars <= MAP_REDUCE_THRESHOLD_CHARS {
        let messages =
            build_summary_messages_with_options(template, &clean_notes, trimmed_transcript, options);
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

    let combined_map = hierarchical_reduce_summaries(
        client,
        template,
        &clean_notes,
        partial_summaries,
        on_delta,
    )?;
    let reduce_messages =
        build_reduce_summary_messages(template, &clean_notes, &combined_map, options);
    let final_raw =
        client.stream_chat_completion(&reduce_messages, DEFAULT_SUMMARY_TIMEOUT_SECS, on_delta)?;
    Ok(normalize_generated_summary(&final_raw))
}

/// 当超长会议（如 2+ 小时）的 Map 汇总结果仍超过 `MAP_REDUCE_THRESHOLD_CHARS` 时，
/// 自动执行分批层级 Reduce 压缩，避免最终总装超出模型上下文窗口。
fn hierarchical_reduce_summaries(
    client: &LlmClient,
    template: &MeetingTemplate,
    clean_user_notes: &str,
    partial_summaries: Vec<String>,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    const MAX_HIERARCHICAL_ROUNDS: usize = 3;
    const SEP: &str = "\n\n---\n\n";

    let mut current = partial_summaries;
    for round in 1..=MAX_HIERARCHICAL_ROUNDS {
        let joined = current.join(SEP);
        if joined.chars().count() <= MAP_REDUCE_THRESHOLD_CHARS || current.len() <= 1 {
            return Ok(joined);
        }

        // 将当前各段按上下文预算分组，保证每批至少合并 2 段（末尾余 1 段除外），确保段数严格收敛
        let mut batches: Vec<Vec<String>> = Vec::new();
        let mut cur_batch: Vec<String> = Vec::new();
        let mut cur_chars = 0usize;
        for seg in current {
            let seg_chars = seg.chars().count();
            let would_exceed = !cur_batch.is_empty()
                && cur_batch.len() >= 2
                && cur_chars + seg_chars > MAP_REDUCE_THRESHOLD_CHARS;
            if would_exceed {
                batches.push(std::mem::take(&mut cur_batch));
                cur_chars = 0;
            }
            cur_chars += seg_chars + SEP.len();
            cur_batch.push(seg);
        }
        if !cur_batch.is_empty() {
            batches.push(cur_batch);
        }
        // 若所有段全部落进同一批次（说明两段加起来就超限），强制对半拆分保证推进
        if batches.len() == 1 && batches[0].len() >= 3 {
            let single = batches.pop().unwrap();
            let mid = single.len() / 2;
            let (left, right) = single.split_at(mid);
            batches.push(left.to_vec());
            batches.push(right.to_vec());
        }

        let total_batches = batches.len();
        let mut next_level = Vec::with_capacity(total_batches);
        for (idx, group) in batches.into_iter().enumerate() {
            if group.len() == 1 {
                next_level.push(group.into_iter().next().unwrap());
                continue;
            }
            let step = idx + 1;
            on_delta(&format!(
                "> 会议内容较长，正在进行第 {} 轮层级汇总（{}/{}）...\n",
                round, step, total_batches
            ));
            let group_text = group.join(SEP);
            let msgs = build_hierarchical_reduce_messages(
                template,
                clean_user_notes,
                &group_text,
                round,
                step,
                total_batches,
            );
            let mut noop = |_d: &str| {};
            let merged =
                client.stream_chat_completion(&msgs, DEFAULT_SUMMARY_TIMEOUT_SECS, &mut noop)?;
            next_level.push(format!(
                "### 第 {} 轮层级汇总（{}/{}）\n{}",
                round,
                step,
                total_batches,
                normalize_generated_summary(&merged)
            ));
        }
        on_delta("\n");
        current = next_level;
    }

    Ok(current.join(SEP))
}

fn build_hierarchical_reduce_messages(
    template: &MeetingTemplate,
    clean_user_notes: &str,
    grouped_summaries: &str,
    round: usize,
    batch_index: usize,
    total_batches: usize,
) -> Vec<ChatMessage> {
    let notes_hint = if clean_user_notes.is_empty() {
        "（无额外手写笔记）"
    } else {
        clean_user_notes
    };

    let system = concat!(
        "你是超长会议层级汇总压缩助手。你的任务是将多段已提炼的会议要点合并去重，压缩为更紧凑但信息零损失的高密度事实与结论摘要，供最终阶段总装为正式文档。\n",
        "硬性要求：\n",
        "1. 合并重复议题、保留全部关键结论、数据指标、方案差异、问题与答复、风险与行动项（含负责人与截止时间）；\n",
        "2. 严禁编造事实或丢失未决待确认事项；\n",
        "3. 直接输出精炼的 Markdown 要点列表，不要加开场白。"
    );

    let user = format!(
        "目标文档模板：{tpl_name}\n\n\
        === 用户手写笔记（优先对齐）===\n{notes}\n\n\
        === 第 {round} 轮第 {idx}/{total} 组待合并要点 ===\n{summaries}\n\n\
        请输出去重合并后的高密度要点摘要：",
        tpl_name = template.name,
        notes = notes_hint,
        round = round,
        idx = batch_index,
        total = total_batches,
        summaries = grouped_summaries,
    );

    vec![ChatMessage::system(system), ChatMessage::user(user)]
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
        "你是长会议分段提炼助手。你的任务是从长会议的一段原始语音逐字稿中，以高密度「事实与结论记录」形式提炼出所有关键信息，供下一阶段总装为完整纪要。\n",
        "硬性要求：\n",
        "1. 以「客观事实、关键数据、方案差异、已达共识、问题与对应答复（或待确认）、风险与行动项」维度直接沉淀，避免写成「某方演示了/介绍了/讨论了」的流水账旁白；\n",
        "2. 保留出现的具体参会人称呼与明确角色，若逐字稿有 `[我]`/`[对方]` 标记则严格保留，但严禁编造「参会方A/B」等虚假代号；\n",
        "3. 将同一议题的提问与现场答复紧邻成对记录，未解决的标注「待确认」；\n",
        "4. 不要在要点中附带 `[mm:ss]` 等录音秒数时间戳，顺手结合上下文与手写笔记纠正同音错字；\n",
        "5. 直接输出精炼的 Markdown 列表，不要加开场白。"
    );

    let has_dual = transcript_has_dual_track_markers(chunk_text);
    let chunk_label = if has_dual {
        "【本段双轨逐字稿】"
    } else {
        "【本段语音逐字稿（单轨）】"
    };

    let user = format!(
        concat!(
            "最终目标模板：{tpl_name}\n",
            "当前正在提炼：第 {idx}/{total} 段逐字稿\n\n",
            "【用户会中手写笔记（重点关注词与事实锚点）】\n",
            "{notes}\n\n",
            "{chunk_label}\n",
            "{chunk}\n\n",
            "请以「事实/结论/问答闭环/行动项」维度提炼本段全部关键要点（不附带秒数时间戳）："
        ),
        tpl_name = template.name,
        idx = chunk_index,
        total = total_chunks,
        notes = notes_hint,
        chunk_label = chunk_label,
        chunk = chunk_text
    );

    vec![ChatMessage::system(system), ChatMessage::user(user)]
}

fn build_reduce_summary_messages(
    template: &MeetingTemplate,
    clean_user_notes: &str,
    combined_map_notes: &str,
    options: &DocumentGenerationOptions<'_>,
) -> Vec<ChatMessage> {
    let mut messages =
        build_summary_messages_with_options(template, clean_user_notes, combined_map_notes, options);
    if let Some(user_msg) = messages.last_mut() {
        user_msg.content = user_msg
            .content
            .replace(
                "=== 二、双轨语音逐字稿（含 [我]/[对方] 说话人标记）===",
                "=== 二、长内容分段提炼汇总（已保留 [我]/[对方] 说话人标记）===",
            )
            .replace(
                "=== 二、语音逐字稿（单轨录音）===",
                "=== 二、长内容分段提炼汇总（单轨录音）===",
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
        default_style: tpl.default_style.clone(),
        header_text: tpl.header_text.clone(),
        footer_text: tpl.footer_text.clone(),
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
            default_style: fm
                .default_style
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            header_text: fm
                .header_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            footer_text: fm
                .footer_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            has_docx_template: false,
            docx_layout: None,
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
            default_style: None,
            header_text: None,
            footer_text: None,
            has_docx_template: false,
            docx_layout: None,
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

/// 从已有样例文档中「蒸馏」提炼出的可编辑模板草稿（已剔除具体事实，仅保留结构、字段与撰写风格规范）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DistilledTemplateDraft {
    pub name: String,
    pub category: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer_text: Option<String>,
    /// 若来自含表格的 `.docx` 文档，保留原版 Word 表格布局供预览与导出保真回填
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docx_layout: Option<DocxTemplateLayout>,
    pub system_prompt: String,
    pub output_structure: String,
    /// `true` 表示由 AI 深度蒸馏；`false` 表示未配置 LLM 时走本地结构规则粗提
    pub used_llm: bool,
}

#[derive(Debug, Deserialize)]
struct DistillLlmPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    default_style: Option<String>,
    #[serde(default)]
    header_text: Option<String>,
    #[serde(default)]
    footer_text: Option<String>,
    #[serde(default)]
    system_prompt: String,
    #[serde(default)]
    output_structure: String,
}

/// 从用户上传/粘贴的历史文档中「蒸馏」出通用文档模板：
/// - 彻底剥离具体人名、公司名、日期、金额与业务事实；
/// - 动态明细表/列表仅保留 1 行示例并显式要求按实际内容动态增减行数，绝不写死固定行数；
/// - 优雅拆解 Word 表单式外框合并大表，杜绝 `| | | |` 残缺空列，保留规整表格与页眉/页脚规范；
/// - 配置了 LLM 时执行深度蒸馏，否则自动降级为本地结构启发式骨架提取。
pub fn distill_template_from_sample(
    client: Option<&LlmClient>,
    sample_text: &str,
    filename_hint: Option<&str>,
    available_styles: &[WritingStyleItem],
) -> Result<DistilledTemplateDraft> {
    distill_template_from_sample_with_chrome(
        client,
        sample_text,
        filename_hint,
        None,
        None,
        available_styles,
    )
}

pub fn distill_template_from_sample_with_chrome(
    client: Option<&LlmClient>,
    sample_text: &str,
    filename_hint: Option<&str>,
    sample_header: Option<&str>,
    sample_footer: Option<&str>,
    available_styles: &[WritingStyleItem],
) -> Result<DistilledTemplateDraft> {
    distill_template_from_sample_full(
        client,
        sample_text,
        filename_hint,
        sample_header,
        sample_footer,
        None,
        available_styles,
    )
}

/// 截断超长蒸馏样例：保留头部 `head_chars` 与尾部 `tail_chars`（确保文末行动项/待办明细表不被截断）。
fn truncate_sample_head_tail(text: &str, head_chars: usize, tail_chars: usize) -> String {
    let total = text.chars().count();
    if total <= head_chars.saturating_add(tail_chars) {
        return text.to_string();
    }
    let head: String = text.chars().take(head_chars).collect();
    let tail: String = text.chars().skip(total - tail_chars).collect();
    let omitted = total.saturating_sub(head_chars + tail_chars);
    format!(
        "{}\n\n…（已省略中间 {} 字，以下保留文档末尾章节与待办明细表）…\n\n{}",
        head, omitted, tail
    )
}

/// 完整版模板蒸馏：支持传入原 `.docx` 表格母版布局，使平时笔记的清爽分段 Markdown 骨架与
/// 导出 Word 时的原表格槽位 100% 一一对齐。
pub fn distill_template_from_sample_full(
    client: Option<&LlmClient>,
    sample_text: &str,
    filename_hint: Option<&str>,
    sample_header: Option<&str>,
    sample_footer: Option<&str>,
    docx_layout: Option<&DocxTemplateLayout>,
    available_styles: &[WritingStyleItem],
) -> Result<DistilledTemplateDraft> {
    let normalized = sample_text.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(MoteError::Config("样例文档内容为空，无法提取模板".to_string()));
    }

    let clean_header = sample_header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let clean_footer = sample_footer
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let active_layout = docx_layout.filter(|l| l.has_tables).cloned();

    let Some(llm) = client else {
        let mut draft = distill_template_heuristic(trimmed, filename_hint);
        draft.header_text = clean_header;
        draft.footer_text = clean_footer;
        if let Some(ref layout) = active_layout {
            let aligned_md = build_markdown_structure_from_docx_layout(layout);
            if !aligned_md.trim().is_empty() {
                draft.output_structure = aligned_md;
            }
            draft.docx_layout = Some(layout.clone());
        }
        return Ok(draft);
    };

    let truncated = truncate_sample_head_tail(trimmed, 9_000, 5_000);

    let style_catalog = if available_styles.is_empty() {
        "balanced (平衡清晰), formal (正式商务), conversational (自然口语), professional (专业严谨)".to_string()
    } else {
        available_styles
            .iter()
            .map(|s| format!("{} ({})", s.id, s.name))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let filename_line = filename_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|f| format!("样例文件名参考：{}\n", f))
        .unwrap_or_default();

    let chrome_hint = match (&clean_header, &clean_footer) {
        (Some(h), Some(f)) => format!("原文档页眉：{}\n原文档页脚：{}\n", h, f),
        (Some(h), None) => format!("原文档页眉：{}\n", h),
        (None, Some(f)) => format!("原文档页脚：{}\n", f),
        (None, None) => String::new(),
    };

    let slot_alignment_hint = active_layout
        .as_ref()
        .map(|l| format!("{}\n\n", build_docx_slot_alignment_prompt(l)))
        .unwrap_or_default();

    let system = concat!(
        "你是 Mote 笔记应用的「模板与写作习惯蒸馏专家」。你的任务是从用户提供的任意真实历史文档（会议纪要、客户访谈、技术评审、项目周报、复盘报告等）中，从内容语义与写作习惯层面反向提炼出一套干净、通用、可直接复用的中文 Markdown 空模板。\n",
        "必须严格遵守以下七项蒸馏红线：\n",
        "1. 彻底去隐私与具体事实、留骨架与习惯：严禁残留样例中的具体人名、客户/公司名、部门实例名、产品代号、具体日期数字或单次事件事实，全部替换为简洁通用的中文占位（如 `【文档主题】`、`【负责人】`、`YYYY-MM-DD`）。\n",
        "2. 精准区分「固定复用章节」与「单次实例分组维度」（极其重要！）：\n",
        "   - 对跨文档通用的固定章节标题（如背景、目标、核心结论、风险与建议、后续计划等），原样保留其标题层级与双语风格；\n",
        "   - 对仅属于本次文档的同类实例重复分组标题——无论原文是按人名、按部门、按业务模块、按产品线还是按方案编号分组——严禁照搬多个具体实例，也**严禁输出 `【参会方A】/【参会方B】` 或 `【发言方A】/【发言方B】` 这类固定成对假代号**；必须折叠为 **1 组**语义化通用模式（如 `#### 【按议题或发言人分组】` + 1 条动态示例），并注明有人名/明确角色时按人或角色分，否则按核心议题分组。\n",
        "3. 动态条目与明细表绝不写死固定行数：凡是条目数量随每次实际内容变化的表格或列表，**绝对禁止**照搬样例的多行固定序号（严禁输出 `1/2/3` 连续多行占位）！表格仅写 **1 行**通用示例，列表仅写 **1 条**示例，并在 `system_prompt` 中明确规定：按实际内容动态生成对应条数，不凑数、不限定固定行数。\n",
        "4. 提炼作者的「记录与总结维度」写入 `system_prompt`（反介绍体！）：不要只写脱敏/格式套话，必须从样例总结作者真实的记录范式——例如：以结论/现状/问题-答复闭环而非「某方演示了/介绍了」的旁白报道体来写、未明确事项标注「待确认」、详略颗粒度与行动项要素；同时在 `output_structure` 的占位说明中避免写出 `【概述本次会议分享的…】` 这类诱导写成“介绍文”的措辞，改用「按核心现状、方案结论、关键差异直接记录」等结论导向指引。\n",
        "5. 优雅还原结构且无残缺空列：若原 Word 是整页合并单元格外框表格，**严禁**输出带大量空单元格的 `| | | |` 残缺行，也严禁把几百字的长段正文塞进单个 Markdown 表格单元格；成对元信息可用规整无空列的 2 列/4 列 Markdown 表格或键值列表呈现，主体讨论区用清晰的二级/三级标题分段组织，明细清单保留标准规整 Markdown 表格（仅 1 行动态示例）。\n",
        "6. 日期、时间戳与页眉页脚规范：严禁输出 `HH:MM~HH:MM` 具体时分秒占位或要求 `[mm:ss]` 秒数时间戳，所有日期统一写 `YYYY-MM-DD`；若原文档提供页眉/页脚，将其蒸馏为去具体客户名与日期的通用规范填入 `header_text` / `footer_text`（无则填 null）。\n",
        "7. 仅输出一个合法的 JSON 对象，不要包含 Markdown 代码块围栏或额外说明文字。\n",
        "JSON 字段格式：\n",
        "{\n",
        "  \"name\": \"简短模板名（4~12字）\",\n",
        "  \"category\": \"分类（如：会议 / 研发 / 访谈 / 汇报 / 写作 / 客户）\",\n",
        "  \"description\": \"一句话适用场景说明（15~45字）\",\n",
        "  \"default_style\": \"最匹配的文风 ID 或 null\",\n",
        "  \"header_text\": \"通用页眉文本或 null\",\n",
        "  \"footer_text\": \"通用页脚文本或 null\",\n",
        "  \"system_prompt\": \"角色设定 + 从原文提炼的 3~5 条具体记录与整理习惯（必须包含动态增减条目与分组数量、不含秒数时间戳的要求）\",\n",
        "  \"output_structure\": \"干净规范的纯 Markdown 空模板骨架（无空列垃圾、无具体实例名、动态表格/分组仅 1 组示例）\"\n",
        "}"
    );

    let user = format!(
        "{filename}{chrome}{slot_hint}可选输出文风列表：{styles}\n\n=== 用户上传的历史样例文档 ===\n{sample}\n\n请从内容语义与记录习惯出发，剔除具体事实与单次实例名，按上述七项红线蒸馏出干净可复用的空模板 JSON：",
        filename = filename_line,
        chrome = chrome_hint,
        slot_hint = slot_alignment_hint,
        styles = style_catalog,
        sample = truncated
    );

    let messages = vec![ChatMessage::system(system), ChatMessage::user(user)];
    let raw = llm.chat_messages(&messages, 0.2, 60)?;
    let json_str = extract_json_object_loose(&raw).unwrap_or(raw.as_str());
    let parsed: DistillLlmPayload = serde_json::from_str(json_str).map_err(|e| {
        MoteError::Llm(format!("解析 AI 蒸馏模板 JSON 失败: {}", e))
    })?;

    let valid_style = parsed
        .default_style
        .as_deref()
        .map(str::trim)
        .filter(|id| {
            !id.is_empty()
                && id.to_lowercase() != "null"
                && (available_styles.is_empty() || available_styles.iter().any(|s| s.id == *id))
        })
        .map(ToOwned::to_owned);

    let resolved_header = parsed
        .header_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.to_lowercase() != "null")
        .map(ToOwned::to_owned)
        .or(clean_header);
    let resolved_footer = parsed
        .footer_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.to_lowercase() != "null")
        .map(ToOwned::to_owned)
        .or(clean_footer);

    let fallback = distill_template_heuristic(trimmed, filename_hint);
    let name = if parsed.name.trim().is_empty() {
        fallback.name
    } else {
        parsed.name.trim().to_string()
    };
    let category = if parsed.category.trim().is_empty() {
        fallback.category
    } else {
        parsed.category.trim().to_string()
    };
    let description = if parsed.description.trim().is_empty() {
        fallback.description
    } else {
        parsed.description.trim().to_string()
    };
    let system_prompt = if parsed.system_prompt.trim().is_empty() {
        fallback.system_prompt
    } else {
        parsed.system_prompt.trim().to_string()
    };
    let output_structure = if parsed.output_structure.trim().is_empty() {
        fallback.output_structure
    } else {
        parsed.output_structure.trim().to_string()
    };

    Ok(DistilledTemplateDraft {
        name,
        category,
        description,
        default_style: valid_style,
        header_text: resolved_header,
        footer_text: resolved_footer,
        docx_layout: active_layout,
        system_prompt,
        output_structure,
        used_llm: true,
    })
}

/// 未配置 LLM 时的本地规则骨架提取（识别标题、元信息键名、列表和表格表头，替换掉具体正文内容）
pub fn distill_template_heuristic(
    sample_text: &str,
    filename_hint: Option<&str>,
) -> DistilledTemplateDraft {
    let base_name = filename_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|f| {
            f.rsplit_once('.')
                .map(|(stem, _)| stem)
                .unwrap_or(f)
                .trim()
                .to_string()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "自定义蒸馏模板".to_string());

    let mut sections: Vec<String> = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut current_items: Vec<String> = Vec::new();

    let flush_section = |heading: &mut Option<String>,
                         items: &mut Vec<String>,
                         out: &mut Vec<String>| {
        if let Some(h) = heading.take() {
            if items.is_empty() {
                out.push(format!("{}\n- 填写本章节核心要点", h));
            } else {
                out.push(format!("{}\n{}", h, items.join("\n")));
            }
            items.clear();
        }
    };

    let lines: Vec<&str> = sample_text.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i].trim();
        if line.is_empty() {
            i += 1;
            continue;
        }

        // Markdown 标题
        if line.starts_with("## ") || line.starts_with("### ") || line.starts_with("# ") {
            let level = line.chars().take_while(|&c| c == '#').count();
            let title = line[level..].trim();
            if !title.is_empty() {
                if level == 1 && sections.is_empty() && current_heading.is_none() {
                    // 首行一级标题通常为整篇文档标题，不强塞进章节
                    i += 1;
                    continue;
                }
                flush_section(&mut current_heading, &mut current_items, &mut sections);
                let prefix = if level >= 3 { "###" } else { "##" };
                current_heading = Some(format!("{} {}", prefix, title));
            }
            i += 1;
            continue;
        }

        // 中文数字章节标题（如「一、会议背景」「1. 核心结论」「【行动项】」）
        if is_cn_section_heading(line) {
            flush_section(&mut current_heading, &mut current_items, &mut sections);
            let clean = strip_heading_numbering(line);
            current_heading = Some(format!("## {}", clean));
            i += 1;
            continue;
        }

        // Markdown 表格：只保留表头，表身改用通用占位
        if line.starts_with('|') && line.ends_with('|') && i + 1 < lines.len() {
            let next_line = lines[i + 1].trim();
            if next_line.starts_with('|') && next_line.contains("---") {
                let cols: Vec<&str> = line
                    .trim_matches('|')
                    .split('|')
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .collect();
                if !cols.is_empty() {
                    let header = format!("| {} |", cols.join(" | "));
                    let sep = format!("| {} |", vec!["---"; cols.len()].join(" | "));
                    let placeholder = format!(
                        "| {} |",
                        cols.iter()
                            .map(|c| format!("填写{}", c))
                            .collect::<Vec<_>>()
                            .join(" | ")
                    );
                    if current_heading.is_none() {
                        current_heading = Some("## 关键明细".to_string());
                    }
                    current_items.push(format!("{}\n{}\n{}", header, sep, placeholder));
                }
                // 跳过原表所有数据行
                i += 2;
                while i < lines.len() && lines[i].trim().starts_with('|') {
                    i += 1;
                }
                continue;
            }
        }

        // 键值元信息行（如「- **参与人**：张三」或「会议时间：2026-01-01」）
        if let Some(key) = extract_kv_label(line) {
            if current_heading.is_none() {
                current_heading = Some("## 基本信息".to_string());
            }
            let placeholder = if key.contains("时间") || key.contains("日期") {
                "YYYY-MM-DD（仅填日期）".to_string()
            } else {
                format!("填写{}", key)
            };
            let entry = format!("- **{}**：{}", key, placeholder);
            if !current_items.contains(&entry) && current_items.len() < 8 {
                current_items.push(entry);
            }
            i += 1;
            continue;
        }

        // 复选框待办
        if line.starts_with("- [ ]") || line.starts_with("- [x]") || line.starts_with("- [X]") {
            let entry = "- [ ] **[负责人]** 具体行动项与截止时间".to_string();
            if !current_items.contains(&entry) {
                if current_heading.is_none() {
                    current_heading = Some("## 行动项".to_string());
                }
                current_items.push(entry);
            }
            i += 1;
            continue;
        }

        i += 1;
    }

    flush_section(&mut current_heading, &mut current_items, &mut sections);

    let output_structure = if sections.is_empty() {
        concat!(
            "## 基本信息\n",
            "- **主题**：概括本次文档核心主题\n",
            "- **日期**：YYYY-MM-DD\n",
            "- **参与人**：列出相关人员\n\n",
            "## 核心内容\n",
            "- 分点总结关键信息与结论\n\n",
            "## 后续行动\n",
            "- [ ] **[负责人]** 具体待办事项"
        )
        .to_string()
    } else {
        sections.join("\n\n")
    };

    DistilledTemplateDraft {
        name: base_name.chars().take(20).collect(),
        category: "自定义".to_string(),
        description: "基于上传的历史样例文档提取的结构模板，可按需微调章节与撰写要求。".to_string(),
        default_style: None,
        header_text: None,
        footer_text: None,
        docx_layout: None,
        system_prompt: concat!(
            "你是一位严谨高效的中文文档整理助手。请严格遵循目标模板的章节结构、字段格式与表达习惯输出干净的书面文档。\n",
            "撰写要点：\n",
            "- 提炼核心事实、结论与行动项，去除口水词与冗余寒暄；\n",
            "- 列表与明细表格按实际讨论内容动态增减行数，绝不凑数或写死固定行数；\n",
            "- 如有日期字段仅填写 YYYY-MM-DD，严禁附带 `[mm:ss]` 等录音秒数时间戳。"
        )
        .to_string(),
        output_structure,
        used_llm: false,
    }
}

fn is_cn_section_heading(line: &str) -> bool {
    let chars_count = line.chars().count();
    if chars_count < 3 || chars_count > 28 {
        return false;
    }
    if line.ends_with('。') || line.ends_with('；') || line.ends_with(',') {
        return false;
    }
    if line.starts_with('【') && line.ends_with('】') {
        return true;
    }
    let prefixes = [
        "一、", "二、", "三、", "四、", "五、", "六、", "七、", "八、", "九、", "十、",
        "1.", "2.", "3.", "4.", "5.", "6.", "7.", "8.", "9.",
        "1、", "2、", "3、", "4、", "5、", "6、", "7、", "8、", "9、",
    ];
    prefixes.iter().any(|p| line.starts_with(p))
}

fn strip_heading_numbering(line: &str) -> String {
    let s = line.trim();
    if s.starts_with('【') && s.ends_with('】') {
        return s.trim_matches(&['【', '】'][..]).trim().to_string();
    }
    for sep in ['、', '.'] {
        if let Some((prefix, rest)) = s.split_once(sep) {
            if prefix.chars().count() <= 2 && !rest.trim().is_empty() {
                return rest.trim().to_string();
            }
        }
    }
    s.to_string()
}

fn extract_kv_label(line: &str) -> Option<String> {
    let stripped = line
        .trim_start_matches(&['-', '*', '•', '·', ' '][..])
        .replace("**", "");
    let (k, v) = stripped
        .split_once('：')
        .or_else(|| stripped.split_once(':'))?;
    let key = k.trim();
    let val = v.trim();
    let key_len = key.chars().count();
    if key_len >= 2 && key_len <= 10 && !val.is_empty() && !key.contains(' ') {
        Some(key.to_string())
    } else {
        None
    }
}

fn extract_json_object_loose(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end > start {
        Some(&raw[start..=end])
    } else {
        None
    }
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
                default_style: Some("formal".into()),
                header_text: None,
                footer_text: None,
                docx_template_base64: None,
                docx_layout: None,
                system_prompt: "自定义系统指令，含特殊行\n## 输出结构\n不应破坏解析".into(),
                output_structure: "## 团队结论\n- 要点".into(),
            },
        )
        .unwrap();
        assert!(edited.builtin);
        assert_eq!(edited.default_style.as_deref(), Some("formal"));

        ensure_builtin_templates(dir.path()).unwrap();
        let reloaded = get_template(dir.path(), "meeting-standard").unwrap();
        assert_eq!(reloaded.name, "我的团队标准会议纪要");
        assert_eq!(reloaded.default_style.as_deref(), Some("formal"));
        assert_eq!(reloaded.system_prompt, edited.system_prompt);
        assert_eq!(reloaded.output_structure, "## 团队结论\n- 要点");

        // 恢复默认后还原内置文案（包含会议时间与参与人，且不含秒数时间戳）
        let reset = reset_builtin_template(dir.path(), "meeting-standard").unwrap();
        assert_eq!(reset.name, "标准会议纪要");
        assert!(reset.output_structure.contains("会议时间"));
        assert!(reset.output_structure.contains("参与人"));
        assert!(reset.output_structure.contains("行动项与负责人"));
        assert!(!reset.output_structure.contains("[mm:ss]"));

        // 模拟老版本未修改的出厂内置模板文件，ensure_builtin_templates 应自动平滑升级
        let legacy_path = templates_dir(dir.path()).join("tech-review.md");
        let legacy_content = format!(
            "---\nid: tech-review\nname: 需求与技术评审\ndescription: 旧版\ncategory: 研发\nbuiltin: true\nupdated_at: '{}'\n---\n\n<!-- mote:template:system_prompt -->\n## 系统指令\n旧指令 [mm:ss]\n\n<!-- mote:template:output_structure -->\n## 输出结构\n## 旧结构 [mm:ss]\n",
            LEGACY_BUILTIN_UPDATED_AT
        );
        fs::write(&legacy_path, legacy_content).unwrap();
        ensure_builtin_templates(dir.path()).unwrap();
        let upgraded = get_template(dir.path(), "tech-review").unwrap();
        assert!(upgraded.output_structure.contains("会议时间"));
        assert!(upgraded.output_structure.contains("参与人"));
        assert!(!upgraded.output_structure.contains("[mm:ss]"));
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
                default_style: None,
                header_text: None,
                footer_text: None,
                docx_template_base64: None,
                docx_layout: None,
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
        let msgs = build_summary_messages_with_meta(
            &tpl,
            &dirty_body,
            &format_segments_for_prompt(&segments),
            Some("2026-12-19"),
        );
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "system");
        assert_eq!(msgs[1].role, "user");

        assert!(msgs[0].content.contains("最高权重锚点"));
        assert!(msgs[0].content.contains("严禁原样写入对外文档"));
        assert!(msgs[0].content.contains("同音错字"));
        assert!(msgs[0].content.contains("严禁附带具体秒数时间戳"));
        assert!(msgs[0].content.contains("参与人"));
        assert!(msgs[0].content.contains("[我]"));
        assert!(msgs[0].content.contains("[对方]"));

        assert!(msgs[1].content.contains("文档/会议日期参考：2026-12-19"));
        assert!(msgs[1].content.contains("重点核对布隆过滤器内存占用"));
        assert!(!msgs[1].content.contains("旧的错误纪要"));
        assert!(msgs[1].content.contains("[我] 今天我们先确认 Redis 缓存穿透方案"));
        assert!(msgs[1].content.contains("[对方] 好的，我周三前把接口文档补齐"));
        assert!(!msgs[1].content.contains("[00:15]"));
        assert!(!msgs[1].content.contains("[01:25]"));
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
        for i in 0..380 {
            long_transcript.push_str(&format!(
                "[{:02}:{:02}] [我] 这是第 {} 条长会议测试记录，包含核心决策与排期节点确认信息。\n",
                i / 60,
                i % 60,
                i
            ));
        }
        let stripped_for_count = strip_transcript_timestamps(&long_transcript);
        let expected_chunks =
            split_transcript_chunks(&stripped_for_count, MAP_CHUNK_TARGET_CHARS).len();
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
        for i in 0..920 {
            long_transcript.push_str(&format!(
                "[{:02}:{:02}] [我] 这是第 {} 条超长会议并发 Map-Reduce 测试记录，用于验证分段顺序与并发上限控制。\n",
                i / 60,
                i % 60,
                i
            ));
        }
        let stripped_for_count = strip_transcript_timestamps(&long_transcript);
        let expected_chunks =
            split_transcript_chunks(&stripped_for_count, MAP_CHUNK_TARGET_CHARS).len();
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

    #[test]
    fn distill_template_heuristic_strips_facts_and_preserves_structure() {
        let sample = concat!(
            "# 2026年Q4客户交付同步会\n\n",
            "## 会议概览\n",
            "- **会议主题**：星辰科技二期 ERP 上线排期\n",
            "- **会议时间**：2026-12-18\n",
            "- **参与人**：张总、李工、王经理\n\n",
            "## 行动项明细\n",
            "| 事项 | 负责人 | 截止日期 |\n",
            "| --- | --- | --- |\n",
            "| 完成数据库迁移脚本 | 李工 | 2026-12-22 |\n",
            "| 客户验收签字 | 张总 | 2026-12-25 |\n\n",
            "## 风险跟进\n",
            "- [ ] 李工周三前提交压测报告\n"
        );

        let draft = distill_template_heuristic(sample, Some("客户交付同步会.docx"));
        assert!(!draft.used_llm);
        assert_eq!(draft.name, "客户交付同步会");
        assert!(draft.output_structure.contains("## 会议概览"));
        assert!(draft.output_structure.contains("## 行动项明细"));
        assert!(draft.output_structure.contains("| 事项 | 负责人 | 截止日期 |"));
        assert!(draft.output_structure.contains("| 填写事项 | 填写负责人 | 填写截止日期 |"));
        // 具体业务事实、人名、公司名必须被剔除
        assert!(!draft.output_structure.contains("星辰科技"));
        assert!(!draft.output_structure.contains("张总"));
        assert!(!draft.output_structure.contains("李工"));
        assert!(!draft.output_structure.contains("2026-12-18"));
    }

    #[test]
    fn record_style_protocol_applies_to_all_meeting_templates_and_skips_article_templates() {
        let builtins = builtin_templates();
        let standard = builtins.iter().find(|t| t.id == "meeting-standard").unwrap();
        let article = builtins.iter().find(|t| t.id == "voice-to-article").unwrap();

        let mut custom_distilled = standard.clone();
        custom_distilled.id = "custom-distilled".to_string();
        custom_distilled.name = "客户技术同步纪要".to_string();
        custom_distilled.category = "会议".to_string();
        custom_distilled.builtin = false;

        let mono_transcript = "[语音] 今天主要看对话机器人平台，插件方式和 MCP 方式响应速度差距需要实测。";
        let dual_transcript = "[我] 先测平台直配方案。[对方] 可以，我发你参考文章。";

        // 1. 自定义蒸馏纪要 + 单轨录音：激活全局记录体协议且禁用假代号
        let msgs_custom = build_summary_messages(&custom_distilled, "", mono_transcript);
        assert!(msgs_custom[0].content.contains("严禁「报道/介绍体」旁白"));
        assert!(msgs_custom[0].content.contains("严禁编造 `【参会方 A】`"));
        assert!(msgs_custom[1].content.contains("=== 二、语音逐字稿（单轨录音）==="));

        // 2. 内置标准纪要 + 双轨录音：激活全局记录体协议并保留双轨提示
        let msgs_std = build_summary_messages(standard, "", dual_transcript);
        assert!(msgs_std[0].content.contains("严禁「报道/介绍体」旁白"));
        assert!(msgs_std[0].content.contains("清晰区分双轨说话人"));
        assert!(msgs_std[1].content.contains("双轨语音逐字稿"));

        // 3. 口述成文写作类模板：不误加纪要记录体协议
        let msgs_article = build_summary_messages(article, "", mono_transcript);
        assert!(!msgs_article[0].content.contains("严禁「报道/介绍体」旁白"));
    }

    #[test]
    fn save_template_validates_docx_before_writing_and_reset_cleans_docx_assets() {
        let dir = tempdir().unwrap();

        // 1. 损坏 Base64 必须在写盘 .md 前失败，绝不留下孤立 .md 文件
        let err = save_template(
            dir.path(),
            SaveTemplateInput {
                id: Some("atomic-fail-tpl".into()),
                name: "原子性验证模板".into(),
                description: String::new(),
                category: "会议".into(),
                default_style: None,
                header_text: None,
                footer_text: None,
                docx_template_base64: Some("!!!not-valid-base64!!!".into()),
                docx_layout: None,
                system_prompt: "prompt".into(),
                output_structure: "## 结论".into(),
            },
        )
        .expect_err("invalid base64 must fail before writing .md");
        assert!(err.to_string().contains("解码 Word 样式母版失败"));
        assert!(!templates_dir(dir.path()).join("atomic-fail-tpl.md").exists());

        // 2. 超 28 MiB Base64 必须在解码前被拦截
        let oversized = "A".repeat(28 * 1024 * 1024 + 16);
        let size_err = save_template(
            dir.path(),
            SaveTemplateInput {
                id: Some("oversized-tpl".into()),
                name: "超大母版".into(),
                description: String::new(),
                category: "会议".into(),
                default_style: None,
                header_text: None,
                footer_text: None,
                docx_template_base64: Some(oversized),
                docx_layout: None,
                system_prompt: "prompt".into(),
                output_structure: "## 结论".into(),
            },
        )
        .expect_err("oversized base64 must be rejected");
        assert!(size_err.to_string().contains("体积过大"));
        assert!(!templates_dir(dir.path()).join("oversized-tpl.md").exists());

        // 3. 当更新为无表格 .docx 时，旧关联的 .docx / .layout.json 必须被清理
        let plain_docx = crate::docx::render_markdown_to_docx("纯段落无表格", "这是一段纯文本。");
        let plain_b64 = base64::engine::general_purpose::STANDARD.encode(&plain_docx);
        let tpl_dir = templates_dir(dir.path());
        fs::create_dir_all(&tpl_dir).unwrap();
        let stale_docx = tpl_dir.join("stale-tbl-tpl.docx");
        let stale_layout = tpl_dir.join("stale-tbl-tpl.layout.json");
        fs::write(&stale_docx, b"stale").unwrap();
        fs::write(&stale_layout, b"{}").unwrap();

        let saved = save_template(
            dir.path(),
            SaveTemplateInput {
                id: Some("stale-tbl-tpl".into()),
                name: "无表格更新测试".into(),
                description: String::new(),
                category: "会议".into(),
                default_style: None,
                header_text: None,
                footer_text: None,
                docx_template_base64: Some(plain_b64),
                docx_layout: None,
                system_prompt: "prompt".into(),
                output_structure: "## 结论".into(),
            },
        )
        .unwrap();
        assert!(!saved.has_docx_template);
        assert!(!stale_docx.exists());
        assert!(!stale_layout.exists());

        // 4. reset_builtin_template 必须同步删除关联 .docx 和 .layout.json
        let builtin_docx = tpl_dir.join("meeting-standard.docx");
        let builtin_layout = tpl_dir.join("meeting-standard.layout.json");
        fs::write(&builtin_docx, b"custom-master").unwrap();
        fs::write(&builtin_layout, b"{}").unwrap();
        let reset = reset_builtin_template(dir.path(), "meeting-standard").unwrap();
        assert_eq!(reset.id, "meeting-standard");
        assert!(!builtin_docx.exists());
        assert!(!builtin_layout.exists());
    }

    #[test]
    fn truncate_sample_head_tail_preserves_end_todo_table_and_hierarchical_reduce_compresses() {
        // 1. 超长样例蒸馏保留前 9,000 字 + 省略标记 + 尾 5,000 字（保住文末待办表）
        let head_part = "开篇背景介绍。".repeat(2000); // 14,000 chars
        let tail_marker = "## 后续跟进待办明细表\n| 序号 | 事项 | 负责人 |";
        let full = format!("{}\n{}", head_part, tail_marker);
        let truncated = truncate_sample_head_tail(&full, 9_000, 5_000);
        assert!(truncated.contains("已省略中间"));
        assert!(truncated.contains(tail_marker));
        assert!(truncated.starts_with("开篇背景介绍。"));

        // 2. 层级 Reduce：当 combined_map > MAP_REDUCE_THRESHOLD_CHARS 时先执行中间层汇总再返回
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let req_count = std::sync::Arc::new(AtomicUsize::new(0));
        let req_count_srv = std::sync::Arc::clone(&req_count);

        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                req_count_srv.fetch_add(1, Ordering::SeqCst);
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let mut req = Vec::with_capacity(8192);
                let mut buf = [0u8; 4096];
                let mut expected_total: Option<usize> = None;
                loop {
                    match std::io::Read::read(&mut stream, &mut buf) {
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
                let body = r#"{"choices":[{"message":{"content":"- 层级压缩后要点"}}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
                let _ = std::io::Write::flush(&mut stream);
            }
        });

        let client = LlmClient::new(format!("http://{}", addr), None, "mock-model");
        let tpl = builtin_templates().into_iter().next().unwrap();
        // 构造 4 段超长 Map 结果（每段 6,000 字，总计 24,000 字 > MAP_REDUCE_THRESHOLD_CHARS）
        let partials: Vec<String> = (1..=4)
            .map(|i| format!("### 第 {}/4 段\n{}", i, "会议事实要点".repeat(1000)))
            .collect();
        let mut progress = String::new();
        let reduced = hierarchical_reduce_summaries(&client, &tpl, "", partials, &mut |d| {
            progress.push_str(d);
        })
        .unwrap();
        server.join().unwrap();

        assert!(req_count.load(Ordering::SeqCst) >= 1);
        assert!(progress.contains("第 1 轮层级汇总"));
        assert!(reduced.contains("层级压缩后要点"));
        assert!(reduced.chars().count() <= MAP_REDUCE_THRESHOLD_CHARS);
    }
}
