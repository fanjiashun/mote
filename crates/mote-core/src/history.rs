//! 独立、零阻塞、面向万级笔记库的笔记修改历史时间轴引擎（`.mote/history.db`）。
//!
//! 核心架构特性：
//! 1. **物理隔离 & 懒加载**：独立 SQLite WAL 库，不污染纯 Markdown 文件，不参与 FTS5 与语义向量索引，冷启动 0ms 影响；
//! 2. **三层噪音治理**：
//!    - 初稿孵化期：新建笔记后 5 分钟内连续撰写自动吸收进初始 `create` 记录，不产生一堆碎片修改；
//!    - 5 分钟编辑会话合并：日常 ~400ms 自动保存在 5 分钟静默窗口内原地合并为同一条修订（锁定 `before_body`，持续刷新 `after_body`），若改完又改回原样（净改动 0）自动丢弃；
//!    - 语义里程碑强制独立成条：AI 生成文档、删除手记/AI 文档、历史恢复、外部编辑等关键节点先封口旧会话再独立成条；
//! 3. **主链路零阻塞**：写盘事件通过 `mpsc` 异步单线程后台队列串行压缩落盘（退出时可同步排空）；
//! 4. **面向未来预留**：提前建好 `(note_id, updated_ts)`、`(primary_topic, updated_ts)`、`(updated_ts)` 三组索引，
//!    单篇/瀑布流/全局时间轴查询均已就绪；
//! 5. **体积可控 & 隐私联动**：zlib 压缩正文快照，单篇上限保留 50 条关键修订，彻底删除笔记时同步清理全部历史。

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use chrono::{DateTime, Local};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::error::{MoteError, Result};

/// 连续人工编辑与初稿孵化期的静默合并窗口（秒）：5 分钟
pub const SESSION_MERGE_WINDOW_SECS: i64 = 300;
/// 单篇笔记最多保留的历史修订条数（超出按时间滚动清理）
pub const MAX_REVISIONS_PER_NOTE: usize = 50;
/// 单条历史正文快照解压后的最大字节上限（16 MiB，防恶意/损坏 BLOB 解压炸弹 OOM）
const MAX_HISTORY_BODY_BYTES: usize = 16 * 1024 * 1024;

const HISTORY_DB_FILENAME: &str = "history.db";
const COMPRESSED_MAGIC: &[u8; 4] = b"MZLB";

/// 修订来源类型（用于时间轴标签与会话合并策略）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionSource {
    Create,
    Edit,
    AiGenerate,
    DeleteNotes,
    DeleteGenerated,
    Restore,
    ExternalEdit,
}

impl RevisionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Edit => "edit",
            Self::AiGenerate => "ai_generate",
            Self::DeleteNotes => "delete_notes",
            Self::DeleteGenerated => "delete_generated",
            Self::Restore => "restore",
            Self::ExternalEdit => "external_edit",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "create" => Self::Create,
            "ai_generate" => Self::AiGenerate,
            "delete_notes" => Self::DeleteNotes,
            "delete_generated" => Self::DeleteGenerated,
            "restore" => Self::Restore,
            "external_edit" => Self::ExternalEdit,
            _ => Self::Edit,
        }
    }
}

/// 写入一条历史修订事件的入参
#[derive(Debug, Clone)]
pub struct RecordRevisionInput {
    pub note_id: String,
    pub note_title: String,
    pub primary_topic: String,
    pub source: RevisionSource,
    /// 可选补充说明（例如 AI 生成时所用的模板名）
    pub detail: String,
    pub before_title: String,
    pub after_title: String,
    pub before_body: String,
    pub after_body: String,
    /// 可选自定义时间戳（默认当前本地时间；单测可注入精确时间验证 5 分钟合并窗口）
    pub timestamp: Option<DateTime<Local>>,
}

/// 时间轴列表项（轻量元数据，不加载大正文 BLOB，10 万条记录下 < 0.5ms 返回）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteRevisionSummary {
    pub id: i64,
    pub note_id: String,
    pub note_title: String,
    pub primary_topic: String,
    pub source: RevisionSource,
    pub detail: String,
    pub created_at: String,
    pub updated_at: String,
    pub before_title: String,
    pub after_title: String,
    pub added_chars: usize,
    pub removed_chars: usize,
}

/// 单条历史修订完整详情（按需解压「修改前」与「修改后」正文，用于行内 Diff 与一键恢复）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteRevisionDetail {
    pub summary: NoteRevisionSummary,
    pub before_body: String,
    pub after_body: String,
}

pub fn history_db_path(vault_root: &Path) -> PathBuf {
    vault_root.join(".mote").join(HISTORY_DB_FILENAME)
}

