use std::io::{self, BufRead, Write};

use anyhow::Result;
use chrono::{Duration, Local};
use mote_core::{
    list_templates, CreateNoteInput, GlobalConfig, ListNotesFilter, NoteKind, OrganizeNoteInput,
    SearchMode, SearchQuery, TopicSource, Vault,
};
use serde::Serialize;
use serde_json::{json, Value};

const SERVER_NAME: &str = "mote";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_JSONRPC_LINE_BYTES: usize = 16 * 1024 * 1024; // 16 MiB 单行硬上限，防 OOM

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i32,
    message: String,
}

enum ReadLineStatus {
    Eof,
    Line,
    TooLarge,
}

/// 有界逐行读取（按字节，遇超长行排空至下一个 `\n` 以保持流同步，防单行 OOM 与非 UTF-8 崩溃）
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<ReadLineStatus> {
    buf.clear();
    let mut exceeded = false;
    let mut any_bytes = false;

    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            if !any_bytes {
                return Ok(ReadLineStatus::Eof);
            }
            return Ok(if exceeded {
                ReadLineStatus::TooLarge
            } else {
                ReadLineStatus::Line
            });
        }

        any_bytes = true;
        if let Some(nl_pos) = avail.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if !exceeded {
                if buf.len().saturating_add(take) > max_bytes {
                    exceeded = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(&avail[..take]);
                }
            }
            reader.consume(take);
            return Ok(if exceeded {
                ReadLineStatus::TooLarge
            } else {
                ReadLineStatus::Line
            });
        } else {
            let chunk_len = avail.len();
            if !exceeded {
                if buf.len().saturating_add(chunk_len) > max_bytes {
                    exceeded = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(avail);
                }
            }
            reader.consume(chunk_len);
        }
    }
}

pub fn serve_stdio(vault: &Vault) -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    serve_stream(vault, &mut reader, &mut writer)
}

pub fn serve_stream<R: BufRead, W: Write>(
    vault: &Vault,
    reader: &mut R,
    writer: &mut W,
) -> Result<()> {
    serve_stream_with_limit(vault, reader, writer, MAX_JSONRPC_LINE_BYTES)
}

fn serve_stream_with_limit<R: BufRead, W: Write>(
    vault: &Vault,
    reader: &mut R,
    writer: &mut W,
    max_line_bytes: usize,
) -> Result<()> {
    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    loop {
        match read_bounded_line(reader, &mut raw_buf, max_line_bytes)? {
            ReadLineStatus::Eof => break,
            ReadLineStatus::TooLarge => {
                let resp = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: Value::Null,
                    result: None,
                    error: Some(JsonRpcError {
                        code: -32600,
                        message: format!(
                            "Invalid Request: line exceeds maximum allowed size ({} bytes)",
                            max_line_bytes
                        ),
                    }),
                };
                write_response(writer, &resp)?;
                continue;
            }
            ReadLineStatus::Line => {}
        }

        let line = match std::str::from_utf8(&raw_buf) {
            Ok(s) => s,
            Err(e) => {
                let resp = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: Value::Null,
                    result: None,
                    error: Some(JsonRpcError {
                        code: -32700,
                        message: format!("Parse error: invalid UTF-8 input ({})", e),
                    }),
                };
                write_response(writer, &resp)?;
                continue;
            }
        };

        let trimmed = line.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            continue;
        }

        let raw_val: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let resp = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: Value::Null,
                    result: None,
                    error: Some(JsonRpcError {
                        code: -32700,
                        message: format!("Parse error: {}", e),
                    }),
                };
                write_response(writer, &resp)?;
                continue;
            }
        };

        let Some(obj) = raw_val.as_object() else {
            let resp = JsonRpcResponse {
                jsonrpc: "2.0",
                id: Value::Null,
                result: None,
                error: Some(JsonRpcError {
                    code: -32600,
                    message: "Invalid Request: expected JSON object".to_string(),
                }),
            };
            write_response(writer, &resp)?;
            continue;
        };

        // 严格区分缺失 `id`（Notification，不回包）与显式 `"id": null`（必须回包）
        let has_id = obj.contains_key("id");
        let req_id = obj.get("id").cloned().unwrap_or(Value::Null);

        if obj.get("jsonrpc").and_then(|v| v.as_str()) != Some("2.0") {
            let resp = JsonRpcResponse {
                jsonrpc: "2.0",
                id: req_id,
                result: None,
                error: Some(JsonRpcError {
                    code: -32600,
                    message: "Invalid Request: jsonrpc must be \"2.0\"".to_string(),
                }),
            };
            write_response(writer, &resp)?;
            continue;
        }

        let Some(method) = obj.get("method").and_then(|v| v.as_str()).filter(|m| !m.is_empty())
        else {
            let resp = JsonRpcResponse {
                jsonrpc: "2.0",
                id: req_id,
                result: None,
                error: Some(JsonRpcError {
                    code: -32600,
                    message: "Invalid Request: missing or invalid method".to_string(),
                }),
            };
            write_response(writer, &resp)?;
            continue;
        };

        if !has_id {
            // Notifications (without id field) must not receive a JSON-RPC response
            continue;
        }

        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

        let resp = match handle_request(vault, method, &params) {
            Ok(result) => JsonRpcResponse {
                jsonrpc: "2.0",
                id: req_id,
                result: Some(result),
                error: None,
            },
            Err((code, message)) => JsonRpcResponse {
                jsonrpc: "2.0",
                id: req_id,
                result: None,
                error: Some(JsonRpcError { code, message }),
            },
        };
        write_response(writer, &resp)?;
    }
    Ok(())
}

