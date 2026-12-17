pub mod config;
pub mod embedder;
pub mod error;
pub mod frontmatter;
pub mod index;
pub mod llm;
pub mod local_asr;
pub mod local_embed;
pub mod model;
pub mod organize;
pub mod storage;
pub mod templates;
pub mod tokenizer;
pub mod vault;
pub mod watcher;

pub use config::{
    config_file_path, default_vault_path, models_cache_dir, resolve_vault_path, AsrPreset,
    EmbeddingPreset, GlobalConfig, ThemeMode,
};
pub use embedder::{Embedder, LocalLexicalEmbedder};
pub use error::{MoteError, Result};
pub use index::{new_shared_vector_cache, IndexDb, SharedVectorCache, VectorMatrixCache};
pub use llm::{
    AiOrganizeSuggestion, ChatMessage, LlmClient, LlmConnectionTestResult, RemoteHttpEmbedder,
};
pub use local_asr::{
    build_funasr_user_prompt, build_multipart_transcription_body, dedup_dual_track_segments,
    detect_system_hardware, encode_pcm16k_to_wav_bytes, evaluate_hardware_for_preset,
    format_transcript_markdown, generate_smoke_test_pcm_16k, normalize_asr_transcriptions_url,
    parse_hotwords_prompt, parse_transcript_markdown, parse_transcription_response,
    AsrConnectionTestResult, AsrDownloadProgress, AsrHardwareCheck, AsrModelStatus, AsrPresetInfo,
    AsrPresetsSnapshot, AsrSmokeTestResult, FbankExtractor, LocalAsrManager, RemoteAsrClient,
    SileroVadStream, SystemHardwareSummary, VadConfig, VadSegment,
};
pub use local_embed::{
    ActiveEmbeddingStatus, IdleManagedEmbedder, LocalModelManager, LocalModelPresetInfo,
    ModelDownloadProgress, ModelFileSpec, ModelPresetsSnapshot,
};
pub use model::{
    AskCitation, AskNotesResponse, AudioTrack, CreateNoteInput, GcReport, ImportReport,
    ListNotesFilter, MatchKind, Note, NoteMeta, NoteSummary, OrganizeNoteInput, ReclusterMapping,
    ReclusterProgress, ReclusterReport, RecordingMeta, RelatedNote, RelatedNotesResult,
    SavedAttachment, SearchHit,
    SearchMode, SearchQuery, StreamCard, StreamPage, StreamQuery, TaxonomyOverview, TimelineMonth,
    TitleSource, TopicInfo, TranscriptSegment,
};
pub use storage::release_unused_heap_memory;
pub use templates::{
    apply_summary_to_body, build_meeting_summary_messages, build_summary_messages, delete_template,
    ensure_builtin_templates, extract_user_notes_without_summary, format_segments_for_prompt,
    generate_meeting_summary_streaming, get_template, list_templates, reset_builtin_template,
    save_template, split_transcript_chunks, MeetingTemplate, SaveTemplateInput, SummaryApplyMode,
    SUMMARY_END_MARKER, SUMMARY_START_MARKER,
};
pub use vault::Vault;
pub use watcher::{VaultChangeEvent, VaultWatcher};

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn full_lifecycle_crud_search_trash_and_gc() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        // 1. 零摩擦新建（不传标题、不传目录）
        let n1 = vault
            .create_note(CreateNoteInput {
                body: "准备用 SQLite FTS5 和 jieba 中文分词做毫秒级本地搜索 #架构\n\n- [ ] 完成高亮片段".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n1.meta.version, 1);
        assert!(n1.meta.has_todo);
        assert!(n1.meta.tags.contains(&"架构".to_string()));
        assert!(!n1.meta.title.is_empty());

        // 2. 粘贴附件并更新正文
        let rel_img = vault
            .save_attachment(&n1.meta.id, "arch.png", b"fake-png-bytes")
            .unwrap();
        let updated = vault
            .append_note(&n1.meta.id, &format!("![架构图]({})", rel_img))
            .unwrap();
        assert_eq!(updated.meta.version, 2);
        assert!(updated.meta.has_image);

        // 3. 乐观锁冲突测试：使用旧版本号更新，必须拒绝覆盖并落盘冲突副本
        let conflict = vault.update_note_content(
            &n1.meta.id,
            "并发误写内容".into(),
            None,
            Some(1),
        );
        match conflict {
            Err(MoteError::VersionConflict {
                expected,
                actual,
                conflict_path,
                ..
            }) => {
                assert_eq!(expected, 1);
                assert_eq!(actual, 2);
                assert!(conflict_path.exists());
            }
            other => panic!("expected VersionConflict, got {:?}", other),
        }

        // 4. 中文搜索 + 特征过滤 + 高亮片段与行号
        let hits = vault
            .search_notes(&SearchQuery {
                query: "中文分词".into(),
                has_image: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].note.id, n1.meta.id);
        assert_eq!(hits[0].match_line, Some(1));
        assert!(hits[0].snippet.contains("**"));

        // 5. 软删除进回收站：不再出现在正常搜索结果中
        vault.trash_note(&n1.meta.id).unwrap();
        let hits_after_trash = vault
            .search_notes(&SearchQuery {
                query: "中文分词".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(hits_after_trash.is_empty());
        assert_eq!(vault.list_trash().unwrap().len(), 1);

        // 6. 恢复笔记后再软删并彻底删除（purge），验证专属附件目录同步清理
        let restored = vault.restore_note(&n1.meta.id).unwrap();
        assert!(restored.meta.deleted_at.is_none());
        vault.trash_note(&n1.meta.id).unwrap();
        vault.purge_note(&n1.meta.id).unwrap();
        assert!(!vault.note_assets_dir(&n1.meta.id).exists());
        assert!(vault.list_trash().unwrap().is_empty());
    }

    #[test]
    fn organize_topics_lock_learning_and_recluster() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let n1 = vault
            .create_note(CreateNoteInput {
                body: "Redis 缓存穿透与过期策略架构评审记录".into(),
                ..Default::default()
            })
            .unwrap();

        // 用户手动修改并锁定主题，同时沉淀纠偏学习样本
        let organized = vault
            .organize_note(
                &n1.meta.id,
                OrganizeNoteInput {
                    topics: Some(vec!["系统架构".into()]),
                    lock_topics: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(organized.meta.topics_locked);
        assert_eq!(organized.meta.topics, vec!["系统架构"]);

        // AI 未带 force 尝试改写已锁定的主题，必须被协议层拦截
        let err = vault.organize_note(
            &n1.meta.id,
            OrganizeNoteInput {
                topics: Some(vec!["随便改".into()]),
                ..Default::default()
            },
        );
        assert!(matches!(err, Err(MoteError::TopicsLocked(_))));

        // 新建一篇相似笔记，自动通过历史纠偏样本归入「系统架构」
        let n2 = vault
            .create_note(CreateNoteInput {
                body: "讨论 Redis 缓存雪崩和主从同步策略".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(n2.meta.topics.contains(&"系统架构".to_string()));

        // 新建两篇散乱主题笔记，测试无损重洗合并别名
        let n3 = vault
            .create_note(CreateNoteInput {
                body: "研究产品极简交互".into(),
                topics: Some(vec!["产品想法".into()]),
                ..Default::default()
            })
            .unwrap();

        let report = vault
            .recluster_topics(&[ReclusterMapping {
                from: vec!["产品想法".into()],
                to: "产品设计".into(),
            }])
            .unwrap();
        assert_eq!(report.updated_notes, 1);
        assert_eq!(report.skipped_locked_notes, 1);
        assert_eq!(
            vault.get_note(&n3.meta.id).unwrap().meta.topics,
            vec!["产品设计"]
        );

        // 关联旧笔记推荐
        let related = vault.related_notes(&n1.meta.id, 5).unwrap();
        assert!(!related.is_empty());
        assert_eq!(related[0].note.id, n2.meta.id);
    }

    #[test]
    fn auto_recluster_groups_similar_redis_notes_without_touching_unrelated() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let r1 = vault
            .create_note(CreateNoteInput {
                body: "讨论 Redis 缓存穿透与过期策略设计方案".into(),
                ..Default::default()
            })
            .unwrap();
        let r2 = vault
            .create_note(CreateNoteInput {
                body: "Redis 主从复制和缓存雪崩排查笔记".into(),
                ..Default::default()
            })
            .unwrap();
        let other = vault
            .create_note(CreateNoteInput {
                body: "买一个人体工学显示器支架，写代码脖子太酸了".into(),
                ..Default::default()
            })
            .unwrap();

        let report = vault.recluster_topics(&[]).unwrap();
        assert_eq!(report.updated_notes, 2);
        let t1 = vault.get_note(&r1.meta.id).unwrap().meta.topics;
        let t2 = vault.get_note(&r2.meta.id).unwrap().meta.topics;
        let t_other = vault.get_note(&other.meta.id).unwrap().meta.topics;
        assert!(!t1.is_empty());
        assert_eq!(t1, t2);
        assert!(t_other.is_empty());
    }

    #[test]
    fn import_and_orphan_asset_gc() {
        let dir = tempdir().unwrap();
        let import_src = tempdir().unwrap();
        std::fs::write(import_src.path().join("旧笔记.md"), "以前散落的 Markdown 内容").unwrap();

        let vault = Vault::init(dir.path()).unwrap();
        let report = vault.import_markdown_dir(import_src.path()).unwrap();
        assert_eq!(report.imported, 1);

        let id = &report.created_ids[0];
        // 保存一个未在正文中引用的孤儿附件
        vault.save_attachment(id, "orphan.png", b"12345").unwrap();
        let gc = vault.gc_assets(false).unwrap();
        assert_eq!(gc.removed_files.len(), 1);
        assert_eq!(gc.freed_bytes, 5);
    }

    #[test]
    fn ai_organize_and_ask_notes_local_and_llm_respect_locks() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::thread;

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let body_text = "准备用 SQLite FTS5 与 jieba-rs 构建零延迟中文全文搜索\n\n- [ ] 完善高亮片段\n";
        let note = vault
            .create_note(CreateNoteInput {
                body: body_text.into(),
                title: Some("我的自定义标题".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(note.meta.title_source, TitleSource::User);

        // 锁定主题，验证 ai_organize_note 绝不会覆盖已锁定主题与用户手写标题
        let locked = vault
            .organize_note(
                &note.meta.id,
                OrganizeNoteInput {
                    topics: Some(vec!["引擎研发".into()]),
                    lock_topics: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(locked.meta.topics_locked);

        // 1. 未配置 LLM：自动走本地规则+原型增强不报错
        let cfg_local = GlobalConfig::default();
        let org_local = vault.ai_organize_note(&note.meta.id, &cfg_local).unwrap();
        assert_eq!(org_local.meta.title, "我的自定义标题");
        assert_eq!(org_local.meta.topics, vec!["引擎研发"]);
        assert_eq!(org_local.body, body_text);
        assert!(!org_local.meta.tags.is_empty());

        // 2. 未配置 LLM 的 ask_notes：输出结构化检索摘要与引用，不报错
        let ask_local = vault.ask_notes("怎么实现中文全文搜索？", 5, &cfg_local).unwrap();
        assert!(!ask_local.used_llm);
        assert_eq!(ask_local.citations.len(), 1);
        assert_eq!(ask_local.citations[0].index, 1);
        assert_eq!(ask_local.citations[0].note_id, note.meta.id);
        assert!(ask_local.answer.contains("[1]"));

        // 3. 配置 Mock LLM（若当前环境允许 loopback 则验证完整 HTTP 链路，否则验证 LLM 不可达优雅降级）
        let probe = TcpListener::bind("127.0.0.1:0")
            .ok()
            .and_then(|l| l.local_addr().ok().map(|a| (l, a)))
            .and_then(|(l, a)| TcpStream::connect(a).ok().map(|_| l));

        if let Some(listener) = probe {
            let addr = listener.local_addr().unwrap();
            let server_handle = thread::spawn(move || {
                // 跳过探针连接（若尚未被 accept）
                let _ = listener.accept();
                let responses = [
                    serde_json::json!({
                        "choices": [{
                            "message": {
                                "content": "{\"title\":\"LLM想改的标题\",\"summary\":\"基于 SQLite FTS5 与 jieba 的极速中文搜索方案。\",\"topics\":[\"试图覆写主题\"],\"tags\":[\"SQLite\",\"FTS5\",\"搜索\"]}"
                            }
                        }]
                    })
                    .to_string(),
                    serde_json::json!({
                        "choices": [{
                            "message": {
                                "content": "你的笔记记录了使用 SQLite FTS5 和 jieba-rs 实现零延迟中文全文搜索 [1]。"
                            }
                        }]
                    })
                    .to_string(),
                ];
                for body in responses {
                    if let Ok((mut stream, _)) = listener.accept() {
                        let mut buf = [0u8; 8192];
                        let _ = stream.read(&mut buf);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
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

            let mut cfg_llm = GlobalConfig::default();
            cfg_llm.llm_base_url = Some(format!("http://{}/v1", addr));
            cfg_llm.llm_model = Some("mock-model".into());

            let org_llm = vault.ai_organize_note(&note.meta.id, &cfg_llm).unwrap();
            // 用户标题与锁定主题必须纹丝不动，摘要与标签应更新为 LLM 输出
            assert_eq!(org_llm.meta.title, "我的自定义标题");
            assert_eq!(org_llm.meta.topics, vec!["引擎研发"]);
            assert!(org_llm.meta.summary.contains("SQLite FTS5"));
            assert!(org_llm.meta.tags.contains(&"FTS5".to_string()));
            assert_eq!(org_llm.body, body_text);

            let ask_llm = vault.ask_notes("怎么实现中文全文搜索？", 5, &cfg_llm).unwrap();
            assert!(ask_llm.used_llm);
            assert!(ask_llm.answer.contains("[1]"));
            assert_eq!(ask_llm.citations.len(), 1);

            server_handle.join().unwrap();
        } else {
            let mut cfg_unreachable = GlobalConfig::default();
            cfg_unreachable.llm_base_url = Some("http://127.0.0.1:9/v1".into());
            cfg_unreachable.llm_model = Some("mock-model".into());
            let ask_fallback = vault
                .ask_notes("怎么实现中文全文搜索？", 5, &cfg_unreachable)
                .unwrap();
            assert!(!ask_fallback.used_llm);
            assert!(ask_fallback.answer.contains("[1]"));
            assert_eq!(ask_fallback.citations.len(), 1);
        }
    }

    #[test]
    fn save_attachment_base64_and_safe_asset_path_resolution() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();
        let note = vault
            .create_note(CreateNoteInput {
                body: "测试附件".into(),
                ..Default::default()
            })
            .unwrap();

        // Data URL 前缀 + 标准 Base64 ("hello-png")
        let saved = vault
            .save_attachment_base64(&note.meta.id, "shot 1.png", "data:image/png;base64,aGVsbG8tcG5n")
            .unwrap();
        assert_eq!(
            saved.relative_path,
            format!("../assets/{}/shot_1.png", note.meta.id)
        );
        assert!(saved.absolute_path.exists());
        assert_eq!(std::fs::read(&saved.absolute_path).unwrap(), b"hello-png");

        let resolved = vault.vault_asset_abs_path(&saved.relative_path).unwrap();
        assert_eq!(resolved, saved.absolute_path);

        // 路径穿越必须被拦截
        assert!(vault.vault_asset_abs_path("../../etc/passwd").is_err());
        assert!(vault.vault_asset_abs_path("../assets/../../secret.txt").is_err());
    }

    #[test]
    fn stream_anchors_by_created_at_supports_patina_merge_and_split() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let n1 = vault
            .create_note(CreateNoteInput {
                body: "第一张卡片：产品设计初步想法".into(),
                topics: Some(vec!["产品设计".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        assert!(n1.meta.topics_locked);
        assert_eq!(n1.meta.topics, vec!["产品设计"]);

        std::thread::sleep(std::time::Duration::from_millis(15));
        let n2 = vault
            .create_note(CreateNoteInput {
                body: "第二张卡片：系统架构调研".into(),
                topics: Some(vec!["系统架构".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();

        // 修改更早创建的 n1 后，在无限流里依然按 created_at 锚定在 n2 后面（绝不跳顶）
        vault
            .update_note_content(&n1.meta.id, "第一张卡片：补充后的产品设计想法".into(), None, Some(1))
            .unwrap();

        let page1 = vault
            .list_stream(&StreamQuery {
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page1.total_matched, 2);
        assert!(page1.has_more);
        assert_eq!(page1.items.len(), 1);
        assert_eq!(page1.items[0].note.id, n2.meta.id);
        assert_eq!(page1.items[0].patina_level, 0);

        let page2 = vault
            .list_stream(&StreamQuery {
                before_created_at: page1.next_cursor_created_at,
                before_id: page1.next_cursor_id,
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert!(!page2.has_more);
        assert_eq!(page2.items.len(), 1);
        assert_eq!(page2.items[0].note.id, n1.meta.id);

        // touch_note 仅更新索引活跃度，不改动正文与版本号
        let v_before = vault.get_note(&n1.meta.id).unwrap().meta.version;
        vault.touch_note(&n1.meta.id).unwrap();
        assert_eq!(vault.get_note(&n1.meta.id).unwrap().meta.version, v_before);

        // 合并 n2 到 n1：正文与主题融合，n2 进回收站
        let merged = vault.merge_notes(&n1.meta.id, &n2.meta.id).unwrap();
        assert!(merged.body.contains("系统架构调研"));
        assert!(merged.meta.topics.contains(&"产品设计".to_string()));
        assert!(merged.meta.topics.contains(&"系统架构".to_string()));
        assert_eq!(vault.list_trash().unwrap().len(), 1);

        // 拆分卡片：原卡保留前半段，新卡继承主题与锁定态
        let (first, second) = vault
            .split_note(&merged.meta.id, "保留前半段".into(), "拆出后半段独立成卡".into())
            .unwrap();
        assert_eq!(first.body, "保留前半段");
        assert_eq!(second.body, "拆出后半段独立成卡");
        assert!(second.meta.topics_locked);
        assert_eq!(second.meta.topics, merged.meta.topics);

        // 月度时间刻度条统计
        let months = vault.list_timeline_months(&StreamQuery::default()).unwrap();
        assert_eq!(months.len(), 1);
        assert_eq!(months[0].count, 2);
    }

    #[test]
    fn ai_organize_preserves_concurrent_body_edits() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::sync::{Arc, Barrier};
        use std::thread;

        let probe = TcpListener::bind("127.0.0.1:0")
            .ok()
            .and_then(|l| l.local_addr().ok().map(|a| (l, a)))
            .and_then(|(l, a)| TcpStream::connect(a).ok().map(|_| l));
        let Some(listener) = probe else {
            return;
        };

        let dir = tempdir().unwrap();
        let vault_path = dir.path().to_path_buf();
        let vault = Vault::init(&vault_path).unwrap();
        let note = vault
            .create_note(CreateNoteInput {
                body: "初始内容".into(),
                ..Default::default()
            })
            .unwrap();
        let note_id = note.meta.id.clone();

        let barrier = Arc::new(Barrier::new(2));
        let b_srv = Arc::clone(&barrier);
        let addr = listener.local_addr().unwrap();
        let vault_path_edit = vault_path.clone();
        let note_id_edit = note_id.clone();

        let server = thread::spawn(move || {
            let _ = listener.accept(); // skip probe
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                // 在 LLM 尚未返回期间，模拟用户并发修改并保存了最新正文
                let v2 = Vault::open(&vault_path_edit).unwrap();
                v2.update_note_content(
                    &note_id_edit,
                    "初始内容\n用户刚刚补充的关键文字，绝不能被覆盖！".into(),
                    None,
                    Some(1),
                )
                .unwrap();
                b_srv.wait();

                let body = serde_json::json!({
                    "choices": [{
                        "message": {
                            "content": "{\"summary\":\"AI摘要\",\"topics\":[\"工程实践\"],\"tags\":[\"并发\"]}"
                        }
                    }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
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
        });

        let b_main = Arc::clone(&barrier);
        let waiter = thread::spawn(move || {
            b_main.wait();
        });

        let mut cfg = GlobalConfig::default();
        cfg.llm_base_url = Some(format!("http://{}/v1", addr));
        cfg.llm_model = Some("mock-model".into());

        let organized = vault.ai_organize_note(&note_id, &cfg).unwrap();
        waiter.join().unwrap();
        server.join().unwrap();

        assert!(
            organized
                .body
                .contains("用户刚刚补充的关键文字，绝不能被覆盖！"),
            "ai_organize_note must preserve concurrent body edits"
        );
        assert_eq!(organized.meta.summary, "AI摘要");
        assert!(organized.meta.topics.contains(&"工程实践".to_string()));
    }

    #[test]
    fn local_vector_zero_shot_and_centroid_organize_without_llm() {
        let dir = tempdir().unwrap();
        let mut cfg = GlobalConfig::default();
        cfg.vault_path = dir.path().to_path_buf();
        cfg.embedding_preset = EmbeddingPreset::LexicalOnly;
        cfg.pinned_streams = vec!["Redis 架构".into(), "买菜清单".into()];

        let vault = Vault::open_with_config(&cfg).unwrap();
        // 1. 即使「Redis 架构」流里还是空的，新建笔记也能零样本匹配进「Redis 架构」
        let n1 = vault
            .create_note(CreateNoteInput {
                body: "讨论 Redis 缓存穿透与过期策略".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n1.meta.topics, vec!["Redis 架构"]);

        // 2. 新建一篇不直接包含流名但和「Redis 架构」质心高度相关的笔记，也能通过质心向量匹配
        let n2 = vault
            .create_note(CreateNoteInput {
                body: "缓存穿透和过期策略压测结论".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n2.meta.topics, vec!["Redis 架构"]);

        // 3. 主动调用 ai_organize_note（无 LLM），纯文字无匹配流时应提炼核心概念词不交白卷
        let dir2 = tempdir().unwrap();
        let mut cfg2 = GlobalConfig::default();
        cfg2.vault_path = dir2.path().to_path_buf();
        cfg2.embedding_preset = EmbeddingPreset::LexicalOnly;
        let vault2 = Vault::open_with_config(&cfg2).unwrap();
        let plain = vault2
            .create_note(CreateNoteInput {
                body: "今天研究了一下人体工学显示器支架".into(),
                ..Default::default()
            })
            .unwrap();
        let organized = vault2.ai_organize_note(&plain.meta.id, &cfg2).unwrap();
        assert!(!organized.meta.topics.is_empty());

        // 4. 删除瀑布流：仅剥离流标签，卡片正文与文件完好保留在全部流中
        let removed_topic = organized.meta.topics[0].clone();
        let updated_cnt = vault2.delete_stream(&removed_topic).unwrap();
        assert_eq!(updated_cnt, 1);
        let after = vault2.get_note(&plain.meta.id).unwrap();
        assert!(after.meta.topics.is_empty());
        assert_eq!(after.body.trim(), "今天研究了一下人体工学显示器支架");

        // 5. 重命名瀑布流：无损替换归属标签，并在与已有目标名重合时自动去重
        let n1 = vault2
            .create_note(CreateNoteInput {
                body: "卡片 A".into(),
                topics: Some(vec!["旧主题".into(), "保留主题".into()]),
                ..Default::default()
            })
            .unwrap();
        let n2 = vault2
            .create_note(CreateNoteInput {
                body: "卡片 B".into(),
                topics: Some(vec!["旧主题".into(), "新主题".into()]),
                ..Default::default()
            })
            .unwrap();
        let renamed_cnt = vault2.rename_stream("旧主题", "新主题").unwrap();
        assert_eq!(renamed_cnt, 2);
        let r1 = vault2.get_note(&n1.meta.id).unwrap();
        let r2 = vault2.get_note(&n2.meta.id).unwrap();
        assert_eq!(r1.meta.topics, vec!["新主题", "保留主题"]);
        assert_eq!(r2.meta.topics, vec!["新主题"]);
        assert_eq!(r1.body.trim(), "卡片 A");
    }

    #[test]
    fn recording_lifecycle_frontmatter_compat_and_fts_transcript_search() {
        use chrono::Local;
        use rusqlite::Connection;

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        // 1. ensure_layout 必须创建 .mote/recordings 与 .mote/templates 并补齐默认模板
        assert!(vault.recordings_dir().exists());
        assert!(vault.templates_dir().exists());
        assert!(list_templates(vault.root()).unwrap().len() >= 5);

        // 2. 验证老版无 has_audio/recordings 字段的 Frontmatter 100% 向下兼容
        let legacy_md = "\
---
id: 20260101-120000-abcd
title: 旧版笔记
title_source: auto
created_at: 2026-01-01T12:00:00+08:00
updated_at: 2026-01-01T12:00:00+08:00
version: 1
topics: []
topics_locked: false
tags: []
summary: 旧版摘要
has_image: false
has_code: false
has_todo: false
has_link: false
---

旧版正文内容
";
        let (legacy_meta, legacy_body) = frontmatter::parse_note_file(legacy_md).unwrap();
        let legacy_meta = legacy_meta.unwrap();
        assert!(!legacy_meta.has_audio);
        assert!(legacy_meta.recordings.is_empty());
        assert_eq!(legacy_body.trim(), "旧版正文内容");

        // 3. 新建卡片（正文仅写简短要点，不含逐字稿专有名词）
        let note = vault
            .create_note(CreateNoteInput {
                body: "架构评审手写笔记：重点关注吞吐与延迟。".into(),
                ..Default::default()
            })
            .unwrap();
        let rec_id = "rec-20261216-153000-a1b2";
        let rec_dir = vault.note_recordings_dir(&note.meta.id);
        std::fs::create_dir_all(&rec_dir).unwrap();
        let audio_rel = format!(".mote/recordings/{}/{}.m4a", note.meta.id, rec_id);
        let transcript_rel = format!(".mote/recordings/{}/{}.transcript.md", note.meta.id, rec_id);

        std::fs::write(vault.root().join(&audio_rel), b"fake-m4a-audio").unwrap();
        let transcript_md = format_transcript_markdown(&[
            TranscriptSegment {
                start_ms: 3_000,
                end_ms: 8_000,
                track: AudioTrack::Me,
                text: "我们需要评估布隆过滤器防止缓存穿透。".into(),
            },
            TranscriptSegment {
                start_ms: 9_000,
                end_ms: 14_000,
                track: AudioTrack::Other,
                text: "同意，另外把 Kafka 分区数调到十六。".into(),
            },
        ]);
        std::fs::write(vault.root().join(&transcript_rel), &transcript_md).unwrap();

        // 4. 挂载录音元数据并验证 FTS5 搜索可命中仅存在于逐字稿的关键词，且卡片正文未被污染
        let attached = vault
            .attach_recording(
                &note.meta.id,
                RecordingMeta {
                    id: rec_id.into(),
                    created_at: Local::now(),
                    duration_secs: 20,
                    audio_rel_path: audio_rel.clone(),
                    transcript_rel_path: transcript_rel.clone(),
                    dual_track: true,
                    template_id: None,
                },
            )
            .unwrap();
        assert!(attached.meta.has_audio);
        assert_eq!(attached.meta.recordings.len(), 1);
        assert!(!attached.body.contains("布隆过滤器"));

        let hits = vault
            .search_notes(&SearchQuery {
                query: "布隆过滤器".into(),
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].note.id, note.meta.id);
        assert!(hits[0].note.has_audio);
        assert_eq!(hits[0].note.recording_count, 1);
        assert!(hits[0].snippet.contains("布隆过滤器"));

        // 5. 读取逐字稿 & 更新模板 ID
        let (rec_meta, raw_md, segs) = vault.read_transcript(&note.meta.id, rec_id).unwrap();
        assert_eq!(rec_meta.id, rec_id);
        assert_eq!(segs.len(), 2);
        assert!(raw_md.contains("[对方] 同意"));

        let with_tpl = vault
            .update_recording_template(&note.meta.id, rec_id, "tech-review")
            .unwrap();
        assert_eq!(
            with_tpl.meta.recordings[0].template_id.as_deref(),
            Some("tech-review")
        );

        // 6. 删除录音后，磁盘文件清空且逐字稿不再被搜到
        let after_del = vault.delete_recording(&note.meta.id, rec_id).unwrap();
        assert!(!after_del.meta.has_audio);
        assert!(after_del.meta.recordings.is_empty());
        assert!(!vault.root().join(&audio_rel).exists());
        assert!(!vault.root().join(&transcript_rel).exists());

        let hits_after_del = vault
            .search_notes(&SearchQuery {
                query: "布隆过滤器".into(),
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert!(hits_after_del.is_empty());

        // 7. 再次挂载并验证 purge_note 彻底删除时同步清理 .mote/recordings/<note_id>/
        std::fs::create_dir_all(&rec_dir).unwrap();
        std::fs::write(vault.root().join(&audio_rel), b"audio-2").unwrap();
        std::fs::write(vault.root().join(&transcript_rel), &transcript_md).unwrap();
        vault
            .attach_recording(
                &note.meta.id,
                RecordingMeta {
                    id: rec_id.into(),
                    created_at: Local::now(),
                    duration_secs: 10,
                    audio_rel_path: audio_rel,
                    transcript_rel_path: transcript_rel,
                    dual_track: false,
                    template_id: None,
                },
            )
            .unwrap();
        vault.trash_note(&note.meta.id).unwrap();
        vault.purge_note(&note.meta.id).unwrap();
        assert!(!vault.note_recordings_dir(&note.meta.id).exists());

        // 8. 验证老版 index.db（无 has_audio / recording_count / transcript_text 列）平滑 ALTER TABLE 迁移
        let legacy_db_dir = tempdir().unwrap();
        let legacy_db_path = legacy_db_dir.path().join("legacy.db");
        {
            let conn = Connection::open(&legacy_db_path).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE notes_meta (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    title_source TEXT NOT NULL,
                    summary TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    deleted_at TEXT,
                    version INTEGER NOT NULL,
                    topics_json TEXT NOT NULL,
                    topics_locked INTEGER NOT NULL DEFAULT 0,
                    tags_json TEXT NOT NULL,
                    has_image INTEGER NOT NULL DEFAULT 0,
                    has_code INTEGER NOT NULL DEFAULT 0,
                    has_todo INTEGER NOT NULL DEFAULT 0,
                    has_link INTEGER NOT NULL DEFAULT 0,
                    body_raw TEXT NOT NULL,
                    content_hash TEXT NOT NULL,
                    in_trash INTEGER NOT NULL DEFAULT 0
                );
                ",
            )
            .unwrap();
        }
        let migrated = index::IndexDb::open(&legacy_db_path).unwrap();
        let empty = migrated
            .list_notes(&ListNotesFilter::default(), false)
            .unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn replace_recording_transcript_updates_markdown_and_fts_index_atomically() {
        use chrono::Local;

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();
        let note = vault
            .create_note(CreateNoteInput {
                body: "会议手写纪要正文".into(),
                ..Default::default()
            })
            .unwrap();

        let rec_id = "rec-20261216-180000-z9y8";
        let rec_dir = vault.note_recordings_dir(&note.meta.id);
        std::fs::create_dir_all(&rec_dir).unwrap();
        let audio_rel = format!(".mote/recordings/{}/{}.m4a", note.meta.id, rec_id);
        let transcript_rel = format!(".mote/recordings/{}/{}.transcript.md", note.meta.id, rec_id);
        std::fs::write(vault.root().join(&audio_rel), b"fake-audio").unwrap();
        std::fs::write(
            vault.root().join(&transcript_rel),
            "[00:00] [混合] 旧版误识别 reads 缓存与 ATI 接口。\n",
        )
        .unwrap();

        let attached = vault
            .attach_recording(
                &note.meta.id,
                RecordingMeta {
                    id: rec_id.into(),
                    created_at: Local::now(),
                    duration_secs: 15,
                    audio_rel_path: audio_rel,
                    transcript_rel_path: transcript_rel,
                    dual_track: false,
                    template_id: None,
                },
            )
            .unwrap();
        let version_before = attached.meta.version;

        let (rec_meta, updated_md) = vault
            .replace_recording_transcript(
                &note.meta.id,
                rec_id,
                &[TranscriptSegment {
                    start_ms: 0,
                    end_ms: 7_000,
                    track: AudioTrack::Me,
                    text: "高精度重转：今天下午三点评审 Redis 缓存和 Kubernetes 方案。".into(),
                }],
            )
            .unwrap();
        assert_eq!(rec_meta.id, rec_id);
        assert!(updated_md.contains("Kubernetes"));

        // 笔记正文与版本号未被篡改
        let reloaded = vault.get_note(&note.meta.id).unwrap();
        assert_eq!(reloaded.body.trim(), "会议手写纪要正文");
        assert_eq!(reloaded.meta.version, version_before);

        // FTS5 索引已同步：新关键词可命中，旧误识别词不再命中
        let new_hits = vault
            .search_notes(&SearchQuery {
                query: "Kubernetes".into(),
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(new_hits.len(), 1);
        assert_eq!(new_hits[0].note.id, note.meta.id);

        let old_hits = vault
            .search_notes(&SearchQuery {
                query: "ATI".into(),
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert!(old_hits.is_empty());
    }

    #[test]
    fn merge_and_split_preserve_recordings_and_transcripts() {
        use chrono::Local;

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        // 1. 创建带录音的源卡与无录音的目标卡
        let source = vault
            .create_note(CreateNoteInput {
                title: Some("周会同步纪要".into()),
                body: "第一段会议结论\n\n第二段行动项".into(),
                ..Default::default()
            })
            .unwrap();
        let target = vault
            .create_note(CreateNoteInput {
                body: "合并目标卡原有内容".into(),
                ..Default::default()
            })
            .unwrap();

        let rec_id = "rec-20261217-001000-mrg1";
        let rec_dir = vault.note_recordings_dir(&source.meta.id);
        std::fs::create_dir_all(&rec_dir).unwrap();
        let audio_rel = format!(".mote/recordings/{}/{}.m4a", source.meta.id, rec_id);
        let transcript_rel = format!(".mote/recordings/{}/{}.transcript.md", source.meta.id, rec_id);
        std::fs::write(vault.root().join(&audio_rel), b"fake-m4a-bytes").unwrap();
        std::fs::write(
            vault.root().join(&transcript_rel),
            "[00:05] [我] 合并拆分测试关键词星云架构。\n",
        )
        .unwrap();

        vault
            .attach_recording(
                &source.meta.id,
                RecordingMeta {
                    id: rec_id.into(),
                    created_at: Local::now(),
                    duration_secs: 42,
                    audio_rel_path: audio_rel,
                    transcript_rel_path: transcript_rel,
                    dual_track: true,
                    template_id: Some("meeting-standard".into()),
                },
            )
            .unwrap();

        // 2. 合并：把带录音的 source 合入无录音的 target，target 必须保留播放器与逐字稿，且继承用户标题
        let merged = vault.merge_notes(&target.meta.id, &source.meta.id).unwrap();
        assert!(merged.meta.has_audio);
        assert_eq!(merged.meta.recordings.len(), 1);
        assert_eq!(merged.meta.title, "周会同步纪要");
        assert_eq!(merged.meta.title_source, TitleSource::User);
        let merged_rec = &merged.meta.recordings[0];
        assert!(vault.root().join(&merged_rec.audio_rel_path).exists());
        assert!(vault.root().join(&merged_rec.transcript_rel_path).exists());

        // 3. 拆分：将 merged 拆为两张独立卡片，两张卡都必须各自保留独立的录音与逐字稿文件
        let (first, second) = vault
            .split_note(
                &merged.meta.id,
                "拆分后的前半段".into(),
                "拆分后的后半段".into(),
            )
            .unwrap();
        assert!(first.meta.has_audio);
        assert_eq!(first.meta.recordings.len(), 1);
        assert!(second.meta.has_audio);
        assert_eq!(second.meta.recordings.len(), 1);
        assert_ne!(
            first.meta.recordings[0].audio_rel_path,
            second.meta.recordings[0].audio_rel_path
        );
        assert!(vault.root().join(&first.meta.recordings[0].audio_rel_path).exists());
        assert!(vault.root().join(&second.meta.recordings[0].audio_rel_path).exists());
        let (_, second_md, _) = vault
            .read_transcript(&second.meta.id, &second.meta.recordings[0].id)
            .unwrap();
        assert!(second_md.contains("星云架构"));

        // 4. 拆出来的两张卡再合并回去时，同一录音不应被重复克隆成 2 份
        let remerged = vault.merge_notes(&first.meta.id, &second.meta.id).unwrap();
        assert!(remerged.meta.has_audio);
        assert_eq!(remerged.meta.recordings.len(), 1);
    }

    #[test]
    fn trash_batch_restore_purge_and_empty() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let n1 = vault
            .create_note(CreateNoteInput {
                body: "第一条回收站测试".into(),
                ..Default::default()
            })
            .unwrap();
        let n2 = vault
            .create_note(CreateNoteInput {
                body: "第二条回收站测试".into(),
                ..Default::default()
            })
            .unwrap();
        let n3 = vault
            .create_note(CreateNoteInput {
                body: "第三条回收站测试".into(),
                ..Default::default()
            })
            .unwrap();
        let n4 = vault
            .create_note(CreateNoteInput {
                body: "第四条回收站测试".into(),
                ..Default::default()
            })
            .unwrap();

        vault.trash_note(&n1.meta.id).unwrap();
        vault.trash_note(&n2.meta.id).unwrap();
        vault.trash_note(&n3.meta.id).unwrap();
        vault.trash_note(&n4.meta.id).unwrap();
        assert_eq!(vault.list_trash().unwrap().len(), 4);

        // 1. 批量恢复 n1（重复 id 与不存在 id 自动容错跳过）
        let restored = vault
            .restore_notes(&[n1.meta.id.clone(), n1.meta.id.clone(), "nonexistent".into()])
            .unwrap();
        assert_eq!(restored, 1);
        assert!(vault.get_note(&n1.meta.id).is_ok());
        assert_eq!(vault.list_trash().unwrap().len(), 3);

        // 2. 批量彻底删除 n2
        let purged = vault.purge_notes(&[n2.meta.id.clone()]).unwrap();
        assert_eq!(purged, 1);
        assert!(!vault.trash_path(&n2.meta.id).exists());
        assert_eq!(vault.list_trash().unwrap().len(), 2);

        // 3. 一键清空剩余全部回收站（n3, n4）
        let emptied = vault.empty_trash().unwrap();
        assert_eq!(emptied, 2);
        assert!(vault.list_trash().unwrap().is_empty());
        assert!(!vault.trash_path(&n3.meta.id).exists());
        assert!(!vault.trash_path(&n4.meta.id).exists());
        // 已恢复的 n1 完好无损
        assert!(vault.get_note(&n1.meta.id).is_ok());
    }

    #[test]
    fn anchor_month_bidirectional_cursor_and_readonly_shared_cache() {
        use chrono::{Duration, Local};
        use std::sync::Arc;

        let dir = tempdir().unwrap();
        let embedder: Arc<dyn Embedder> = Arc::new(LocalLexicalEmbedder::default());
        let cache = new_shared_vector_cache();
        let vault = Vault::open_with_shared_state(
            dir.path(),
            Arc::clone(&embedder),
            Arc::clone(&cache),
            30,
            Vec::new(),
        )
        .unwrap();

        // 构造跨越 3 个月的多篇笔记（直接写入带指定 created_at 的 Markdown 后 reindex）
        let base_now = Local::now();
        let mut created_ids = Vec::new();
        for (idx, days_ago) in [75i64, 70, 40, 35, 5, 1].iter().enumerate() {
            let ts = base_now - Duration::days(*days_ago);
            let id = format!("20250101-12000{}-a{:03}", idx, idx);
            let meta = NoteMeta {
                id: id.clone(),
                title: format!("历史笔记 {}", idx),
                title_source: TitleSource::User,
                created_at: ts,
                updated_at: ts,
                deleted_at: None,
                version: 1,
                topics: vec![if idx % 2 == 0 { "架构" } else { "随笔" }.into()],
                topics_locked: false,
                tags: vec![format!("tag{}", idx % 2)],
                summary: format!("摘要 {}", idx),
                has_image: false,
                has_code: idx % 2 == 0,
                has_todo: false,
                has_link: false,
                has_audio: false,
                recordings: Vec::new(),
            };
            let body = format!("Redis 架构笔记正文第 {} 篇 #tag{}", idx, idx % 2);
            let raw = frontmatter::serialize_note_file(&meta, &body).unwrap();
            storage::write_atomic(&vault.note_path(&id), raw.as_bytes()).unwrap();
            created_ids.push((id, ts));
        }

        let mut progress_steps = Vec::new();
        let indexed = vault
            .reindex_with_progress(|done, total| progress_steps.push((done, total)))
            .unwrap();
        assert_eq!(indexed, 6);
        assert_eq!(progress_steps.last(), Some(&(6, 6)));

        // 打开只读连接共享同一 SharedVectorCache 验证读写分离
        let ro_db = IndexDb::open_read_only(&vault.index_db_path(), Arc::clone(&cache)).unwrap();
        let months = ro_db
            .list_timeline_months(&StreamQuery::default(), embedder.as_ref())
            .unwrap();
        assert!(months.len() >= 2);

        // 锚点跳转到最老的一个月
        let oldest_month = months.last().unwrap().month.clone();
        let anchored = ro_db
            .list_stream(
                &StreamQuery {
                    anchor_month: Some(oldest_month),
                    limit: Some(2),
                    ..Default::default()
                },
                embedder.as_ref(),
            )
            .unwrap();
        assert!(!anchored.items.is_empty());
        assert!(anchored.has_newer);
        assert!(anchored.prev_cursor_created_at.is_some());

        // 向上加载更新的一页，结果必须保持按 created_at DESC 倒序
        let newer_page = ro_db
            .list_stream(
                &StreamQuery {
                    after_created_at: anchored.prev_cursor_created_at,
                    after_id: anchored.prev_cursor_id.clone(),
                    limit: Some(2),
                    ..Default::default()
                },
                embedder.as_ref(),
            )
            .unwrap();
        assert_eq!(newer_page.items.len(), 2);
        assert!(newer_page.items[0].note.created_at > newer_page.items[1].note.created_at);
        assert!(newer_page.items[1].note.created_at > anchored.items[0].note.created_at);

        // 精准 ID 局部拉取 + 单篇创建时间查询 + 常驻矩阵相关推荐
        let cards = ro_db
            .get_stream_cards_by_ids(&[created_ids[0].0.clone(), created_ids[5].0.clone()])
            .unwrap();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].note.id, created_ids[0].0);
        assert!(ro_db.get_note_created_at(&created_ids[0].0).unwrap().is_some());
        let rel = ro_db
            .related_notes(&created_ids[0].0, 3, embedder.as_ref())
            .unwrap();
        assert!(!rel.is_empty());
    }

    #[test]
    fn remote_embedder_create_note_fast_skips_sync_embed_and_backfills() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        struct CountingRemoteEmbedder {
            inner: LocalLexicalEmbedder,
            doc_calls: AtomicUsize,
        }

        impl Embedder for CountingRemoteEmbedder {
            fn model_id(&self) -> &str {
                "mock-remote-v1"
            }
            fn dims(&self) -> usize {
                self.inner.dims()
            }
            fn embed_document(&self, text: &str) -> Vec<f32> {
                self.doc_calls.fetch_add(1, Ordering::SeqCst);
                self.inner.embed_document(text)
            }
            fn is_remote(&self) -> bool {
                true
            }
        }

        let dir = tempdir().unwrap();
        let remote = Arc::new(CountingRemoteEmbedder {
            inner: LocalLexicalEmbedder::default(),
            doc_calls: AtomicUsize::new(0),
        });
        let vault = Vault::open_with_shared_embedder(
            dir.path(),
            remote.clone(),
            30,
            vec!["Redis 架构".into()],
        )
        .unwrap();

        // create_note_fast 在远端模式下必须 0 次同步调用 embed_document，且 FTS5 立刻可搜
        let (note, needs_backfill) = vault
            .create_note_fast(CreateNoteInput {
                body: "缓存雪崩与过期策略压测记录".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(needs_backfill);
        assert_eq!(remote.doc_calls.load(Ordering::SeqCst), 0);

        let kw_hits = vault
            .search_notes(&SearchQuery {
                query: "缓存雪崩".into(),
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(kw_hits.len(), 1);
        assert_eq!(kw_hits[0].note.id, note.meta.id);

        // 后台异步补算向量后，应只调用 1 次 embed_document 并写入常驻向量缓存
        let ok = vault.backfill_note_embedding(&note.meta.id).unwrap();
        assert!(ok);
        assert!(remote.doc_calls.load(Ordering::SeqCst) >= 1);

        let sem_hits = vault
            .search_notes(&SearchQuery {
                query: "缓存雪崩压测".into(),
                mode: SearchMode::Semantic,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(sem_hits.len(), 1);
        assert_eq!(sem_hits[0].note.id, note.meta.id);
    }

    #[test]
    fn legacy_sqlite_schema_migrates_idempotently() {
        use rusqlite::Connection;

        let dir = tempdir().unwrap();
        let db_path = dir.path().join("legacy.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "
                CREATE TABLE notes_meta (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    title_source TEXT NOT NULL,
                    summary TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    deleted_at TEXT,
                    version INTEGER NOT NULL,
                    topics_json TEXT NOT NULL,
                    topics_locked INTEGER NOT NULL DEFAULT 0,
                    tags_json TEXT NOT NULL,
                    has_image INTEGER NOT NULL DEFAULT 0,
                    has_code INTEGER NOT NULL DEFAULT 0,
                    has_todo INTEGER NOT NULL DEFAULT 0,
                    has_link INTEGER NOT NULL DEFAULT 0,
                    body_raw TEXT NOT NULL,
                    content_hash TEXT NOT NULL,
                    in_trash INTEGER NOT NULL DEFAULT 0
                );
                INSERT INTO notes_meta VALUES (
                    '20250101-120000-abcd', '旧库标题', 'user', '旧库摘要',
                    '2025-01-01T12:00:00+08:00', '2025-01-02T12:00:00+08:00', NULL,
                    1, '[\"系统架构\"]', 0, '[\"Rust\",\"SQLite\"]',
                    0, 1, 0, 0, '旧库正文', 'hash1', 0
                );
                ",
            )
            .unwrap();
        }

        let db = IndexDb::open(&db_path).unwrap();
        let overview = db.taxonomy_overview(3650, 0).unwrap();
        assert_eq!(overview.total_notes, 1);
        assert_eq!(overview.active_topics.len(), 1);
        assert_eq!(overview.active_topics[0].name, "系统架构");
        assert_eq!(overview.top_tags.len(), 2);

        let ids = db
            .find_note_ids_by_topics(&["系统架构".into()], true)
            .unwrap();
        assert_eq!(ids, vec!["20250101-120000-abcd".to_string()]);

        // 再次打开应完全幂等
        let db2 = IndexDb::open(&db_path).unwrap();
        let page = db2
            .list_stream(
                &StreamQuery {
                    topic: Some("系统架构".into()),
                    tag: Some("rust".into()),
                    ..Default::default()
                },
                &LocalLexicalEmbedder::default(),
            )
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.total_matched, 1);
    }

    #[test]
    fn shared_watcher_suppresses_batch_recluster_echoes() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        let dir = tempdir().unwrap();
        let embedder: Arc<dyn Embedder> = Arc::new(LocalLexicalEmbedder::default());
        let cache = new_shared_vector_cache();
        let suppressed: Arc<Mutex<HashMap<std::path::PathBuf, String>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let mut vault = Vault::open_with_shared_state(
            dir.path(),
            Arc::clone(&embedder),
            Arc::clone(&cache),
            30,
            Vec::new(),
        )
        .unwrap();
        vault.set_suppressed_watcher_hashes(Arc::clone(&suppressed));

        for i in 0..5 {
            vault
                .create_note(CreateNoteInput {
                    body: format!("重洗回声抑制测试卡片 {}", i),
                    topics: Some(vec!["旧流".into()]),
                    ..Default::default()
                })
                .unwrap();
        }

        let events = Arc::new(Mutex::new(Vec::<VaultChangeEvent>::new()));
        let events_cb = Arc::clone(&events);
        let watcher = VaultWatcher::start_with_shared(
            dir.path(),
            Arc::clone(&embedder),
            Arc::clone(&cache),
            30,
            Vec::new(),
            Arc::clone(&suppressed),
            Duration::from_millis(60),
            move |ev| {
                events_cb.lock().unwrap().push(ev);
            },
        )
        .unwrap();

        std::thread::sleep(Duration::from_millis(120));
        let renamed = vault.rename_stream("旧流", "新流").unwrap();
        assert_eq!(renamed, 5);

        std::thread::sleep(Duration::from_millis(300));
        assert!(
            events.lock().unwrap().is_empty(),
            "batch rename_stream must be suppressed without watcher echo"
        );
        watcher.stop();
    }

    #[test]
    fn recluster_topics_with_config_uses_llm_batch_naming_and_falls_back_gracefully() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let n1 = vault
            .create_note(CreateNoteInput {
                title: Some("滤芯客户AI客服项目复盘".into()),
                body: "客户AI知识库复盘与痛点讨论 [00:26] [00:38] [02:01] [02:21]".into(),
                topics: Some(vec!["00 · 02".into()]),
                ..Default::default()
            })
            .unwrap();
        let n2 = vault
            .create_note(CreateNoteInput {
                title: Some("AI客服知识库复盘会议记录 12/17 00:39".into()),
                body: "客户AI知识库复盘和客服转写体验验证 [00:04] [00:12] [02:16]".into(),
                topics: Some(vec!["00 · 02".into()]),
                ..Default::default()
            })
            .unwrap();

        if let Ok(listener) = TcpListener::bind("127.0.0.1:0") {
            let addr = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 8192];
                    let _ = stream.read(&mut buf);
                    let resp_body = serde_json::json!({
                        "choices": [{
                            "message": {
                                "content": r#"{"names":["会议纪要"]}"#
                            }
                        }]
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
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
            });

            let mut cfg = GlobalConfig::default();
            cfg.llm_base_url = Some(format!("http://{}/v1", addr));
            cfg.llm_model = Some("mock-model".into());

            let report = vault
                .recluster_topics_with_config(&[], Some(&cfg), |_| {})
                .unwrap();
            server.join().unwrap();

            assert_eq!(report.updated_notes, 2);
            let r1 = vault.get_note(&n1.meta.id).unwrap();
            let r2 = vault.get_note(&n2.meta.id).unwrap();
            assert_eq!(r1.meta.topics, vec!["会议纪要"]);
            assert_eq!(r2.meta.topics, vec!["会议纪要"]);
        }

        // LLM 不可达时应平滑降级到本地命名，且绝不产生 00/02
        let mut cfg_down = GlobalConfig::default();
        cfg_down.llm_base_url = Some("http://127.0.0.1:9/v1".into());
        cfg_down.llm_model = Some("unreachable".into());
        let report_fb = vault
            .recluster_topics_with_config(&[], Some(&cfg_down), |_| {})
            .unwrap();
        assert!(report_fb.scanned_notes >= 2);
        let f1 = vault.get_note(&n1.meta.id).unwrap();
        assert!(!f1.meta.topics.is_empty());
        assert!(!f1.meta.topics[0].contains("00") && !f1.meta.topics[0].contains("02"));
    }

    #[test]
    fn related_notes_with_total_truncates_and_filters_low_similarity() {
        use std::sync::Arc;

        /// 固定向量测试用稠密语义模型，用于精确验证 0.60 阈值与 total/has_more 截断
        struct FixedDenseEmbedder;

        impl Embedder for FixedDenseEmbedder {
            fn model_id(&self) -> &str {
                "test-fixed-dense-v1"
            }

            fn dims(&self) -> usize {
                2
            }

            fn is_dense_semantic(&self) -> bool {
                true
            }

            fn embed_document(&self, text: &str) -> Vec<f32> {
                // 目标向量为 (1.0, 0.0)，通过给定余弦值 cos 构造单位向量 (cos, sin)
                let cos: f32 = if text.contains("TARGET") {
                    1.0
                } else if text.contains("HIGH_1") {
                    0.92
                } else if text.contains("HIGH_2") {
                    0.81
                } else if text.contains("HIGH_3") {
                    0.67
                } else if text.contains("NOISE_55") {
                    0.55
                } else {
                    0.52
                };
                let sin = (1.0 - cos * cos).max(0.0).sqrt();
                vec![cos, sin]
            }
        }

        let dir = tempdir().unwrap();
        let vault = Vault::open_with_shared_embedder(
            dir.path(),
            Arc::new(FixedDenseEmbedder),
            30,
            Vec::new(),
        )
        .unwrap();

        let target = vault
            .create_note(CreateNoteInput {
                body: "TARGET 核心基准笔记".into(),
                ..Default::default()
            })
            .unwrap();
        let h1 = vault
            .create_note(CreateNoteInput {
                body: "HIGH_1 强相关一".into(),
                ..Default::default()
            })
            .unwrap();
        let h2 = vault
            .create_note(CreateNoteInput {
                body: "HIGH_2 强相关二".into(),
                ..Default::default()
            })
            .unwrap();
        let h3 = vault
            .create_note(CreateNoteInput {
                body: "HIGH_3 强相关三".into(),
                ..Default::default()
            })
            .unwrap();
        let _n1 = vault
            .create_note(CreateNoteInput {
                body: "NOISE_55 弱相关噪声".into(),
                ..Default::default()
            })
            .unwrap();
        let _n2 = vault
            .create_note(CreateNoteInput {
                body: "NOISE_52 无关短文本".into(),
                ..Default::default()
            })
            .unwrap();

        // 限制返回 2 条：应过滤掉 0.55 和 0.52，真实命中 total=3，has_more=true
        let limited = vault.related_notes_with_total(&target.meta.id, 2).unwrap();
        assert_eq!(limited.items.len(), 2);
        assert_eq!(limited.total, 3);
        assert!(limited.has_more);
        assert_eq!(limited.items[0].note.id, h1.meta.id);
        assert_eq!(limited.items[1].note.id, h2.meta.id);

        // 限制放宽到 10 条：全部 3 条强相关均返回，has_more=false
        let full = vault.related_notes_with_total(&target.meta.id, 10).unwrap();
        assert_eq!(full.items.len(), 3);
        assert_eq!(full.total, 3);
        assert!(!full.has_more);
        assert_eq!(full.items[2].note.id, h3.meta.id);
    }

    #[test]
    fn trash_over_100_count_trash_and_empty_all() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        for i in 0..105 {
            let n = vault
                .create_note(CreateNoteInput {
                    body: format!("回收站大容量测试笔记 #{}", i),
                    ..Default::default()
                })
                .unwrap();
            vault.trash_note(&n.meta.id).unwrap();
        }
        assert_eq!(vault.count_trash().unwrap(), 105);
        assert_eq!(vault.list_trash().unwrap().len(), 105);

        // 放置一个非法文件名的 .md 在 .trash 目录，验证 empty_trash 不会中断报错
        std::fs::write(vault.trash_dir().join("bad name!.md"), "ignore").unwrap();
        let emptied = vault.empty_trash().unwrap();
        assert_eq!(emptied, 105);
        assert_eq!(vault.count_trash().unwrap(), 0);
        assert!(vault.list_trash().unwrap().is_empty());
    }

    #[test]
    fn trigram_substring_search_fts_safety_and_bm25_title_weight() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let title_hit = vault
            .create_note(CreateNoteInput {
                title: Some("星云内核调度器".into()),
                body: "一篇简短记录".into(),
                ..Default::default()
            })
            .unwrap();
        let _summary_hit = vault
            .create_note(CreateNoteInput {
                title: Some("普通标题".into()),
                summary: Some("星云内核调度器 摘要说明".into()),
                body: "正文里提到了其他事情，用于验证 bm25 列权重对齐".into(),
                ..Default::default()
            })
            .unwrap();
        let substr_note = vault
            .create_note(CreateNoteInput {
                body: "测试极冷门未登录连续子串 XyZ987AbC 检索".into(),
                ..Default::default()
            })
            .unwrap();

        // 1. bm25 6 列权重修正后，标题命中分应高于摘要命中分
        let ranked = vault
            .search_notes(&SearchQuery {
                query: "星云内核调度器".into(),
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].note.id, title_hit.meta.id);

        // 2. 冷门中间子串应通过 FTS5 trigram 精确命中
        let sub_hits = vault
            .search_notes(&SearchQuery {
                query: "Z987A".into(),
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(sub_hits.len(), 1);
        assert_eq!(sub_hits[0].note.id, substr_note.meta.id);

        // 3. 含 NUL / 双引号 / 超长粘贴查询不得触发 FTS5 语法错误崩溃
        let weird_query = format!("\"星云\"\0内核 {}", "重复词项 ".repeat(200));
        let res = vault.search_notes(&SearchQuery {
            query: weird_query,
            mode: SearchMode::Keyword,
            ..Default::default()
        });
        assert!(res.is_ok());
    }

    #[test]
    fn reindex_cancellable_skips_corrupt_files_and_preserves_index_on_cancel() {
        use std::sync::atomic::AtomicBool;

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();
        let good = vault
            .create_note(CreateNoteInput {
                body: "正常笔记内容 GoodNoteAlpha".into(),
                ..Default::default()
            })
            .unwrap();

        // 写入一个非法 YAML frontmatter 的损坏文件
        std::fs::write(
            vault.notes_dir().join("20261217-000001-bad1.md"),
            "---\nid: bad1\ntitle: [unterminated\n---\n坏正文\n",
        )
        .unwrap();

        // 1. 取消时必须返回 Cancelled 且原有索引 100% 保留不被清空
        let cancel_true = AtomicBool::new(true);
        let cancelled = vault.reindex_with_progress_cancellable(&cancel_true, |_, _| {});
        assert!(matches!(cancelled, Err(MoteError::Cancelled(_))));
        let still_there = vault
            .search_notes(&SearchQuery {
                query: "GoodNoteAlpha".into(),
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(still_there.len(), 1);
        assert_eq!(still_there[0].note.id, good.meta.id);

        // 2. 正常重索引应跳过损坏文件而不中止，正常笔记完整入库
        let cancel_false = AtomicBool::new(false);
        let indexed = vault
            .reindex_with_progress_cancellable(&cancel_false, |_, _| {})
            .unwrap();
        assert_eq!(indexed, 1);
        let after = vault
            .search_notes(&SearchQuery {
                query: "GoodNoteAlpha".into(),
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(after.len(), 1);
    }

    #[test]
    fn merge_split_clone_assets_attachment_dedup_and_inline_tag_cleanup() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let src = vault
            .create_note(CreateNoteInput {
                body: "源笔记文字 #oldtag".into(),
                ..Default::default()
            })
            .unwrap();
        // 同名图片粘贴两次不得相互覆盖；非法文件名 `..` 必须被安全清洗
        let rel1 = vault
            .save_attachment(&src.meta.id, "image.png", b"img-bytes-1")
            .unwrap();
        let rel2 = vault
            .save_attachment(&src.meta.id, "image.png", b"img-bytes-2")
            .unwrap();
        assert_ne!(rel1, rel2);
        assert_eq!(
            std::fs::read(vault.vault_asset_abs_path(&rel1).unwrap()).unwrap(),
            b"img-bytes-1"
        );
        assert_eq!(
            std::fs::read(vault.vault_asset_abs_path(&rel2).unwrap()).unwrap(),
            b"img-bytes-2"
        );
        let safe_dot = vault.save_attachment(&src.meta.id, "..", b"dot").unwrap();
        assert!(safe_dot.starts_with(&format!("../assets/{}/img-", src.meta.id)));

        // 更新正文删除 #oldtag 并嵌入图片，验证旧正文 #tag 同步清理且手工标签保留
        let src_with_manual = vault
            .organize_note(
                &src.meta.id,
                OrganizeNoteInput {
                    tags: Some(vec!["oldtag".into(), "manual_keep".into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        let src_updated = vault
            .update_note_content(
                &src.meta.id,
                format!("源笔记新文字 #newtag\n![图]({})", rel1),
                None,
                Some(src_with_manual.meta.version),
            )
            .unwrap();
        assert!(!src_updated.meta.tags.contains(&"oldtag".to_string()));
        assert!(src_updated.meta.tags.contains(&"newtag".to_string()));
        assert!(src_updated.meta.tags.contains(&"manual_keep".to_string()));

        // 合并到 target 后彻底 purge 源笔记，验证 target 图片附件依然完整存在不裂图
        let target = vault
            .create_note(CreateNoteInput {
                body: "目标笔记正文".into(),
                ..Default::default()
            })
            .unwrap();
        let merged = vault.merge_notes(&target.meta.id, &src.meta.id).unwrap();
        vault.purge_note(&src.meta.id).unwrap();
        assert!(!vault.note_assets_dir(&src.meta.id).exists());
        let target_refs = storage::extract_referenced_assets(&merged.body);
        assert_eq!(target_refs.len(), 1);
        let merged_img_rel = target_refs.into_iter().next().unwrap();
        assert!(merged_img_rel.starts_with(&format!("assets/{}/", target.meta.id)));
        assert_eq!(
            std::fs::read(vault.vault_asset_abs_path(&merged_img_rel).unwrap()).unwrap(),
            b"img-bytes-1"
        );

        // 拆分卡片后 purge 原卡，验证拆出新卡的图片附件同样独立存在
        let (first, second) = vault
            .split_note(
                &merged.meta.id,
                "前半段".into(),
                format!("后半段 ![图](../{})", merged_img_rel),
            )
            .unwrap();
        vault.trash_note(&first.meta.id).unwrap();
        vault.purge_note(&first.meta.id).unwrap();
        let second_refs = storage::extract_referenced_assets(&second.body);
        assert_eq!(second_refs.len(), 1);
        let second_img_rel = second_refs.into_iter().next().unwrap();
        assert!(second_img_rel.starts_with(&format!("assets/{}/", second.meta.id)));
        assert_eq!(
            std::fs::read(vault.vault_asset_abs_path(&second_img_rel).unwrap()).unwrap(),
            b"img-bytes-1"
        );
    }

    #[test]
    fn incremental_vec_changelog_syncs_across_separate_caches() {
        let dir = tempdir().unwrap();
        let v1 = Vault::init(dir.path()).unwrap();
        let n1 = v1
            .create_note(CreateNoteInput {
                body: "跨进程增量向量同步测试文档 QuantumCacheA".into(),
                ..Default::default()
            })
            .unwrap();

        // 独立缓存的只读连接先加载一次
        let ro_cache = new_shared_vector_cache();
        let ro_db = IndexDb::open_read_only(&v1.index_db_path(), std::sync::Arc::clone(&ro_cache))
            .unwrap();
        let emb = LocalLexicalEmbedder::default();
        ro_db.ensure_vector_cache_loaded(emb.model_id()).unwrap();
        assert_eq!(ro_cache.read().unwrap().ids.len(), 1);

        // v1 新增一条并删除 n1，ro_db 应通过 vec_changelog O(Δ) 增量同步而无需全表重置
        let n2 = v1
            .create_note(CreateNoteInput {
                body: "新增的第二篇文档 QuantumCacheB".into(),
                ..Default::default()
            })
            .unwrap();
        v1.trash_note(&n1.meta.id).unwrap();

        ro_db.ensure_vector_cache_loaded(emb.model_id()).unwrap();
        let guard = ro_cache.read().unwrap();
        assert_eq!(guard.ids, vec![n2.meta.id]);
    }

    #[test]
    fn search_notes_filters_uncategorized_only() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let uncategorized = vault
            .create_note(CreateNoteInput {
                body: "共同关键词 UncatMarker 未归类卡片".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(uncategorized.meta.topics.is_empty());

        let categorized = vault
            .create_note(CreateNoteInput {
                body: "共同关键词 UncatMarker 已归类卡片".into(),
                topics: Some(vec!["工作".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(categorized.meta.topics, vec!["工作".to_string()]);

        // 空关键词 + uncategorized_only
        let empty_hits = vault
            .search_notes(&SearchQuery {
                query: String::new(),
                uncategorized_only: true,
                mode: SearchMode::Keyword,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(empty_hits.len(), 1);
        assert_eq!(empty_hits[0].note.id, uncategorized.meta.id);

        // 关键词 + 混合检索 + uncategorized_only
        let query_hits = vault
            .search_notes(&SearchQuery {
                query: "UncatMarker".into(),
                uncategorized_only: true,
                mode: SearchMode::Hybrid,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(query_hits.len(), 1);
        assert_eq!(query_hits[0].note.id, uncategorized.meta.id);
        assert_ne!(query_hits[0].note.id, categorized.meta.id);
    }
}