fn open_history_db(vault_root: &Path) -> Result<Connection> {
    let path = history_db_path(vault_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(&path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    init_schema(&conn)?;
    Ok(conn)
}

fn open_history_db_readonly(vault_root: &Path) -> Result<Option<Connection>> {
    let path = history_db_path(vault_root);
    if !path.exists() {
        return Ok(None);
    }
    if fs::metadata(&path).map(|m| m.len() == 0).unwrap_or(false) {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    conn.pragma_update(None, "query_only", "ON")?;
    Ok(Some(conn))
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS note_revisions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            note_id TEXT NOT NULL,
            note_title TEXT NOT NULL,
            primary_topic TEXT NOT NULL DEFAULT '',
            source TEXT NOT NULL,
            detail TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            created_ts INTEGER NOT NULL,
            updated_ts INTEGER NOT NULL,
            before_title TEXT NOT NULL,
            after_title TEXT NOT NULL,
            before_body BLOB NOT NULL,
            after_body BLOB NOT NULL,
            added_chars INTEGER NOT NULL DEFAULT 0,
            removed_chars INTEGER NOT NULL DEFAULT 0,
            is_open_session INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_rev_note_time
            ON note_revisions (note_id, updated_ts DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_rev_time
            ON note_revisions (updated_ts DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_rev_topic_time
            ON note_revisions (primary_topic, updated_ts DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_rev_open_session
            ON note_revisions (note_id) WHERE is_open_session = 1;
        "#,
    )?;
    Ok(())
}

fn compress_text(text: &str) -> Vec<u8> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(text.len() / 2 + 16), Compression::fast());
    if encoder.write_all(text.as_bytes()).is_ok() {
        if let Ok(compressed) = encoder.finish() {
            if compressed.len() + COMPRESSED_MAGIC.len() < text.len() {
                let mut out = Vec::with_capacity(COMPRESSED_MAGIC.len() + compressed.len());
                out.extend_from_slice(COMPRESSED_MAGIC);
                out.extend_from_slice(&compressed);
                return out;
            }
        }
    }
    text.as_bytes().to_vec()
}

fn decompress_text(blob: &[u8]) -> Result<String> {
    if blob.is_empty() {
        return Ok(String::new());
    }
    if blob.len() > COMPRESSED_MAGIC.len() && &blob[..COMPRESSED_MAGIC.len()] == COMPRESSED_MAGIC {
        let mut decoder =
            ZlibDecoder::new(&blob[COMPRESSED_MAGIC.len()..]).take(MAX_HISTORY_BODY_BYTES as u64 + 1);
        let mut out = Vec::new();
        decoder.read_to_end(&mut out).map_err(|e| {
            MoteError::Config(format!("解压历史修订正文失败（数据可能已损坏）: {}", e))
        })?;
        if out.len() > MAX_HISTORY_BODY_BYTES {
            return Err(MoteError::Config(format!(
                "历史修订正文解压体积超过安全上限（{} 字节）",
                MAX_HISTORY_BODY_BYTES
            )));
        }
        return Ok(String::from_utf8_lossy(&out).into_owned());
    }
    if blob.len() > MAX_HISTORY_BODY_BYTES {
        return Err(MoteError::Config(format!(
            "历史修订正文体积超过安全上限（{} 字节）",
            MAX_HISTORY_BODY_BYTES
        )));
    }
    Ok(String::from_utf8_lossy(blob).into_owned())
}

/// 线性复杂度 $O(N)$ 轻量字数增删估算（用于写入时 0.1ms 级统计，绝不在保存热路径跑 $O(NM)$ LCS）
pub fn compute_char_delta(before: &str, after: &str) -> (usize, usize) {
    let norm_before = before.replace("\r\n", "\n");
    let norm_after = after.replace("\r\n", "\n");
    if norm_before == norm_after {
        return (0, 0);
    }

    let mut before_counts: HashMap<&str, usize> = HashMap::new();
    for line in norm_before.lines() {
        *before_counts.entry(line).or_insert(0) += 1;
    }

    let mut added_lines: Vec<&str> = Vec::new();
    for line in norm_after.lines() {
        if let Some(c) = before_counts.get_mut(line) {
            if *c > 0 {
                *c -= 1;
                continue;
            }
        }
        added_lines.push(line);
    }

    let mut removed_lines: Vec<&str> = Vec::new();
    for (line, count) in before_counts {
        for _ in 0..count {
            removed_lines.push(line);
        }
    }

    // 单行微调场景：精细扣除公共前后缀，避免改 1 个字算成整行替换
    if removed_lines.len() == 1 && added_lines.len() == 1 {
        let a: Vec<char> = removed_lines[0].chars().collect();
        let b: Vec<char> = added_lines[0].chars().collect();
        let prefix = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
        let a_rem = a.len().saturating_sub(prefix);
        let b_rem = b.len().saturating_sub(prefix);
        let suffix = a[prefix..]
            .iter()
            .rev()
            .zip(b[prefix..].iter().rev())
            .take(a_rem.min(b_rem))
            .take_while(|(x, y)| x == y)
            .count();
        let removed = a_rem.saturating_sub(suffix);
        let added = b_rem.saturating_sub(suffix);
        return (added, removed);
    }

    let added: usize = added_lines
        .iter()
        .map(|l| l.chars().filter(|c| !c.is_whitespace()).count())
        .sum();
    let removed: usize = removed_lines
        .iter()
        .map(|l| l.chars().filter(|c| !c.is_whitespace()).count())
        .sum();
    (added, removed)
}

struct LatestRevRow {
    id: i64,
    source: RevisionSource,
    updated_ts: i64,
    before_title: String,
    before_body_blob: Vec<u8>,
    is_open_session: bool,
}

/// 同步记录一条修订（在 `BEGIN IMMEDIATE` 事务内原子完成初稿孵化期、5 分钟会话合并、零净改动丢弃、里程碑独立成条与 50 条滚动清理）
pub fn record_revision_with_conn(conn: &mut Connection, input: &RecordRevisionInput) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    record_revision_in_tx(&tx, input)?;
    tx.commit()?;
    Ok(())
}

fn record_revision_in_tx(conn: &Connection, input: &RecordRevisionInput) -> Result<()> {
    let now = input.timestamp.unwrap_or_else(Local::now);
    let now_str = now.to_rfc3339();
    let now_ts = now.timestamp();

    let before_body_norm = input.before_body.replace("\r\n", "\n");
    let after_body_norm = input.after_body.replace("\r\n", "\n");
    let display_title = if !input.after_title.trim().is_empty() {
        input.after_title.trim().to_string()
    } else if !input.note_title.trim().is_empty() {
        input.note_title.trim().to_string()
    } else {
        "无标题笔记".to_string()
    };

    let latest: Option<LatestRevRow> = conn
        .query_row(
            r#"
            SELECT id, source, updated_ts, before_title, before_body, is_open_session
            FROM note_revisions
            WHERE note_id = ?1
            ORDER BY updated_ts DESC, id DESC
            LIMIT 1
            "#,
            params![input.note_id],
            |row| {
                let source_s: String = row.get(1)?;
                let open_flag: i64 = row.get(5)?;
                Ok(LatestRevRow {
                    id: row.get(0)?,
                    source: RevisionSource::from_db_str(&source_s),
                    updated_ts: row.get(2)?,
                    before_title: row.get(3)?,
                    before_body_blob: row.get(4)?,
                    is_open_session: open_flag != 0,
                })
            },
        )
        .optional()?;

    match input.source {
        RevisionSource::Create => {
            // 封口可能残留的旧会话（防御性）
            conn.execute(
                "UPDATE note_revisions SET is_open_session = 0 WHERE note_id = ?1 AND is_open_session = 1",
                params![input.note_id],
            )?;
            let (added, removed) = compute_char_delta("", &after_body_norm);
            let after_blob = compress_text(&after_body_norm);
            conn.execute(
                r#"
                INSERT INTO note_revisions (
                    note_id, note_title, primary_topic, source, detail,
                    created_at, updated_at, created_ts, updated_ts,
                    before_title, after_title, before_body, after_body,
                    added_chars, removed_chars, is_open_session
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 1)
                "#,
                params![
                    input.note_id,
                    display_title,
                    input.primary_topic,
                    RevisionSource::Create.as_str(),
                    input.detail,
                    now_str,
                    now_str,
                    now_ts,
                    now_ts,
                    "",
                    input.after_title,
                    Vec::<u8>::new(),
                    after_blob,
                    added as i64,
                    removed as i64,
                ],
            )?;
            prune_old_revisions(conn, &input.note_id)?;
            Ok(())
        }
        RevisionSource::Edit => {
            if let Some(prev) = latest {
                let within_window = (0..=SESSION_MERGE_WINDOW_SECS)
                    .contains(&now_ts.saturating_sub(prev.updated_ts));
                if prev.is_open_session
                    && within_window
                    && matches!(prev.source, RevisionSource::Create | RevisionSource::Edit)
                {
                    let origin_before_body = decompress_text(&prev.before_body_blob)?;
                    // 若日常编辑会话改完后净变动为 0（改回原样），直接丢弃这条空记录
                    if prev.source == RevisionSource::Edit
                        && prev.before_title == input.after_title
                        && origin_before_body == after_body_norm
                    {
                        conn.execute(
                            "DELETE FROM note_revisions WHERE id = ?1",
                            params![prev.id],
                        )?;
                        return Ok(());
                    }

                    let (added, removed) = compute_char_delta(&origin_before_body, &after_body_norm);
                    let after_blob = compress_text(&after_body_norm);
                    conn.execute(
                        r#"
                        UPDATE note_revisions
                        SET note_title = ?1,
                            primary_topic = ?2,
                            updated_at = ?3,
                            updated_ts = ?4,
                            after_title = ?5,
                            after_body = ?6,
                            added_chars = ?7,
                            removed_chars = ?8
                        WHERE id = ?9
                        "#,
                        params![
                            display_title,
                            input.primary_topic,
                            now_str,
                            now_ts,
                            input.after_title,
                            after_blob,
                            added as i64,
                            removed as i64,
                            prev.id,
                        ],
                    )?;
                    return Ok(());
                }
            }

            // 无可合并会话：若前后完全无变化则不记
            if input.before_title == input.after_title && before_body_norm == after_body_norm {
                return Ok(());
            }

            conn.execute(
                "UPDATE note_revisions SET is_open_session = 0 WHERE note_id = ?1 AND is_open_session = 1",
                params![input.note_id],
            )?;
            let (added, removed) = compute_char_delta(&before_body_norm, &after_body_norm);
            let before_blob = compress_text(&before_body_norm);
            let after_blob = compress_text(&after_body_norm);
            conn.execute(
                r#"
                INSERT INTO note_revisions (
                    note_id, note_title, primary_topic, source, detail,
                    created_at, updated_at, created_ts, updated_ts,
                    before_title, after_title, before_body, after_body,
                    added_chars, removed_chars, is_open_session
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 1)
                "#,
                params![
                    input.note_id,
                    display_title,
                    input.primary_topic,
                    RevisionSource::Edit.as_str(),
                    input.detail,
                    now_str,
                    now_str,
                    now_ts,
                    now_ts,
                    input.before_title,
                    input.after_title,
                    before_blob,
                    after_blob,
                    added as i64,
                    removed as i64,
                ],
            )?;
            prune_old_revisions(conn, &input.note_id)?;
            Ok(())
        }
        milestone => {
            if input.before_title == input.after_title && before_body_norm == after_body_norm {
                return Ok(());
            }
            conn.execute(
                "UPDATE note_revisions SET is_open_session = 0 WHERE note_id = ?1 AND is_open_session = 1",
                params![input.note_id],
            )?;
            let (added, removed) = compute_char_delta(&before_body_norm, &after_body_norm);
            let before_blob = compress_text(&before_body_norm);
            let after_blob = compress_text(&after_body_norm);
            conn.execute(
                r#"
                INSERT INTO note_revisions (
                    note_id, note_title, primary_topic, source, detail,
                    created_at, updated_at, created_ts, updated_ts,
                    before_title, after_title, before_body, after_body,
                    added_chars, removed_chars, is_open_session
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0)
                "#,
                params![
                    input.note_id,
                    display_title,
                    input.primary_topic,
                    milestone.as_str(),
                    input.detail,
                    now_str,
                    now_str,
                    now_ts,
                    now_ts,
                    input.before_title,
                    input.after_title,
                    before_blob,
                    after_blob,
                    added as i64,
                    removed as i64,
                ],
            )?;
            prune_old_revisions(conn, &input.note_id)?;
            Ok(())
        }
    }
}

fn prune_old_revisions(conn: &Connection, note_id: &str) -> Result<()> {
    conn.execute(
        r#"
        DELETE FROM note_revisions
        WHERE id IN (
            SELECT id FROM note_revisions
            WHERE note_id = ?1
            ORDER BY updated_ts DESC, id DESC
            LIMIT -1 OFFSET ?2
        )
        "#,
        params![note_id, MAX_REVISIONS_PER_NOTE as i64],
    )?;
    Ok(())
}

/// 同步封口某篇笔记当前活跃的编辑/起草会话（用户关闭全屏编辑或切换笔记时调用）
pub fn close_note_session_with_conn(conn: &Connection, note_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE note_revisions SET is_open_session = 0 WHERE note_id = ?1 AND is_open_session = 1",
        params![note_id],
    )?;
    Ok(())
}

/// 同步彻底清理某篇笔记的全部历史记录（回收站 Purge 时联动调用，不留隐私残渣）
pub fn purge_note_history_with_conn(conn: &Connection, note_id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM note_revisions WHERE note_id = ?1",
        params![note_id],
    )?;
    Ok(())
}