fn write_response<W: Write>(writer: &mut W, resp: &JsonRpcResponse) -> Result<()> {
    let encoded = serde_json::to_string(resp)?;
    writeln!(writer, "{}", encoded)?;
    writer.flush()?;
    Ok(())
}

fn handle_request(vault: &Vault, method: &str, params: &Value) -> std::result::Result<Value, (i32, String)> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {
                "tools": {},
                "resources": {}
            },
            "serverInfo": {
                "name": SERVER_NAME,
                "version": SERVER_VERSION
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => handle_tool_call(vault, params),
        "resources/list" => Ok(json!({
            "resources": [
                {
                    "uri": "mote://taxonomy",
                    "name": "Taxonomy Overview",
                    "description": "当前活跃主题、历史归档主题与高频标签总览",
                    "mimeType": "application/json"
                },
                {
                    "uri": "mote://recent",
                    "name": "Recent Notes",
                    "description": "最近更新的 20 条笔记摘要列表",
                    "mimeType": "application/json"
                },
                {
                    "uri": "mote://uncategorized",
                    "name": "Uncategorized Notes",
                    "description": "尚未分配主题的笔记队列",
                    "mimeType": "application/json"
                }
            ]
        })),
        "resources/templates/list" => Ok(json!({
            "resourceTemplates": [
                {
                    "uriTemplate": "mote://item/{id}",
                    "name": "Note Detail",
                    "description": "按 ID 读取单篇笔记的完整元数据与 Markdown 正文",
                    "mimeType": "application/json"
                }
            ]
        })),
        "resources/read" => handle_resource_read(vault, params),
        _ => Err((-32601, format!("Method not found: {}", method))),
    }
}

fn tool_definitions() -> Value {
    // 注意安全红线：故意不暴露 purge_note（硬删除）工具，AI 仅能软删除至回收站
    json!([
        {
            "name": "create_note",
            "description": "零摩擦新建笔记，无需目录和强制标题，自动提取特征与初始单流归类。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "content": { "type": "string", "description": "Markdown 正文内容" },
                    "title": { "type": "string", "description": "可选标题；省略时自动提取" },
                    "topic": { "type": "string", "description": "可选主瀑布流（单流极简原则：每篇笔记最多归属 1 个主瀑布流，优先复用现有流）" },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "可选关键词标签列表（多维线索由 tags 承接）" },
                    "summary": { "type": "string", "description": "可选一句话摘要" }
                },
                "required": ["content"]
            }
        },
        {
            "name": "get_note",
            "description": "按 ID 获取单篇笔记的完整元数据、当前版本号与 Markdown 正文。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "update_note_content",
            "description": "修改笔记正文，必须提供 expected_version 进行乐观锁防覆盖校验。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "content": { "type": "string" },
                    "title": { "type": "string" },
                    "expected_version": { "type": "integer", "minimum": 1 }
                },
                "required": ["id", "content", "expected_version"]
            }
        },
        {
            "name": "append_to_note",
            "description": "安全地在笔记末尾追加一段新内容，不覆盖原有正文。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "text": { "type": "string" }
                },
                "required": ["id", "text"]
            }
        },
        {
            "name": "organize_note",
            "description": "仅更新笔记元数据区（单个主瀑布流、标签、摘要、自动标题），严禁触碰正文且自动尊重用户 topics_locked 锁定；MCP 写入来源记为 ai。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "topic": { "type": "string", "description": "可选主瀑布流（单流极简：最多 1 个；传空串清空）" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "summary": { "type": "string" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "search_notes",
            "description": "混合搜索笔记（FTS5 中文全文 + 向量语义 + 单瀑布流/胶囊特征与时间过滤），返回带高亮片段和命中行号的结果。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "搜索关键词或自然描述（可为空以配合特征过滤）" },
                    "topic": { "type": "string", "description": "按单个主瀑布流筛选" },
                    "tag": { "type": "string" },
                    "uncategorized_only": { "type": "boolean", "description": "仅检索未归类笔记" },
                    "note_kind": { "type": "string", "enum": ["note", "meeting", "todo", "idea", "reference"] },
                    "has_image": { "type": "boolean" },
                    "has_code": { "type": "boolean" },
                    "has_todo": { "type": "boolean" },
                    "has_link": { "type": "boolean" },
                    "days": { "type": "integer", "description": "仅搜最近 N 天更新的笔记" },
                    "mode": { "type": "string", "enum": ["keyword", "semantic", "hybrid"] },
                    "limit": { "type": "integer", "default": 20 }
                },
                "required": ["query"]
            }
        },
        {
            "name": "ask_notes",
            "description": "基于本地笔记库混合检索回答问题，返回带 [1][2] 引用角标的中文综合回答与原文引用（未配置内置 LLM 时自动返回结构化检索摘要与引用）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": { "type": "string", "description": "向个人笔记库提出的问题" },
                    "limit": { "type": "integer", "default": 6, "description": "最多参考的笔记数量（1~20）" }
                },
                "required": ["question"]
            }
        },
        {
            "name": "list_notes",
            "description": "按时间倒序浏览笔记列表，可按单个主瀑布流、标签或未归类状态筛选。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "topic": { "type": "string", "description": "按单个主瀑布流筛选" },
                    "tag": { "type": "string" },
                    "note_kind": { "type": "string", "enum": ["note", "meeting", "todo", "idea", "reference"] },
                    "uncategorized_only": { "type": "boolean" },
                    "limit": { "type": "integer", "default": 30 },
                    "offset": { "type": "integer", "default": 0 }
                }
            }
        },
        {
            "name": "related_notes",
            "description": "查找与指定笔记语义最相关的历史旧笔记。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "limit": { "type": "integer", "default": 5 }
                },
                "required": ["id"]
            }
        },
        {
            "name": "list_taxonomy",
            "description": "查看当前所有活跃主题、历史主题、高频标签及纠偏统计。整理归类前必先调用。",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "rename_stream",
            "description": "无损重命名或合并指定主瀑布流（自动迁移笔记归属、标签来源、别名与规则，绝不触碰正文）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": "原瀑布流名称" },
                    "to": { "type": "string", "description": "目标瀑布流名称（若已存在则自动合并）" }
                },
                "required": ["from", "to"]
            }
        },
        {
            "name": "trash_note",
            "description": "将笔记软删除移入回收站（可随时恢复；MCP 层禁止彻底硬删除）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "restore_note",
            "description": "从回收站恢复指定笔记。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "mote_get_transcript",
            "description": "读取指定笔记关联录音的原始逐字稿（含 [mm:ss] 时间戳与 [我]/[对方] 轨标记）。recording_id 省略时默认返回最新一条录音。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "note_id": { "type": "string", "description": "笔记 ID" },
                    "recording_id": { "type": "string", "description": "可选录音 ID；省略时取最新一条录音" }
                },
                "required": ["note_id"]
            }
        },
        {
            "name": "mote_list_templates",
            "description": "列出当前 Vault 下全部内置与自定义会议纪要模板（.mote/templates/*.md）。",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }
    ])
}