/// 列出单篇笔记的修改记录时间轴（仅读元数据列，不加载正文 BLOB）
pub fn list_note_revisions(
    vault_root: &Path,
    note_id: &str,
    limit: Option<usize>,
) -> Result<Vec<NoteRevisionSummary>> {
    let Some(conn) = open_history_db_readonly(vault_root)? else {
        return Ok(Vec::new());
    };
    let cap = limit.unwrap_or(MAX_REVISIONS_PER_NOTE).clamp(1, 200) as i64;
    let mut stmt = conn.prepare(
        r#"
        SELECT id, note_id, note_title, primary_topic, source, detail,
               created_at, updated_at, before_title, after_title,
               added_chars, removed_chars
        FROM note_revisions
        WHERE note_id = ?1
        ORDER BY updated_ts DESC, id DESC
        LIMIT ?2
        "#,
    )?;
    let rows = stmt
        .query_map(params![note_id, cap], map_summary_row)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// 预留 API：列出全局或指定瀑布流的最近修改时间轴（供后续瀑布流/全局时间轴视图直接复用）
pub fn list_recent_revisions(
    vault_root: &Path,
    topic_filter: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<NoteRevisionSummary>> {
    let Some(conn) = open_history_db_readonly(vault_root)? else {
        return Ok(Vec::new());
    };
    let cap = limit.unwrap_or(100).clamp(1, 500) as i64;
    if let Some(topic) = topic_filter.map(str::trim).filter(|t| !t.is_empty()) {
        let mut stmt = conn.prepare(
            r#"
            SELECT id, note_id, note_title, primary_topic, source, detail,
                   created_at, updated_at, before_title, after_title,
                   added_chars, removed_chars
            FROM note_revisions
            WHERE primary_topic = ?1
            ORDER BY updated_ts DESC, id DESC
            LIMIT ?2
            "#,
        )?;
        let rows = stmt
            .query_map(params![topic, cap], map_summary_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    } else {
        let mut stmt = conn.prepare(
            r#"
            SELECT id, note_id, note_title, primary_topic, source, detail,
                   created_at, updated_at, before_title, after_title,
                   added_chars, removed_chars
            FROM note_revisions
            ORDER BY updated_ts DESC, id DESC
            LIMIT ?1
            "#,
        )?;
        let rows = stmt
            .query_map(params![cap], map_summary_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

/// 按主键读取单条修订的完整修改前后正文快照（用于行内精确 Diff 与一键恢复）
pub fn get_revision_detail(
    vault_root: &Path,
    revision_id: i64,
) -> Result<Option<NoteRevisionDetail>> {
    let Some(conn) = open_history_db_readonly(vault_root)? else {
        return Ok(None);
    };
    let row = conn
        .query_row(
            r#"
            SELECT id, note_id, note_title, primary_topic, source, detail,
                   created_at, updated_at, before_title, after_title,
                   added_chars, removed_chars, before_body, after_body
            FROM note_revisions
            WHERE id = ?1
            "#,
            params![revision_id],
            |r| {
                let summary = map_summary_row(r)?;
                let before_blob: Vec<u8> = r.get(12)?;
                let after_blob: Vec<u8> = r.get(13)?;
                Ok((summary, before_blob, after_blob))
            },
        )
        .optional()?;
    match row {
        Some((summary, before_blob, after_blob)) => Ok(Some(NoteRevisionDetail {
            summary,
            before_body: decompress_text(&before_blob)?,
            after_body: decompress_text(&after_blob)?,
        })),
        None => Ok(None),
    }
}

fn map_summary_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<NoteRevisionSummary> {
    let source_s: String = r.get(4)?;
    let added: i64 = r.get(10)?;
    let removed: i64 = r.get(11)?;
    Ok(NoteRevisionSummary {
        id: r.get(0)?,
        note_id: r.get(1)?,
        note_title: r.get(2)?,
        primary_topic: r.get(3)?,
        source: RevisionSource::from_db_str(&source_s),
        detail: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        before_title: r.get(8)?,
        after_title: r.get(9)?,
        added_chars: added.max(0) as usize,
        removed_chars: removed.max(0) as usize,
    })
}

enum HistoryCmd {
    Record {
        vault_root: PathBuf,
        input: RecordRevisionInput,
    },
    CloseSession {
        vault_root: PathBuf,
        note_id: String,
    },
    PurgeNote {
        vault_root: PathBuf,
        note_id: String,
    },
    Flush(mpsc::Sender<()>),
    Shutdown,
}

/// 异步单线程后台历史记录器：
/// - 所有写操作非阻塞入队（`< 0.05ms`），绝不卡住主保存链路；
/// - 内部按 Vault 路径懒加载并复用 SQLite 连接（冷启动 0ms 影响）；
/// - 应用退出时可调用 `flush()` / `shutdown()` 排空未落盘事件。
#[derive(Clone)]
pub struct HistoryRecorder {
    tx: Sender<HistoryCmd>,
    worker: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Default for HistoryRecorder {
    fn default() -> Self {
        Self::new()
    }
}

fn ensure_history_conn<'a>(
    vault: &Path,
    cur_vault: &mut Option<PathBuf>,
    c_opt: &'a mut Option<Connection>,
) -> Option<&'a mut Connection> {
    if cur_vault.as_deref() != Some(vault) || c_opt.is_none() {
        *c_opt = open_history_db(vault).ok();
        *cur_vault = Some(vault.to_path_buf());
    }
    c_opt.as_mut()
}

fn cmd_vault_path(cmd: &HistoryCmd) -> Option<&Path> {
    match cmd {
        HistoryCmd::Record { vault_root, .. }
        | HistoryCmd::CloseSession { vault_root, .. }
        | HistoryCmd::PurgeNote { vault_root, .. } => Some(vault_root.as_path()),
        HistoryCmd::Flush(_) | HistoryCmd::Shutdown => None,
    }
}

fn apply_history_write_in_tx(conn: &Connection, cmd: HistoryCmd) {
    match cmd {
        HistoryCmd::Record { input, .. } => {
            if let Err(err) = record_revision_in_tx(conn, &input) {
                eprintln!("[mote-history] 写入修订失败: {}", err);
            }
        }
        HistoryCmd::CloseSession { note_id, .. } => {
            let _ = close_note_session_with_conn(conn, &note_id);
        }
        HistoryCmd::PurgeNote { note_id, .. } => {
            let _ = purge_note_history_with_conn(conn, &note_id);
        }
        HistoryCmd::Flush(_) | HistoryCmd::Shutdown => {}
    }
}

impl HistoryRecorder {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<HistoryCmd>();
        let handle = thread::Builder::new()
            .name("mote-history-writer".to_string())
            .spawn(move || {
                const MAX_BATCH_CMDS: usize = 64;
                let mut current_vault: Option<PathBuf> = None;
                let mut conn_opt: Option<Connection> = None;
                let mut batch: Vec<HistoryCmd> = Vec::with_capacity(MAX_BATCH_CMDS);

                while let Ok(first_cmd) = rx.recv() {
                    batch.clear();
                    let stop_collect = matches!(first_cmd, HistoryCmd::Flush(_) | HistoryCmd::Shutdown);
                    batch.push(first_cmd);
                    if !stop_collect {
                        while batch.len() < MAX_BATCH_CMDS {
                            match rx.try_recv() {
                                Ok(next_cmd) => {
                                    let is_ctrl =
                                        matches!(next_cmd, HistoryCmd::Flush(_) | HistoryCmd::Shutdown);
                                    batch.push(next_cmd);
                                    if is_ctrl {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }

                    let mut should_shutdown = false;
                    let mut idx = 0usize;
                    let drained: Vec<HistoryCmd> = batch.drain(..).collect();
                    let mut iter = drained.into_iter().peekable();
                    while let Some(cmd) = iter.next() {
                        idx += 1;
                        let _ = idx;
                        match cmd {
                            HistoryCmd::Flush(ack) => {
                                let _ = ack.send(());
                            }
                            HistoryCmd::Shutdown => {
                                should_shutdown = true;
                                break;
                            }
                            write_cmd => {
                                let vault_root = cmd_vault_path(&write_cmd)
                                    .expect("write cmd has vault_root")
                                    .to_path_buf();
                                // 若仅包含 CloseSession/PurgeNote 且历史库尚不存在，无需懒创建空库
                                let mut group = vec![write_cmd];
                                while let Some(next_ref) = iter.peek() {
                                    if cmd_vault_path(next_ref) == Some(vault_root.as_path()) {
                                        if let Some(next_write) = iter.next() {
                                            group.push(next_write);
                                        }
                                    } else {
                                        break;
                                    }
                                }
                                let needs_db_create = group
                                    .iter()
                                    .any(|c| matches!(c, HistoryCmd::Record { .. }));
                                if !needs_db_create && !history_db_path(&vault_root).exists() {
                                    continue;
                                }
                                if let Some(conn) = ensure_history_conn(
                                    &vault_root,
                                    &mut current_vault,
                                    &mut conn_opt,
                                ) {
                                    match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
                                        Ok(tx) => {
                                            for item in group {
                                                apply_history_write_in_tx(&tx, item);
                                            }
                                            if let Err(err) = tx.commit() {
                                                eprintln!("[mote-history] 提交批次事务失败: {}", err);
                                            }
                                        }
                                        Err(err) => {
                                            eprintln!("[mote-history] 开启事务失败: {}", err);
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if should_shutdown {
                        break;
                    }
                }
            })
            .expect("spawn mote-history-writer thread");

        Self {
            tx,
            worker: Arc::new(Mutex::new(Some(handle))),
        }
    }

    pub fn record(&self, vault_root: PathBuf, input: RecordRevisionInput) {
        let _ = self.tx.send(HistoryCmd::Record { vault_root, input });
    }

    pub fn close_session(&self, vault_root: PathBuf, note_id: String) {
        let _ = self.tx.send(HistoryCmd::CloseSession { vault_root, note_id });
    }

    pub fn purge_note(&self, vault_root: PathBuf, note_id: String) {
        let _ = self.tx.send(HistoryCmd::PurgeNote { vault_root, note_id });
    }

    /// 阻塞等待当前队列中已入队的修订全部落盘（供查看历史前或退出应用时确保零丢数）
    pub fn flush(&self) {
        let (ack_tx, ack_rx) = mpsc::channel();
        if self.tx.send(HistoryCmd::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }

    pub fn shutdown(&self) {
        self.flush();
        let _ = self.tx.send(HistoryCmd::Shutdown);
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use tempfile::tempdir;

    #[test]
    fn creation_grace_window_and_five_minute_session_coalescing() {
        let dir = tempdir().unwrap();
        let mut conn = open_history_db(dir.path()).unwrap();
        let t0 = Local::now();

        // 1. 新建笔记（进入初稿孵化期）
        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "n1".into(),
                note_title: "需求草稿".into(),
                primary_topic: "研发".into(),
                source: RevisionSource::Create,
                detail: String::new(),
                before_title: String::new(),
                after_title: "需求草稿".into(),
                before_body: String::new(),
                after_body: "第一段".into(),
                timestamp: Some(t0),
            },
        )
        .unwrap();

        // 2. 创建后 2 分钟内反复自动保存 -> 全部吸收进初始 create 记录，不产生碎片修改
        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "n1".into(),
                note_title: "需求草稿".into(),
                primary_topic: "研发".into(),
                source: RevisionSource::Edit,
                detail: String::new(),
                before_title: "需求草稿".into(),
                after_title: "需求草稿".into(),
                before_body: "第一段".into(),
                after_body: "第一段\n第二段完整初稿".into(),
                timestamp: Some(t0 + Duration::seconds(120)),
            },
        )
        .unwrap();

        let list1 = list_note_revisions(dir.path(), "n1", None).unwrap();
        assert_eq!(list1.len(), 1);
        assert_eq!(list1[0].source, RevisionSource::Create);
        let d1 = get_revision_detail(dir.path(), list1[0].id).unwrap().unwrap();
        assert_eq!(d1.before_body, "");
        assert_eq!(d1.after_body, "第一段\n第二段完整初稿");

        // 3. 超过 5 分钟（+6 分钟后）回来修改 -> 开启第 1 条正式 edit 会话
        let t2 = t0 + Duration::seconds(120 + 360);
        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "n1".into(),
                note_title: "需求草稿".into(),
                primary_topic: "研发".into(),
                source: RevisionSource::Edit,
                detail: String::new(),
                before_title: "需求草稿".into(),
                after_title: "需求草稿".into(),
                before_body: "第一段\n第二段完整初稿".into(),
                after_body: "第一段\n第二段完整初稿\n新增结论".into(),
                timestamp: Some(t2),
            },
        )
        .unwrap();

        // 4. 1 分钟后继续改 -> 原地合并，锁定 before_body 不变
        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "n1".into(),
                note_title: "需求草稿".into(),
                primary_topic: "研发".into(),
                source: RevisionSource::Edit,
                detail: String::new(),
                before_title: "需求草稿".into(),
                after_title: "需求草稿".into(),
                before_body: "第一段\n第二段完整初稿\n新增结论".into(),
                after_body: "第一段\n第二段完整初稿\n新增结论与排期".into(),
                timestamp: Some(t2 + Duration::seconds(60)),
            },
        )
        .unwrap();

        let list2 = list_note_revisions(dir.path(), "n1", None).unwrap();
        assert_eq!(list2.len(), 2);
        assert_eq!(list2[0].source, RevisionSource::Edit);
        let d2 = get_revision_detail(dir.path(), list2[0].id).unwrap().unwrap();
        assert_eq!(d2.before_body, "第一段\n第二段完整初稿");
        assert_eq!(d2.after_body, "第一段\n第二段完整初稿\n新增结论与排期");

        // 5. 若同一会话内改回原样（净改动 = 0），自动丢弃该空记录
        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "n1".into(),
                note_title: "需求草稿".into(),
                primary_topic: "研发".into(),
                source: RevisionSource::Edit,
                detail: String::new(),
                before_title: "需求草稿".into(),
                after_title: "需求草稿".into(),
                before_body: "第一段\n第二段完整初稿\n新增结论与排期".into(),
                after_body: "第一段\n第二段完整初稿".into(),
                timestamp: Some(t2 + Duration::seconds(90)),
            },
        )
        .unwrap();
        let list3 = list_note_revisions(dir.path(), "n1", None).unwrap();
        assert_eq!(list3.len(), 1);
    }

    #[test]
    fn semantic_milestones_never_merge_and_purge_cleans_all() {
        let dir = tempdir().unwrap();
        let mut conn = open_history_db(dir.path()).unwrap();
        let t0 = Local::now();

        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "n2".into(),
                note_title: "客户同步".into(),
                primary_topic: "会议纪要".into(),
                source: RevisionSource::Create,
                detail: String::new(),
                before_title: String::new(),
                after_title: "客户同步".into(),
                before_body: String::new(),
                after_body: "手记要点".into(),
                timestamp: Some(t0),
            },
        )
        .unwrap();

        // 10 秒后立即 AI 生成文档 -> 强制独立成条
        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "n2".into(),
                note_title: "客户同步".into(),
                primary_topic: "会议纪要".into(),
                source: RevisionSource::AiGenerate,
                detail: "标准会议纪要".into(),
                before_title: "客户同步".into(),
                after_title: "客户同步".into(),
                before_body: "手记要点".into(),
                after_body: "<!-- mote:summary:start -->\n## 纪要\n<!-- mote:summary:end -->\n\n手记要点".into(),
                timestamp: Some(t0 + Duration::seconds(10)),
            },
        )
        .unwrap();

        // 再过 5 秒删除手记 -> 独立成条，方便随时救回
        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "n2".into(),
                note_title: "客户同步".into(),
                primary_topic: "会议纪要".into(),
                source: RevisionSource::DeleteNotes,
                detail: String::new(),
                before_title: "客户同步".into(),
                after_title: "客户同步".into(),
                before_body: "<!-- mote:summary:start -->\n## 纪要\n<!-- mote:summary:end -->\n\n手记要点".into(),
                after_body: "<!-- mote:summary:start -->\n## 纪要\n<!-- mote:summary:end -->\n".into(),
                timestamp: Some(t0 + Duration::seconds(15)),
            },
        )
        .unwrap();

        let items = list_note_revisions(dir.path(), "n2", None).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].source, RevisionSource::DeleteNotes);
        assert_eq!(items[1].source, RevisionSource::AiGenerate);
        assert_eq!(items[1].detail, "标准会议纪要");
        assert_eq!(items[2].source, RevisionSource::Create);

        // 预留的瀑布流时间轴与全局时间轴均可正常命中
        let by_topic = list_recent_revisions(dir.path(), Some("会议纪要"), None).unwrap();
        assert_eq!(by_topic.len(), 3);
        let global = list_recent_revisions(dir.path(), None, None).unwrap();
        assert_eq!(global.len(), 3);

        // 回收站彻底删除时清空全部历史
        purge_note_history_with_conn(&conn, "n2").unwrap();
        assert!(list_note_revisions(dir.path(), "n2", None).unwrap().is_empty());
    }

    #[test]
    fn async_recorder_flushes_reliably() {
        let dir = tempdir().unwrap();
        let recorder = HistoryRecorder::new();
        recorder.record(
            dir.path().to_path_buf(),
            RecordRevisionInput {
                note_id: "async-1".into(),
                note_title: "异步测试".into(),
                primary_topic: "随手记".into(),
                source: RevisionSource::Create,
                detail: String::new(),
                before_title: String::new(),
                after_title: "异步测试".into(),
                before_body: String::new(),
                after_body: "这是一段较长的中文内容用于测试 zlib 压缩往返与异步队列排空。".repeat(20),
                timestamp: None,
            },
        );
        recorder.flush();
        let list = list_note_revisions(dir.path(), "async-1", None).unwrap();
        assert_eq!(list.len(), 1);
        let detail = get_revision_detail(dir.path(), list[0].id).unwrap().unwrap();
        assert_eq!(
            detail.after_body,
            "这是一段较长的中文内容用于测试 zlib 压缩往返与异步队列排空。".repeat(20)
        );
        recorder.shutdown();
    }

    #[test]
    fn decompress_text_rejects_zlib_bomb_over_limit() {
        // 构造一个压缩率极高、解压后 > 16 MiB 的合法 zlib 流，验证不会 OOM 且返回安全错误
        let oversized = vec![b'A'; MAX_HISTORY_BODY_BYTES + 1024];
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&oversized).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut blob = Vec::with_capacity(COMPRESSED_MAGIC.len() + compressed.len());
        blob.extend_from_slice(COMPRESSED_MAGIC);
        blob.extend_from_slice(&compressed);

        let err = decompress_text(&blob).expect_err("oversized zlib payload must fail");
        assert!(err.to_string().contains("安全上限"));
    }

    #[test]
    fn clock_rollback_does_not_falsely_merge_edit_session() {
        let dir = tempdir().unwrap();
        let mut conn = open_history_db(dir.path()).unwrap();
        let t0 = Local::now();

        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "clock-rollback".into(),
                note_title: "时钟回拨测试".into(),
                primary_topic: "研发".into(),
                source: RevisionSource::Create,
                detail: String::new(),
                before_title: String::new(),
                after_title: "时钟回拨测试".into(),
                before_body: String::new(),
                after_body: "初始版本".into(),
                timestamp: Some(t0),
            },
        )
        .unwrap();

        // 模拟系统时钟回拨 60 秒：now_ts < prev.updated_ts，绝不能合并进旧会话
        record_revision_with_conn(
            &mut conn,
            &RecordRevisionInput {
                note_id: "clock-rollback".into(),
                note_title: "时钟回拨测试".into(),
                primary_topic: "研发".into(),
                source: RevisionSource::Edit,
                detail: String::new(),
                before_title: "时钟回拨测试".into(),
                after_title: "时钟回拨测试".into(),
                before_body: "初始版本".into(),
                after_body: "回拨后的新版本".into(),
                timestamp: Some(t0 - Duration::seconds(60)),
            },
        )
        .unwrap();

        let list = list_note_revisions(dir.path(), "clock-rollback", None).unwrap();
        assert_eq!(list.len(), 2, "clock rollback must start a separate revision");
    }

    #[test]
    fn prune_old_revisions_and_readonly_query_and_partial_index() {
        let dir = tempdir().unwrap();
        let mut conn = open_history_db(dir.path()).unwrap();
        let t0 = Local::now();

        // 连续写入 55 条独立里程碑，验证滚动裁剪精准保留最新 50 条
        for i in 0..55 {
            record_revision_with_conn(
                &mut conn,
                &RecordRevisionInput {
                    note_id: "prune-note".into(),
                    note_title: format!("版本 {}", i),
                    primary_topic: "研发".into(),
                    source: RevisionSource::AiGenerate,
                    detail: format!("gen-{}", i),
                    before_title: String::new(),
                    after_title: format!("版本 {}", i),
                    before_body: String::new(),
                    after_body: format!("正文内容 {}", i),
                    timestamp: Some(t0 + Duration::seconds(i as i64 * 10)),
                },
            )
            .unwrap();
        }

        // 只读连接查询不得报错，且精准返回 50 条（最新为 gen-54，最旧为 gen-5）
        let list = list_note_revisions(dir.path(), "prune-note", Some(100)).unwrap();
        assert_eq!(list.len(), MAX_REVISIONS_PER_NOTE);
        assert_eq!(list[0].detail, "gen-54");
        assert_eq!(list.last().unwrap().detail, "gen-5");

        // 验证部分索引 idx_rev_open_session 已创建，且只读连接拒绝写入
        let idx_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_rev_open_session'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx_exists, 1);

        let ro_conn = open_history_db_readonly(dir.path()).unwrap().unwrap();
        assert!(
            ro_conn
                .execute("DELETE FROM note_revisions WHERE note_id = 'prune-note'", [])
                .is_err(),
            "readonly connection must reject writes"
        );
    }
}