fn handle_tool_call(vault: &Vault, params: &Value) -> std::result::Result<Value, (i32, String)> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| (-32602, "Missing tool name".to_string()))?;
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    let exec_res = dispatch_tool(vault, name, &args);
    match exec_res {
        Ok(data) => {
            let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".to_string());
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false
            }))
        }
        Err(msg) => Ok(json!({
            "content": [{ "type": "text", "text": msg }],
            "isError": true
        })),
    }
}

fn dispatch_tool(vault: &Vault, name: &str, args: &Value) -> std::result::Result<Value, String> {
    match name {
        "create_note" => {
            let content = req_str(args, "content")?;
            let single_topic = opt_single_topic(args);
            let note = vault
                .create_note(CreateNoteInput {
                    body: content,
                    title: opt_str(args, "title"),
                    topics: single_topic.map(|t| vec![t]),
                    tags: opt_str_vec(args, "tags"),
                    summary: opt_str(args, "summary"),
                    lock_topics: false,
                })
                .map_err(|e| e.to_string())?;
            serde_json::to_value(note).map_err(|e| e.to_string())
        }
        "get_note" => {
            let id = req_str(args, "id")?;
            let note = vault.get_note(&id).map_err(|e| e.to_string())?;
            serde_json::to_value(note).map_err(|e| e.to_string())
        }
        "update_note_content" => {
            let id = req_str(args, "id")?;
            let content = req_str(args, "content")?;
            let expected_version = args
                .get("expected_version")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| "expected_version is required for MCP content updates".to_string())?;
            if expected_version < 1 {
                return Err("expected_version must be >= 1".to_string());
            }
            let note = vault
                .update_note_content(&id, content, opt_str(args, "title"), Some(expected_version))
                .map_err(|e| e.to_string())?;
            serde_json::to_value(note).map_err(|e| e.to_string())
        }
        "append_to_note" => {
            let id = req_str(args, "id")?;
            let text = req_str(args, "text")?;
            let note = vault.append_note(&id, &text).map_err(|e| e.to_string())?;
            serde_json::to_value(note).map_err(|e| e.to_string())
        }
        "organize_note" => {
            let id = req_str(args, "id")?;
            // 保留旧参数 topics 反序列化兼容，并归一化为单流；传空串/空数组表示清空
            let topics_opt = if args.get("topic").is_some() || args.get("topics").is_some() {
                Some(opt_single_topic(args).into_iter().collect())
            } else {
                None
            };
            // MCP 调用强制 force_override_locked = false 且显式标记 source = Ai，绝不伪装为人类手动覆盖
            let note = vault
                .organize_note(
                    &id,
                    OrganizeNoteInput {
                        title: opt_str(args, "title"),
                        topics: topics_opt,
                        tags: opt_str_vec(args, "tags"),
                        summary: opt_str(args, "summary"),
                        lock_topics: None,
                        force_override_locked: false,
                        source: Some(TopicSource::Ai),
                    },
                )
                .map_err(|e| e.to_string())?;
            serde_json::to_value(note).map_err(|e| e.to_string())
        }
        "search_notes" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mode = match opt_str(args, "mode").as_deref() {
                Some("keyword") => SearchMode::Keyword,
                Some("semantic") => SearchMode::Semantic,
                _ => SearchMode::Hybrid,
            };
            let since = args.get("days").and_then(|v| v.as_i64()).and_then(|d| {
                let clamped = d.clamp(1, 36_500);
                Duration::try_days(clamped).and_then(|dur| Local::now().checked_sub_signed(dur))
            });
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(1, 200));

            let note_kind = opt_str(args, "note_kind").map(|s| NoteKind::from_str_lossy(&s));
            let single_topic = opt_single_topic(args);
            let hits = vault
                .search_notes(&SearchQuery {
                    query,
                    topic: single_topic,
                    topics: Vec::new(),
                    tag: opt_str(args, "tag"),
                    uncategorized_only: args
                        .get("uncategorized_only")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    has_image: args.get("has_image").and_then(|v| v.as_bool()),
                    has_code: args.get("has_code").and_then(|v| v.as_bool()),
                    has_todo: args.get("has_todo").and_then(|v| v.as_bool()),
                    has_link: args.get("has_link").and_then(|v| v.as_bool()),
                    note_kind,
                    since,
                    until: None,
                    limit,
                    offset: None,
                    mode,
                    soft_topics: false,
                })
                .map_err(|e| e.to_string())?;
            serde_json::to_value(hits).map_err(|e| e.to_string())
        }
        "ask_notes" => {
            let question = req_str(args, "question")?;
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(1, 20))
                .unwrap_or(6);
            let cfg = GlobalConfig::load().unwrap_or_default();
            let resp = vault
                .ask_notes(&question, limit, &cfg)
                .map_err(|e| e.to_string())?;
            serde_json::to_value(resp).map_err(|e| e.to_string())
        }
        "list_notes" => {
            let note_kind = opt_str(args, "note_kind").map(|s| NoteKind::from_str_lossy(&s));
            let single_topic = opt_single_topic(args);
            let notes = vault
                .list_notes(&ListNotesFilter {
                    topic: single_topic,
                    topics: Vec::new(),
                    tag: opt_str(args, "tag"),
                    note_kind,
                    uncategorized_only: args
                        .get("uncategorized_only")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    limit: args
                        .get("limit")
                        .and_then(|v| v.as_u64())
                        .map(|n| (n as usize).clamp(1, 500)),
                    offset: args
                        .get("offset")
                        .and_then(|v| v.as_u64())
                        .map(|n| (n as usize).min(1_000_000)),
                })
                .map_err(|e| e.to_string())?;
            serde_json::to_value(notes).map_err(|e| e.to_string())
        }
        "related_notes" => {
            let id = req_str(args, "id")?;
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).clamp(1, 50))
                .unwrap_or(5);
            let rel = vault.related_notes(&id, limit).map_err(|e| e.to_string())?;
            serde_json::to_value(rel).map_err(|e| e.to_string())
        }
        "list_taxonomy" => {
            let overview = vault.list_taxonomy().map_err(|e| e.to_string())?;
            serde_json::to_value(overview).map_err(|e| e.to_string())
        }
        "rename_stream" => {
            let from = req_str(args, "from")?;
            let to = req_str(args, "to")?;
            let updated_notes = vault
                .rename_stream(&from, &to)
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "from": from,
                "to": to,
                "updated_notes": updated_notes
            }))
        }
        "trash_note" => {
            let id = req_str(args, "id")?;
            let summary = vault.trash_note(&id).map_err(|e| e.to_string())?;
            serde_json::to_value(summary).map_err(|e| e.to_string())
        }
        "restore_note" => {
            let id = req_str(args, "id")?;
            let note = vault.restore_note(&id).map_err(|e| e.to_string())?;
            serde_json::to_value(note).map_err(|e| e.to_string())
        }
        "mote_get_transcript" => {
            let note_id = req_str(args, "note_id")?;
            let recording_id = opt_str(args, "recording_id").unwrap_or_default();
            let (recording, raw_markdown, segments) = vault
                .read_transcript(&note_id, &recording_id)
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "recording": recording,
                "raw_markdown": raw_markdown,
                "segments": segments
            }))
        }
        "mote_list_templates" => {
            let templates = list_templates(vault.root()).map_err(|e| e.to_string())?;
            serde_json::to_value(templates).map_err(|e| e.to_string())
        }
        other => Err(format!("Unknown or disallowed MCP tool: {}", other)),
    }
}

fn handle_resource_read(vault: &Vault, params: &Value) -> std::result::Result<Value, (i32, String)> {
    let uri = params
        .get("uri")
        .and_then(|v| v.as_str())
        .ok_or_else(|| (-32602, "Missing resource uri".to_string()))?;

    let payload = match uri {
        "mote://taxonomy" => {
            let data = vault.list_taxonomy().map_err(|e| (-32603, e.to_string()))?;
            serde_json::to_string_pretty(&data).map_err(|e| (-32603, e.to_string()))?
        }
        "mote://recent" => {
            let data = vault
                .list_notes(&ListNotesFilter {
                    limit: Some(20),
                    ..Default::default()
                })
                .map_err(|e| (-32603, e.to_string()))?;
            serde_json::to_string_pretty(&data).map_err(|e| (-32603, e.to_string()))?
        }
        "mote://uncategorized" => {
            let data = vault
                .list_notes(&ListNotesFilter {
                    uncategorized_only: true,
                    limit: Some(50),
                    ..Default::default()
                })
                .map_err(|e| (-32603, e.to_string()))?;
            serde_json::to_string_pretty(&data).map_err(|e| (-32603, e.to_string()))?
        }
        other => {
            if let Some(id) = other.strip_prefix("mote://item/") {
                let note = vault.get_note(id).map_err(|e| (-32602, e.to_string()))?;
                serde_json::to_string_pretty(&note).map_err(|e| (-32603, e.to_string()))?
            } else {
                return Err((-32602, format!("Unknown resource URI: {}", other)));
            }
        }
    };

    Ok(json!({
        "contents": [
            {
                "uri": uri,
                "mimeType": "application/json",
                "text": payload
            }
        ]
    }))
}

fn req_str(args: &Value, key: &str) -> std::result::Result<String, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("Missing required string field: {}", key))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

fn opt_str_vec(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect()
    })
}

/// 单流归一化读取：优先读 `topic`，向后兼容旧参数 `topics`（仅取首个非空主瀑布流）
fn opt_single_topic(args: &Value) -> Option<String> {
    if let Some(t) = opt_str(args, "topic") {
        let clean = t.trim().trim_start_matches('#').trim();
        if !clean.is_empty() {
            return Some(clean.to_string());
        }
    }
    if let Some(ts) = opt_str_vec(args, "topics") {
        for raw in ts {
            let clean = raw.trim().trim_start_matches('#').trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::tempdir;

    #[test]
    fn mcp_stdio_end_to_end_session() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let requests = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#, "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_note","arguments":{"content":"通过 MCP 创建的自动归类测试笔记 #mcp"}}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"search_notes","arguments":{"query":"自动归类"}}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"mote://recent"}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"purge_note","arguments":{"id":"fake"}}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"ask_notes","arguments":{"question":"自动归类测试笔记写了什么？","limit":3}}}"#, "\n",
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"mote_list_templates","arguments":{}}}"#, "\n"
        );

        let mut reader = Cursor::new(requests.as_bytes());
        let mut out = Vec::new();
        serve_stream(&vault, &mut reader, &mut out).unwrap();

        let text = String::from_utf8(out).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // 8 requests with id (notification produces no response)
        assert_eq!(lines.len(), 8);
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "mote");

        // Confirm purge_note is not listed and rejected, while ask_notes / transcript / templates are listed
        let tools_json = lines[1]["result"]["tools"].to_string();
        assert!(!tools_json.contains("purge_note"));
        assert!(tools_json.contains("ask_notes"));
        assert!(tools_json.contains("mote_get_transcript"));
        assert!(tools_json.contains("mote_list_templates"));
        assert_eq!(lines[5]["result"]["isError"], true);

        // Confirm search hit the note created via MCP
        let search_text = lines[3]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(search_text.contains("自动归类"));

        // Confirm ask_notes returns structured response with citations
        assert_eq!(lines[6]["result"]["isError"], false);
        let ask_text = lines[6]["result"]["content"][0]["text"].as_str().unwrap();
        let ask_val: Value = serde_json::from_str(ask_text).unwrap();
        assert!(ask_val["answer"].as_str().unwrap().contains("[1]"));
        assert_eq!(ask_val["citations"].as_array().unwrap().len(), 1);

        // Confirm mote_list_templates returns the 5 builtin meeting templates
        assert_eq!(lines[7]["result"]["isError"], false);
        let tpl_text = lines[7]["result"]["content"][0]["text"].as_str().unwrap();
        let tpl_val: Value = serde_json::from_str(tpl_text).unwrap();
        assert!(tpl_val.as_array().unwrap().len() >= 5);
    }

    #[test]
    fn mcp_jsonrpc_hardening_handles_invalid_utf8_oversized_null_id_and_extreme_days() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();
        let created = vault
            .create_note(CreateNoteInput {
                body: "加固边界测试笔记".into(),
                ..Default::default()
            })
            .unwrap();

        let mut raw_input: Vec<u8> = Vec::new();
        // 1. 非法 UTF-8 字节（不能导致进程退出，应返回 -32700）
        raw_input.extend_from_slice(b"\xff\xfeinvalid\n");
        // 2. 超长单行（超过测试上限 256B，应返回 -32600 并同步到下一行）
        raw_input.extend_from_slice(format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"params\":{{\"pad\":\"{}\"}}}}\n", "x".repeat(400)).as_bytes());
        // 3. 显式 "id": null 必须回包
        raw_input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}\n");
        // 4. 缺 method 的合法 JSON 应返回 -32600 且保留原 id=42
        raw_input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":42}\n");
        // 5. 极大 days 参数不能触发 chrono panic
        raw_input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"search_notes\",\"arguments\":{\"query\":\"\xe5\x8a\xa0\xe5\x9b\xba\",\"days\":999999999999999}}}\n");
        // 6. expected_version: 0 必须被拦截
        raw_input.extend_from_slice(
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/call\",\"params\":{{\"name\":\"update_note_content\",\"arguments\":{{\"id\":\"{}\",\"content\":\"x\",\"expected_version\":0}}}}}}\n",
                created.meta.id
            )
            .as_bytes(),
        );

        let mut reader = Cursor::new(raw_input);
        let mut out = Vec::new();
        serve_stream_with_limit(&vault, &mut reader, &mut out, 256).unwrap();

        let text = String::from_utf8(out).unwrap();
        let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 6);

        assert_eq!(lines[0]["error"]["code"], -32700);
        assert_eq!(lines[1]["error"]["code"], -32600);
        assert_eq!(lines[2]["id"], Value::Null);
        assert!(lines[2]["result"].is_object());
        assert_eq!(lines[3]["id"], 42);
        assert_eq!(lines[3]["error"]["code"], -32600);
        assert_eq!(lines[4]["id"], 5);
        assert_eq!(lines[4]["result"]["isError"], false);
        assert_eq!(lines[5]["id"], 6);
        assert_eq!(lines[5]["result"]["isError"], true);
        assert!(lines[5]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(">= 1"));
    }
}
