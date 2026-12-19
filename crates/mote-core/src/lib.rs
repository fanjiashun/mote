pub mod config;
pub mod docx;
pub mod docx_template;
pub mod embedder;
pub mod error;
pub mod frontmatter;
pub mod history;
pub mod import;
pub mod index;
pub mod learning;
pub mod llm;
pub mod local_asr;
pub mod local_embed;
pub mod model;
pub mod organize;
pub mod query_parser;
pub mod storage;
pub mod styles;
pub mod templates;
pub mod tokenizer;
pub mod vault;
pub mod watcher;

pub use config::{
    config_file_path, default_vault_path, merge_hotwords, models_cache_dir, resolve_vault_path,
    AsrPreset, EmbeddingPreset, GlobalConfig, ThemeMode, WritingStyle,
};
pub use docx::{
    extract_docx_content_from_bytes, extract_docx_content_from_path, extract_docx_text_from_path,
    extract_markdown_from_docx_xml, render_markdown_to_docx, render_markdown_to_docx_with_chrome,
    sanitize_docx_filename, ExtractedDocxContent,
};
pub use docx_template::{
    analyze_docx_template_bytes, build_docx_slot_alignment_prompt,
    build_markdown_structure_from_docx_layout, fill_docx_template_from_markdown,
    sanitize_docx_master_bytes, DocxCellLayout, DocxCellRole, DocxDynamicTableGroup,
    DocxRowKind, DocxRowLayout, DocxTableLayout, DocxTemplateLayout,
};
pub use embedder::{Embedder, LocalLexicalEmbedder};
pub use error::{MoteError, Result};
pub use history::{
    close_note_session_with_conn, compute_char_delta, get_revision_detail, history_db_path,
    list_note_revisions, list_recent_revisions, purge_note_history_with_conn,
    record_revision_with_conn, HistoryRecorder, NoteRevisionDetail, NoteRevisionSummary,
    RecordRevisionInput, RevisionSource, MAX_REVISIONS_PER_NOTE, SESSION_MERGE_WINDOW_SECS,
};
pub use import::ExtractedDirClues;
pub use index::{
    new_shared_vector_cache, AuditNoteRow, IndexDb, NoteTopicBatchUpdate, SharedVectorCache,
    VectorMatrixCache,
};
pub use learning::{
    build_learned_preferences_prompt, clear_learned_preferences, confirm_learned_preference,
    delete_learned_preference, extract_comparable_document, has_meaningful_edit,
    learn_from_exported_document, list_learned_preferences, load_draft_snapshot,
    purge_draft_snapshot, save_draft_snapshot, DraftSnapshot, LearnedPreference, LearningOutcome,
    PreferenceCategory, PreferenceStatus, AUTO_PROMOTE_MIN_HITS,
};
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
    SileroVadStream, SystemHardwareSummary, TranscribeProgressUpdate, VadConfig, VadSegment,
    TRANSCRIBE_CANCELLED_MARKER,
};
pub use local_embed::{
    ActiveEmbeddingStatus, IdleManagedEmbedder, LocalModelManager, LocalModelPresetInfo,
    ModelDownloadProgress, ModelFileSpec, ModelPresetsSnapshot,
};
pub use model::{
    collect_required_topics, effective_topic_source, ApplyAuditNoteChange, ApplyAuditResult,
    AskCitation, AskNotesResponse, AudioTrack, AuditChangeKind, ClassificationAuditProgress,
    ClassificationAuditReport, ClassificationAuditSummary, ClassificationRules, CreateNoteInput,
    DirTopicMode, GcReport, ImportOptions, ImportReport, KeywordRuleMode, ListNotesFilter,
    MarkStreamSourceResult, MatchKind, Note, NoteClassificationChange, NoteKind, NoteMeta,
    NoteSummary, OrganizeNoteInput, ReclusterMapping, ReclusterProgress, ReclusterReport,
    RecordingMeta, RelatedNote, RelatedNotesResult, SavedAttachment, SearchHit, SearchMode,
    SearchQuery, StreamCard, StreamExplorerData, StreamExplorerNode, StreamMergeProposal,
    StreamPage, StreamQuery, TaxonomyOverview, TimelineElevationPoint, TimelineMonth, TitleSource,
    TopicInfo, TopicKeywordRule, TopicSource, TranscriptSegment, UndoAuditResult,
};
pub use organize::infer_note_kind;
pub use query_parser::{parse_natural_query, ParsedNaturalQuery};
pub use storage::release_unused_heap_memory;
pub use styles::{
    builtin_writing_styles, delete_writing_style, format_writing_style_directive,
    is_builtin_style_id, list_writing_styles, reset_builtin_writing_style, resolve_writing_style,
    save_writing_style, SaveWritingStyleInput, WritingStyleItem, DEFAULT_STYLE_ID,
};
pub use templates::{
    apply_summary_to_body, build_meeting_summary_messages, build_summary_messages,
    build_summary_messages_with_meta, build_summary_messages_with_options, delete_template,
    distill_template_from_sample, distill_template_from_sample_full,
    distill_template_from_sample_with_chrome, distill_template_heuristic, ensure_builtin_templates,
    extract_user_notes_without_summary, format_segments_for_prompt,
    generate_meeting_summary_streaming, generate_meeting_summary_streaming_with_meta,
    generate_meeting_summary_streaming_with_options, get_template, list_templates,
    load_template_docx_master, reset_builtin_template, save_template, split_transcript_chunks,
    strip_transcript_timestamps, DistilledTemplateDraft, DocumentGenerationOptions,
    MeetingTemplate, SaveTemplateInput, SummaryApplyMode, SUMMARY_END_MARKER, SUMMARY_START_MARKER,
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

        // 新建散乱主题笔记，测试无损改流/合并别名（替代已下线的旧版全量重洗）
        let n3 = vault
            .create_note(CreateNoteInput {
                body: "研究产品极简交互".into(),
                topics: Some(vec!["产品想法".into()]),
                ..Default::default()
            })
            .unwrap();

        let renamed = vault.rename_stream("产品想法", "产品设计").unwrap();
        assert_eq!(renamed, 1);
        assert_eq!(
            vault.get_note(&n3.meta.id).unwrap().meta.topics,
            vec!["产品设计"]
        );
        // 锁定笔记不受影响
        assert_eq!(
            vault.get_note(&n1.meta.id).unwrap().meta.topics,
            vec!["系统架构"]
        );

        // 关联旧笔记推荐
        let related = vault.related_notes(&n1.meta.id, 5).unwrap();
        assert!(!related.is_empty());
        assert_eq!(related[0].note.id, n2.meta.id);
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
    fn obsidian_import_flattens_dirs_rewrites_assets_and_preserves_timestamps() {
        let vault_dir = tempdir().unwrap();
        let obs = tempdir().unwrap();

        // 1. 隐藏目录与空文件（应全部跳过）
        std::fs::create_dir_all(obs.path().join(".obsidian")).unwrap();
        std::fs::write(obs.path().join(".obsidian/ignore.md"), "should be skipped").unwrap();
        std::fs::write(obs.path().join("空白.md"), "   \n\t ").unwrap();

        // 2. 附件：全局 Attachment + 同名冲突图片 dup.jpg 位于两个子目录
        std::fs::create_dir_all(obs.path().join("Attachment")).unwrap();
        std::fs::write(obs.path().join("Attachment/pic.png"), b"global-png").unwrap();

        std::fs::create_dir_all(obs.path().join("AI漫剧/边防旧事/场景/assets/17")).unwrap();
        std::fs::create_dir_all(obs.path().join("AI漫剧/边防旧事/场景/assets/19")).unwrap();
        std::fs::write(
            obs.path().join("AI漫剧/边防旧事/场景/assets/17/dup.jpg"),
            b"scene-17-bytes",
        )
        .unwrap();
        std::fs::write(
            obs.path().join("AI漫剧/边防旧事/场景/assets/19/dup.jpg"),
            b"scene-19-bytes",
        )
        .unwrap();

        // 3. 两层目录笔记：项目/深圳远邦/随手记.md（验证保留原标题 + 平铺为两个瀑布流 + 重复引用去重 + 代码块保护）
        std::fs::create_dir_all(obs.path().join("项目/深圳远邦")).unwrap();
        std::fs::write(
            obs.path().join("项目/深圳远邦/随手记.md"),
            concat!(
                "项目调研随手记\n\n",
                "![[pic.png]]\n",
                "![[pic.png|697]]\n",
                "![远端图](https://example.com/a.png)\n",
                "```md\n",
                "![[pic.png]]\n",
                "```\n"
            ),
        )
        .unwrap();

        // 4. 三层目录笔记：按完整相对路径引用同名图 dup.jpg
        std::fs::create_dir_all(obs.path().join("AI漫剧/边防旧事/场景")).unwrap();
        std::fs::write(
            obs.path().join("AI漫剧/边防旧事/场景/17-厨房.md"),
            "厨房镜头描述\n![[AI漫剧/边防旧事/场景/assets/17/dup.jpg]]\n",
        )
        .unwrap();

        let vault = Vault::init(vault_dir.path()).unwrap();
        let opts = ImportOptions {
            preserve_timestamps: true,
            resolve_obsidian_embeds: true,
            dir_topic_mode: DirTopicMode::AllLevels,
            skip_hidden: true,
            exclude_dirs: Vec::new(),
            dry_run: true,
        };

        // 先演练：不得写入任何笔记或附件
        let dry = vault.import_markdown_dir_with_options(obs.path(), &opts).unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.imported, 2);
        assert_eq!(dry.skipped, 1); // 仅空白.md，.obsidian 被遍历层直接跳过
        assert_eq!(dry.copied_assets, 2); // pic.png 去重算 1 个 + dup.jpg 算 1 个
        assert!(dry.missing_assets.is_empty());
        // 单流目录映射：取最具体子目录作唯一主瀑布流（项目/深圳远邦 -> 深圳远邦；AI漫剧/边防旧事/场景 -> 场景）
        assert_eq!(dry.topics_summary.get("深圳远邦"), Some(&1));
        assert_eq!(dry.topics_summary.get("场景"), Some(&1));
        assert_eq!(dry.topics_summary.get("项目"), None);
        assert!(vault.list_notes(&ListNotesFilter::default()).unwrap().is_empty());

        // 正式导入
        let mut real_opts = opts.clone();
        real_opts.dry_run = false;
        let report = vault
            .import_markdown_dir_with_options(obs.path(), &real_opts)
            .unwrap();
        assert!(!report.dry_run);
        assert_eq!(report.imported, 2);
        assert_eq!(report.copied_assets, 2);
        assert!(report.missing_assets.is_empty());

        // 校验单流目录映射：「项目/深圳远邦/随手记.md」仅归入最具体主瀑布流「深圳远邦」
        let client_notes = vault
            .list_notes(&ListNotesFilter {
                topic: Some("深圳远邦".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(client_notes.len(), 1);

        let note1 = vault.get_note(&client_notes[0].id).unwrap();
        assert_eq!(note1.meta.title, "随手记");
        assert_eq!(note1.meta.topics, vec!["深圳远邦"]);
        assert!(note1.meta.has_image);
        assert!(note1.body.contains("![pic](../assets/"));
        assert!(!note1.body.contains("|697"));
        assert!(note1.body.contains("![远端图](https://example.com/a.png)"));
        // 代码块内的 ![[pic.png]] 必须保持原样
        assert!(note1.body.contains("```md\n![[pic.png]]\n```"));

        // 校验同名冲突图 dup.jpg 精确搬运了 scene-17 那一份
        let scene_notes = vault
            .list_notes(&ListNotesFilter {
                topic: Some("场景".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(scene_notes.len(), 1);
        let note2 = vault.get_note(&scene_notes[0].id).unwrap();
        assert!(note2.meta.has_image);
        let asset_dir2 = vault.note_assets_dir(&note2.meta.id);
        let copied_bytes = std::fs::read(asset_dir2.join("dup.jpg")).unwrap();
        assert_eq!(copied_bytes, b"scene-17-bytes");

        // 校验 Mote 的孤儿附件 GC 不会误删任何刚搬运的附件
        let gc = vault.gc_assets(false).unwrap();
        assert!(gc.removed_files.is_empty());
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

        // 1. 未配置 LLM：自动走本地规则+原型增强不报错，且绝不改动 updated_at
        std::thread::sleep(std::time::Duration::from_millis(10));
        let cfg_local = GlobalConfig::default();
        let org_local = vault.ai_organize_note(&note.meta.id, &cfg_local).unwrap();
        assert_eq!(org_local.meta.title, "我的自定义标题");
        assert_eq!(org_local.meta.topics, vec!["引擎研发"]);
        assert_eq!(org_local.body, body_text);
        assert_eq!(org_local.meta.updated_at, locked.meta.updated_at);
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

        // 合并 n2 到 n1：正文合并，按单流极简原则保留 target 主瀑布流「产品设计」，原 source 流「系统架构」降级保留为 tag，n2 进回收站
        let merged = vault.merge_notes(&n1.meta.id, &n2.meta.id).unwrap();
        assert!(merged.body.contains("系统架构调研"));
        assert_eq!(merged.meta.topics, vec!["产品设计".to_string()]);
        assert!(merged.meta.tags.contains(&"系统架构".to_string()));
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
                body: "初始内容：关于并发写盘与元数据隔离的技术笔记".into(),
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
        // 推理期间正文已被用户并发改写，必须放弃基于旧正文的过时 AI 摘要与分类，绝不覆写新内容元数据
        assert_ne!(organized.meta.summary, "AI摘要");
        assert!(!organized.meta.topics.contains(&"工程实践".to_string()));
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

        // 3. 克制留白策略（short_note_fallback_mode = uncategorized）：无 LLM 且无匹配已有流时绝不造 1 篇垃圾流；
        //    而在默认 quick_notes 模式下，极短随手记直接本地秒归「随手记」
        let dir2 = tempdir().unwrap();
        let mut cfg2 = GlobalConfig::default();
        cfg2.vault_path = dir2.path().to_path_buf();
        cfg2.embedding_preset = EmbeddingPreset::LexicalOnly;
        cfg2.short_note_fallback_mode = "uncategorized".into();
        let vault2 = Vault::open_with_config(&cfg2).unwrap();
        let plain = vault2
            .create_note(CreateNoteInput {
                body: "今天研究了一下人体工学显示器支架".into(),
                ..Default::default()
            })
            .unwrap();
        let organized = vault2.ai_organize_note(&plain.meta.id, &cfg2).unwrap();
        assert!(
            organized.meta.topics.is_empty(),
            "restrained strategy should not mint 1-note noise stream without LLM"
        );
        assert!(
            !organized.meta.tags.is_empty(),
            "tags should still be extracted for high-recall search"
        );

        let mut cfg2_quick = cfg2.clone();
        cfg2_quick.short_note_fallback_mode = "quick_notes".into();
        let short_note = vault2
            .create_note(CreateNoteInput {
                body: "下午买牛奶".into(),
                ..Default::default()
            })
            .unwrap();
        let short_org = vault2
            .ai_organize_note(&short_note.meta.id, &cfg2_quick)
            .unwrap();
        assert_eq!(short_org.meta.topics, vec!["随手记"]);

        // 4. 删除瀑布流：仅剥离流标签，卡片正文与文件完好保留在全部流中
        vault2
            .organize_note(
                &plain.meta.id,
                OrganizeNoteInput {
                    topics: Some(vec!["桌面外设".into()]),
                    lock_topics: Some(true),
                    force_override_locked: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let updated_cnt = vault2.delete_stream("桌面外设").unwrap();
        assert_eq!(updated_cnt, 1);
        let after = vault2.get_note(&plain.meta.id).unwrap();
        assert!(after.meta.topics.is_empty());
        assert_eq!(after.body.trim(), "今天研究了一下人体工学显示器支架");

        // 5. 重命名瀑布流（单流极简）：无损替换归属标签并保留/合并标签来源
        let n1 = vault2
            .create_note(CreateNoteInput {
                body: "卡片 A".into(),
                topics: Some(vec!["旧主题".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        let n2 = vault2
            .create_note(CreateNoteInput {
                body: "卡片 B".into(),
                topics: Some(vec!["旧主题".into()]),
                ..Default::default()
            })
            .unwrap();
        let renamed_cnt = vault2.rename_stream("旧主题", "新主题").unwrap();
        assert_eq!(renamed_cnt, 2);
        let r1 = vault2.get_note(&n1.meta.id).unwrap();
        let r2 = vault2.get_note(&n2.meta.id).unwrap();
        assert_eq!(r1.meta.topics, vec!["新主题"]);
        assert_eq!(r1.meta.topic_sources.get("新主题"), Some(&TopicSource::Manual));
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
                topic_sources: std::collections::BTreeMap::new(),
                note_kind: NoteKind::Note,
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
    fn multi_hop_alias_resolution_is_consistent() {
        let mut store = crate::model::TaxonomyStore::default();
        store.aliases.insert("旧名A".into(), "中间名B".into());
        store.aliases.insert("中间名B".into(), "最终名C".into());

        assert_eq!(
            crate::organize::resolve_topic_alias("旧名A", &store),
            "最终名C"
        );
        assert_eq!(
            crate::organize::normalize_topics(&["旧名A".into()], &store),
            vec!["最终名C".to_string()]
        );
    }

    #[test]
    fn vec_changelog_batch_multi_note_syncs_without_pk_overwrite() {
        use std::collections::BTreeMap;

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();
        let n1 = vault
            .create_note(CreateNoteInput {
                body: "批量增量同步测试卡片一 AlphaVectorSync".into(),
                topics: Some(vec!["旧流".into()]),
                ..Default::default()
            })
            .unwrap();
        let n2 = vault
            .create_note(CreateNoteInput {
                body: "批量增量同步测试卡片二 BetaVectorSync".into(),
                topics: Some(vec!["旧流".into()]),
                ..Default::default()
            })
            .unwrap();
        let n3 = vault
            .create_note(CreateNoteInput {
                body: "批量增量同步测试卡片三 GammaVectorSync".into(),
                topics: Some(vec!["旧流".into()]),
                ..Default::default()
            })
            .unwrap();

        let ro_cache = new_shared_vector_cache();
        let ro_db =
            IndexDb::open_read_only(&vault.index_db_path(), std::sync::Arc::clone(&ro_cache))
                .unwrap();
        let emb = LocalLexicalEmbedder::default();
        ro_db.ensure_vector_cache_loaded(emb.model_id()).unwrap();
        assert_eq!(ro_cache.read().unwrap().ids.len(), 3);

        // 单事务批量更新 3 篇笔记（同 rev），验证 vec_changelog 复合主键 (rev, note_id) 不覆盖前 N-1 条
        let rw_db = IndexDb::open(&vault.index_db_path()).unwrap();
        let mut src_map = BTreeMap::new();
        src_map.insert("新流".to_string(), TopicSource::Manual);
        rw_db
            .update_notes_topics_batch(&[
                NoteTopicBatchUpdate {
                    id: n1.meta.id.clone(),
                    topics: vec!["新流".into()],
                    topic_sources: src_map.clone(),
                    topics_locked: true,
                    version: n1.meta.version + 1,
                    content_hash: "h1".into(),
                },
                NoteTopicBatchUpdate {
                    id: n2.meta.id.clone(),
                    topics: vec!["新流".into()],
                    topic_sources: src_map.clone(),
                    topics_locked: true,
                    version: n2.meta.version + 1,
                    content_hash: "h2".into(),
                },
                NoteTopicBatchUpdate {
                    id: n3.meta.id.clone(),
                    topics: vec!["新流".into()],
                    topic_sources: src_map,
                    topics_locked: true,
                    version: n3.meta.version + 1,
                    content_hash: "h3".into(),
                },
            ])
            .unwrap();

        ro_db.ensure_vector_cache_loaded(emb.model_id()).unwrap();
        let guard = ro_cache.read().unwrap();
        for id in [&n1.meta.id, &n2.meta.id, &n3.meta.id] {
            let row = guard.id_to_row[id];
            assert_eq!(guard.topics_by_row[row], vec!["新流"]);
        }
    }

    #[test]
    fn taxonomy_overview_handles_quotes_and_backslashes_in_stream_name() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();
        let special_stream = r#"AI "Agent" \ Lab"#;
        vault
            .create_note(CreateNoteInput {
                body: "测试包含双引号与反斜杠的瀑布流名称不会触发 json_extract 崩溃".into(),
                topics: Some(vec![special_stream.into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();

        let overview = vault.list_taxonomy().unwrap();
        let info = overview
            .active_topics
            .iter()
            .find(|t| t.name == special_stream)
            .expect("special stream should be listed without SQL JSON path error");
        assert!(info.has_manual_or_imported);
    }

    #[test]
    fn single_stream_explorer_and_rename_merge_streams() {
        let dir = tempdir().unwrap();
        let mut cfg = GlobalConfig::default();
        cfg.vault_path = dir.path().to_path_buf();
        cfg.embedding_preset = EmbeddingPreset::LexicalOnly;
        cfg.pinned_streams = vec!["远邦".into(), "待跟进空流".into()];
        let vault = Vault::open_with_config(&cfg).unwrap();

        let n1 = vault
            .create_note(CreateNoteInput {
                title: Some("远邦销售流程会议纪要".into()),
                body: "## 会议纪要\n讨论远邦销售流程与报价审批节点\n- [ ] 输出方案".into(),
                topics: Some(vec!["远邦".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        let n2 = vault
            .create_note(CreateNoteInput {
                title: Some("远邦销售流程二期梳理".into()),
                body: "细化远邦销售流程字段与权限校验".into(),
                topics: Some(vec!["销售流程需求".into()]),
                ..Default::default()
            })
            .unwrap();
        let n3 = vault
            .create_note(CreateNoteInput {
                title: Some("远邦日常运维巡检".into()),
                body: "远邦服务器巡检状态正常".into(),
                topics: Some(vec!["远邦".into()]),
                ..Default::default()
            })
            .unwrap();
        let _n4 = vault
            .create_note(CreateNoteInput {
                title: Some("滤芯客户需求".into()),
                body: "滤芯客户销售流程需求初稿".into(),
                topics: Some(vec!["销售流程需求".into()]),
                ..Default::default()
            })
            .unwrap();

        // 1. 瀑布流全景台聚合（无筛选：星海总览）
        let exp_all = vault.get_stream_explorer(None, &[], false, None, None).unwrap();
        assert_eq!(exp_all.total_notes, 4);
        assert_eq!(exp_all.matched_notes, 4);
        assert!(exp_all.preview_notes.is_empty());

        let yb_node = exp_all.streams.iter().find(|s| s.name == "远邦").unwrap();
        assert_eq!(yb_node.note_count, 2);
        assert_eq!(yb_node.matched_count, 2);
        assert_eq!(yb_node.todo_count, 1);
        assert_eq!(yb_node.meeting_count, 1);
        assert!(yb_node.pinned);
        assert!(!yb_node.archived);
        assert_eq!(yb_node.sparkline.len(), 6);
        assert_eq!(yb_node.sparkline.iter().sum::<u32>(), 2);

        // 置顶空流也出现在全景台
        assert!(exp_all
            .streams
            .iter()
            .any(|s| s.name == "待跟进空流" && s.pinned && s.note_count == 0));

        // 2. 方案 B 单星预览
        let exp_sel = vault
            .get_stream_explorer(None, &["远邦".into()], false, None, None)
            .unwrap();
        assert_eq!(exp_sel.selected_topics, vec!["远邦"]);
        assert_eq!(exp_sel.matched_notes, 2);
        assert_eq!(exp_sel.preview_notes.len(), 2);

        // 3. 瀑布流全景台（关键词搜索）
        let exp_q = vault.get_stream_explorer(Some("巡检"), &[], false, None, None).unwrap();
        assert!(exp_q.matched_notes >= 1);
        assert!(exp_q.preview_notes.iter().any(|p| p.id == n3.meta.id));

        // 4. 拖拽合并流（rename_stream）：把「销售流程需求」合并到「远邦」
        let merged_cnt = vault.rename_stream("销售流程需求", "远邦").unwrap();
        assert_eq!(merged_cnt, 2); // n2, n4
        let n1_after = vault.get_note(&n1.meta.id).unwrap();
        assert!(n1_after.meta.topics_locked);
        assert_eq!(n1_after.meta.topics, vec!["远邦"]);
        let n2_after = vault.get_note(&n2.meta.id).unwrap();
        assert_eq!(n2_after.meta.topics, vec!["远邦"]);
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

    #[test]
    fn note_kind_inference_frontmatter_cleanliness_and_sql_filters() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let shared_topic = Some(vec!["研发".to_string()]);

        // 1. Meeting
        let n_meeting = vault
            .create_note(CreateNoteInput {
                title: Some("研发周会纪要".into()),
                body: "参会人：全体研发\n议程：核对检索过滤 KindFilterToken 进展".into(),
                topics: shared_topic.clone(),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n_meeting.meta.note_kind, NoteKind::Meeting);

        // 2. Todo
        let n_todo = vault
            .create_note(CreateNoteInput {
                title: Some("本周待办清单".into()),
                body: "- [ ] 完成 KindFilterToken SQL 索引\n- [ ] 补齐回归测试".into(),
                topics: shared_topic.clone(),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n_todo.meta.note_kind, NoteKind::Todo);

        // 3. Reference
        let n_ref = vault
            .create_note(CreateNoteInput {
                title: Some("SQLite 参考资料".into()),
                body: "https://sqlite.org/fts5.html\n> KindFilterToken 摘录参考".into(),
                topics: shared_topic.clone(),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n_ref.meta.note_kind, NoteKind::Reference);

        // 4. Idea
        let n_idea = vault
            .create_note(CreateNoteInput {
                body: "随手想法：用 KindFilterToken 在卡片上轻展示形态图标。".into(),
                topics: shared_topic.clone(),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n_idea.meta.note_kind, NoteKind::Idea);

        // 5. Note（长普通笔记，Frontmatter 不应写出 note_kind 字段）
        let long_body = format!(
            "关于 KindFilterToken 的长篇分析与工程沉淀。{}",
            "这段正文用于验证普通长笔记归类为默认形态并且保持前导元数据完全干净。".repeat(8)
        );
        let n_note = vault
            .create_note(CreateNoteInput {
                title: Some("系统设计详述".into()),
                body: long_body,
                topics: shared_topic.clone(),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n_note.meta.note_kind, NoteKind::Note);
        let note_raw = std::fs::read_to_string(&n_note.path).unwrap();
        assert!(
            !note_raw.contains("note_kind:"),
            "default NoteKind::Note must be omitted from frontmatter, got:\n{}",
            note_raw
        );
        let meeting_raw = std::fs::read_to_string(&n_meeting.path).unwrap();
        assert!(meeting_raw.contains("note_kind: meeting"));

        // 6. list_notes 按 note_kind 过滤
        let meetings = vault
            .list_notes(&ListNotesFilter {
                note_kind: Some(NoteKind::Meeting),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(meetings.len(), 1);
        assert_eq!(meetings[0].id, n_meeting.meta.id);
        assert_eq!(meetings[0].note_kind, NoteKind::Meeting);

        // 7. list_stream 在叠加 topic 时必须从 list_stream_topic_fast 回退完整 SQL 路径并精准过滤 note_kind
        let stream_todos = vault
            .list_stream(&StreamQuery {
                topic: Some("研发".into()),
                note_kind: Some(NoteKind::Todo),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(stream_todos.total_matched, 1);
        assert_eq!(stream_todos.items.len(), 1);
        assert_eq!(stream_todos.items[0].note.id, n_todo.meta.id);
        assert_eq!(stream_todos.items[0].note.note_kind, NoteKind::Todo);

        // 8. search_notes（Keyword / Semantic / Hybrid）均精准按 note_kind 过滤
        for mode in [SearchMode::Keyword, SearchMode::Semantic, SearchMode::Hybrid] {
            let hits = vault
                .search_notes(&SearchQuery {
                    query: "KindFilterToken".into(),
                    note_kind: Some(NoteKind::Reference),
                    mode,
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(hits.len(), 1, "mode={:?}", mode);
            assert_eq!(hits[0].note.id, n_ref.meta.id);
            assert_eq!(hits[0].note.note_kind, NoteKind::Reference);
        }
    }

    #[test]
    fn recording_transcript_sets_and_resets_meeting_kind() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        // 1. 挂载录音（attach_recording）：设为 Meeting
        let n1 = vault
            .create_note(CreateNoteInput {
                body: "随手记两句".into(),
                topics: Some(vec!["远邦".into()]),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(n1.meta.note_kind, NoteKind::Idea);

        let rec1_id = "rec-20261218-090000-aa01".to_string();
        let rec1_dir = vault.note_recordings_dir(&n1.meta.id);
        std::fs::create_dir_all(&rec1_dir).unwrap();
        let audio1_rel = format!(".mote/recordings/{}/{}.m4a", n1.meta.id, rec1_id);
        let trans1_rel = format!(".mote/recordings/{}/{}.transcript.md", n1.meta.id, rec1_id);
        std::fs::write(vault.root().join(&audio1_rel), b"fake-m4a").unwrap();
        let segs1 = vec![TranscriptSegment {
            start_ms: 0,
            end_ms: 5000,
            track: AudioTrack::Other,
            text: "今天主要同步一下远邦那边的发货排期".into(),
        }];
        std::fs::write(
            vault.root().join(&trans1_rel),
            format_transcript_markdown(&segs1),
        )
        .unwrap();

        let attached1 = vault
            .attach_recording(
                &n1.meta.id,
                RecordingMeta {
                    id: rec1_id.clone(),
                    created_at: chrono::Local::now(),
                    duration_secs: 60,
                    audio_rel_path: audio1_rel,
                    transcript_rel_path: trans1_rel,
                    dual_track: false,
                    template_id: None,
                },
            )
            .unwrap();
        assert_eq!(attached1.meta.note_kind, NoteKind::Meeting);

        // 2. replace_recording_transcript 不改 version 且保持 Meeting
        let ver_before = attached1.meta.version;
        let segs2 = vec![TranscriptSegment {
            start_ms: 0,
            end_ms: 8000,
            track: AudioTrack::Me,
            text: "刚才确认了对账单数字，明天回传".into(),
        }];
        vault
            .replace_recording_transcript(&n1.meta.id, &rec1_id, &segs2)
            .unwrap();

        let reloaded = vault.get_note(&n1.meta.id).unwrap();
        assert_eq!(reloaded.meta.version, ver_before);
        assert_eq!(reloaded.meta.note_kind, NoteKind::Meeting);

        // 全量 reindex 后形态与瀑布流依然持久保留
        vault.reindex().unwrap();
        let after_reindex = vault
            .list_notes(&ListNotesFilter {
                topic: Some("远邦".into()),
                note_kind: Some(NoteKind::Meeting),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(after_reindex.len(), 1);

        // 3. 删除录音后 note_kind 按正文重算回非 Meeting
        let after_del = vault.delete_recording(&n1.meta.id, &rec1_id).unwrap();
        assert!(!after_del.meta.has_audio);
        assert_ne!(after_del.meta.note_kind, NoteKind::Meeting);
    }

    #[test]
    fn ask_notes_natural_query_decomposes_time_multi_topics_kind_and_falls_back() {
        use chrono::{Datelike, Local, LocalResult, NaiveDate, TimeZone};
        use crate::frontmatter::{parse_note_file, serialize_note_file};

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let now = Local::now();
        let (last_y, last_m) = if now.month() == 1 {
            (now.year() - 1, 12)
        } else {
            (now.year(), now.month() - 1)
        };
        let last_month_naive = NaiveDate::from_ymd_opt(last_y, last_m, 15)
            .unwrap()
            .and_hms_opt(10, 30, 0)
            .unwrap();
        let last_month_dt = match Local.from_local_datetime(&last_month_naive) {
            LocalResult::Single(dt) => dt,
            LocalResult::Ambiguous(dt, _) => dt,
            LocalResult::None => now - chrono::Duration::days(30),
        };

        // 目标笔记 A：上个月 + 销售流程需求 + 会议纪要 + 远邦导出需求（单流极简：1 个主瀑布流，多维实体在正文/tags）
        let target = vault
            .create_note(CreateNoteInput {
                title: Some("远邦需求沟通会议纪要".into()),
                body: "## 会议纪要\n与远邦讨论批量导出 Excel 报表需求，确定下周联调。".into(),
                topics: Some(vec!["销售流程需求".into()]),
                tags: Some(vec!["远邦".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(target.meta.note_kind, NoteKind::Meeting);

        // 干扰笔记 B：本月 + 销售流程需求 + 会议纪要（时间不在上个月）
        let _this_month = vault
            .create_note(CreateNoteInput {
                title: Some("远邦本月例会会议纪要".into()),
                body: "## 会议纪要\n与远邦复盘本月导出需求排期。".into(),
                topics: Some(vec!["销售流程需求".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();

        // 干扰笔记 C：上个月 + 星河科技 + 会议纪要（非销售流程需求流，且不是远邦）
        let other_stream = vault
            .create_note(CreateNoteInput {
                title: Some("星河需求会议纪要".into()),
                body: "## 会议纪要\n与星河科技确认财务导出需求接口。".into(),
                topics: Some(vec!["星河科技".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();

        // 将笔记 A 与 C 的落盘时间回拨到上个月 15 号，并重建索引模拟历史数据
        for id in [&target.meta.id, &other_stream.meta.id] {
            let path = vault.note_path(id);
            let raw = std::fs::read_to_string(&path).unwrap();
            let (meta_opt, body) = parse_note_file(&raw).unwrap();
            let mut meta = meta_opt.expect("expected note frontmatter");
            meta.created_at = last_month_dt;
            meta.updated_at = last_month_dt;
            let serialized = serialize_note_file(&meta, &body).unwrap();
            std::fs::write(&path, serialized).unwrap();
        }
        vault.reindex().unwrap();

        let cfg = GlobalConfig::default();

        // 1. 自然语言单流拆解：提取最长匹配的 1 个主瀑布流「销售流程需求」+ 会议形态，其余词留在 semantic_query
        let resp = vault
            .ask_notes("上个月和远邦开会提的销售流程需求导出需求", 5, &cfg)
            .unwrap();
        let parsed = resp
            .parsed_query
            .as_ref()
            .expect("expected parsed_query metadata");
        assert_eq!(parsed.topics, vec!["销售流程需求"]);
        assert_eq!(parsed.note_kind_hint.as_deref(), Some("meeting"));
        assert_eq!(parsed.time_label.as_deref(), Some("上个月"));
        assert!(parsed.semantic_query.contains("远邦"));
        assert!(parsed.semantic_query.contains("导出需求"));
        assert_eq!(resp.citations.len(), 1);
        assert_eq!(resp.citations[0].note_id, target.meta.id);

        // 2. 结构化条件无命中时自动降级兜底
        let fallback_resp = vault
            .ask_notes("去年和远邦开会提的导出需求", 5, &cfg)
            .unwrap();
        let fallback_parsed = fallback_resp
            .parsed_query
            .as_ref()
            .expect("expected parsed_query on fallback");
        assert_eq!(fallback_parsed.time_label.as_deref(), Some("去年"));
        assert!(
            !fallback_resp.citations.is_empty(),
            "fallback hybrid search should return related notes when strict filter matches nothing"
        );
    }

    #[test]
    fn recording_deterministically_attaches_meeting_topic_and_respects_lock() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let make_rec = |id: &str| RecordingMeta {
            id: id.to_string(),
            created_at: chrono::Local::now(),
            duration_secs: 60,
            audio_rel_path: format!(".mote/recordings/n/{}.m4a", id),
            transcript_rel_path: format!(".mote/recordings/n/{}.transcript.md", id),
            dual_track: false,
            template_id: None,
        };

        // 1. 空白未归流笔记挂载录音 -> 单流兜底归入「会议纪要」
        let n_blank = vault
            .create_note(CreateNoteInput {
                title: Some("周会录音".into()),
                body: "讨论本周排期与交付进展".into(),
                ..Default::default()
            })
            .unwrap();
        let blank_attach = vault
            .attach_recording(&n_blank.meta.id, make_rec("rec-20261218-100000-0001"))
            .unwrap();
        assert!(blank_attach.meta.has_audio);
        assert_eq!(blank_attach.meta.note_kind, NoteKind::Meeting);
        assert_eq!(blank_attach.meta.topics, vec!["会议纪要"]);

        // 2. 已有主瀑布流的笔记挂载录音 -> 单流极简原则：不强插第二个流，ai_organize_note 也严格单流
        let n_proj = vault
            .create_note(CreateNoteInput {
                title: Some("项目录音测试".into()),
                body: "与远邦客户沟通交付进度".into(),
                topics: Some(vec!["远邦".into()]),
                ..Default::default()
            })
            .unwrap();
        let after_attach = vault
            .attach_recording(&n_proj.meta.id, make_rec("rec-20261218-100000-0002"))
            .unwrap();
        assert!(after_attach.meta.has_audio);
        assert_eq!(after_attach.meta.note_kind, NoteKind::Meeting);
        assert_eq!(after_attach.meta.topics, vec!["远邦"]);

        let cfg = GlobalConfig::default();
        let after_ai = vault.ai_organize_note(&n_proj.meta.id, &cfg).unwrap();
        assert!(after_ai.meta.topics.len() <= 1);

        // 3. 已锁定的笔记 -> attach_recording 与 ai_organize_note 均绝不改动 topics
        let n_locked = vault
            .create_note(CreateNoteInput {
                title: Some("锁定录音测试".into()),
                body: "锁定笔记里的录音".into(),
                topics: Some(vec!["个人随想".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        let locked_after_attach = vault
            .attach_recording(&n_locked.meta.id, make_rec("rec-20261218-100001-0003"))
            .unwrap();
        assert!(locked_after_attach.meta.topics_locked);
        assert_eq!(locked_after_attach.meta.topics, vec!["个人随想"]);

        let locked_after_ai = vault.ai_organize_note(&n_locked.meta.id, &cfg).unwrap();
        assert_eq!(locked_after_ai.meta.topics, vec!["个人随想"]);
    }

    #[test]
    fn search_soft_topics_recalls_untagged_notes_after_exact_hits() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        // 精确命中：同时打了「远邦」且正文含「报价单」
        let n_exact = vault
            .create_note(CreateNoteInput {
                title: Some("远邦报价单评审".into()),
                body: "远邦一季度报价单审批通过".into(),
                topics: Some(vec!["远邦".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();

        // 漏打标签：正文含「远邦」和「报价单」，但 topics 漏掉了「远邦」
        let n_soft = vault
            .create_note(CreateNoteInput {
                title: Some("客户沟通速记".into()),
                body: "昨天和远邦讨论了新的报价单阶梯方案".into(),
                topics: Some(vec!["日常随记".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();

        // 回收站笔记：即使包含关键词也绝不能被软召回
        let n_trash = vault
            .create_note(CreateNoteInput {
                title: Some("作废报价单".into()),
                body: "远邦旧版报价单已废弃".into(),
                topics: Some(vec!["日常随记".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        vault.trash_note(&n_trash.meta.id).unwrap();

        // 1. 严格模式（默认 soft_topics = false）只返回精确命中
        let strict_hits = vault
            .search_notes(&SearchQuery {
                query: "报价单".into(),
                topics: vec!["远邦".into()],
                mode: SearchMode::Hybrid,
                soft_topics: false,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(strict_hits.len(), 1);
        assert_eq!(strict_hits[0].note.id, n_exact.meta.id);
        assert!(!strict_hits[0].soft_matched);

        // 2. 软排序模式（soft_topics = true）：精确命中排前（soft_matched=false），漏标笔记排后（soft_matched=true）
        let soft_hits = vault
            .search_notes(&SearchQuery {
                query: "报价单".into(),
                topics: vec!["远邦".into()],
                mode: SearchMode::Hybrid,
                soft_topics: true,
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(soft_hits.len(), 2);
        assert_eq!(soft_hits[0].note.id, n_exact.meta.id);
        assert!(!soft_hits[0].soft_matched);
        assert_eq!(soft_hits[1].note.id, n_soft.meta.id);
        assert!(soft_hits[1].soft_matched);
        assert!(!soft_hits.iter().any(|h| h.note.id == n_trash.meta.id));

        // 3. 空关键词 + soft_topics = true：用目标流名作为软查询词召回漏标笔记
        let empty_q_soft = vault
            .search_notes(&SearchQuery {
                query: "".into(),
                topics: vec!["远邦".into()],
                mode: SearchMode::Hybrid,
                soft_topics: true,
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert!(empty_q_soft.len() >= 2);
        assert_eq!(empty_q_soft[0].note.id, n_exact.meta.id);
        assert!(!empty_q_soft[0].soft_matched);
        let soft_entry = empty_q_soft
            .iter()
            .find(|h| h.note.id == n_soft.meta.id)
            .expect("漏打标签的远邦笔记应被软召回");
        assert!(soft_entry.soft_matched);
    }

    #[test]
    fn stream_explorer_supports_time_range_elevation_and_related_fallback() {
        use chrono::{Local, LocalResult, NaiveDate, TimeZone};

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let make_dt = |y: i32, m: u32, d: u32| {
            let naive = NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .and_hms_opt(10, 30, 0)
                .unwrap();
            match Local.from_local_datetime(&naive) {
                LocalResult::Single(dt) => dt,
                LocalResult::Ambiguous(a, _) => a,
                LocalResult::None => Local::now(),
            }
        };

        let write_dated_note = |id: &str, title: &str, body: &str, topics: Vec<&str>, y, m, d| {
            let dt = make_dt(y, m, d);
            let meta = NoteMeta {
                id: id.to_string(),
                title: title.to_string(),
                title_source: TitleSource::User,
                created_at: dt,
                updated_at: dt,
                deleted_at: None,
                version: 1,
                topics: topics.into_iter().map(String::from).collect(),
                topics_locked: true,
                topic_sources: std::collections::BTreeMap::new(),
                note_kind: NoteKind::Note,
                tags: Vec::new(),
                summary: title.to_string(),
                has_image: false,
                has_code: false,
                has_todo: false,
                has_link: false,
                has_audio: false,
                recordings: Vec::new(),
            };
            let raw = crate::frontmatter::serialize_note_file(&meta, body).unwrap();
            let path = vault.notes_dir().join(format!("{}.md", id));
            crate::storage::write_atomic(&path, raw.as_bytes()).unwrap();
        };

        // 2026-01：1 篇精确命中「远邦 + 交付」
        write_dated_note(
            "20260110-103000-aa01",
            "远邦一月交付启动",
            "远邦项目一月交付排期与里程碑",
            vec!["远邦", "交付"],
            2026,
            1,
            10,
        );
        // 2026-02：1 篇精确命中「远邦 + 交付」，1 篇漏标但正文中明确写「远邦 交付」的兜底候选
        write_dated_note(
            "20260215-103000-aa02",
            "远邦二月交付复盘",
            "远邦二月交付风险与验收清单",
            vec!["远邦", "交付"],
            2026,
            2,
            15,
        );
        write_dated_note(
            "20260220-103000-aa03",
            "二月客户沟通记录",
            "今天和远邦客户确认了二月交付验收标准",
            vec!["日常随记"],
            2026,
            2,
            20,
        );
        // 2026-03：1 篇「架构」笔记
        write_dated_note(
            "20260305-103000-aa04",
            "索引架构优化",
            "SQLite WAL 与 FTS5 性能基准",
            vec!["架构"],
            2026,
            3,
            5,
        );

        vault.reindex().unwrap();

        // 1. 无筛选：验证 timeline_elevation 按月升序累加 & first_seen_at
        let exp_all = vault
            .get_stream_explorer(None, &[], true, None, None)
            .unwrap();
        assert_eq!(exp_all.total_notes, 4);
        assert_eq!(exp_all.timeline_elevation.len(), 3);
        assert_eq!(exp_all.timeline_elevation[0].label, "2026.01");
        assert_eq!(exp_all.timeline_elevation[0].start_date, "2026-01-01");
        assert_eq!(exp_all.timeline_elevation[0].end_date, "2026-01-31");
        assert_eq!(exp_all.timeline_elevation[0].new_count, 1);
        assert_eq!(exp_all.timeline_elevation[0].cumulative_count, 1);

        assert_eq!(exp_all.timeline_elevation[1].label, "2026.02");
        assert_eq!(exp_all.timeline_elevation[1].end_date, "2026-02-28");
        assert_eq!(exp_all.timeline_elevation[1].new_count, 2);
        assert_eq!(exp_all.timeline_elevation[1].cumulative_count, 3);

        assert_eq!(exp_all.timeline_elevation[2].label, "2026.03");
        assert_eq!(exp_all.timeline_elevation[2].new_count, 1);
        assert_eq!(exp_all.timeline_elevation[2].cumulative_count, 4);

        let yb = exp_all.streams.iter().find(|s| s.name == "远邦").unwrap();
        assert!(yb
            .first_seen_at
            .as_deref()
            .unwrap_or("")
            .starts_with("2026-01-10"));

        // 2. 选中单星「远邦」并限定 2026-02 时间区间：
        //    matched_notes 应只含 2 月精确命中 aa02，related_notes 应兜底召回 2 月漏标笔记 aa03 且不含 1 月的 aa01
        let exp_feb = vault
            .get_stream_explorer(
                None,
                &["远邦".into()],
                true,
                Some("2026-02-01"),
                Some("2026-02-28"),
            )
            .unwrap();
        assert_eq!(exp_feb.matched_notes, 1);
        assert_eq!(exp_feb.preview_notes.len(), 1);
        assert_eq!(exp_feb.preview_notes[0].id, "20260215-103000-aa02");
        assert!(exp_feb
            .related_notes
            .iter()
            .any(|n| n.id == "20260220-103000-aa03"));
        assert!(!exp_feb
            .related_notes
            .iter()
            .any(|n| n.id == "20260215-103000-aa02" || n.id == "20260110-103000-aa01"));
        assert!(exp_feb.related_notes.len() <= 8);
        // 时间区间过滤下 timeline_elevation 仍返回全库真实月度走势
        assert_eq!(exp_feb.timeline_elevation.len(), 3);
    }

    #[test]
    fn word_boundary_stream_match_prevents_ai_email_false_positive() {
        let dir = tempdir().unwrap();
        let mut cfg = GlobalConfig::default();
        cfg.vault_path = dir.path().to_path_buf();
        cfg.embedding_preset = EmbeddingPreset::LexicalOnly;
        cfg.pinned_streams = vec!["AI".into(), "Go".into()];

        let vault = Vault::open_with_config(&cfg).unwrap();
        // email / detail / Google / good 绝不能触发 AI / Go 瀑布流误匹配
        let false_pos = vault
            .create_note(CreateNoteInput {
                body: "Check email detail on Google and have a good weekend".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(
            !false_pos.meta.topics.contains(&"AI".to_string())
                && !false_pos.meta.topics.contains(&"Go".to_string()),
            "ASCII short stream names must respect word boundaries, got {:?}",
            false_pos.meta.topics
        );

        // 真正独立出现词 AI 的笔记应精准命中
        let true_pos = vault
            .create_note(CreateNoteInput {
                body: "Today we reviewed our AI agent roadmap and evaluation metrics".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(
            true_pos.meta.topics.contains(&"AI".to_string()),
            "standalone AI token should match AI stream, got {:?}",
            true_pos.meta.topics
        );
    }

    #[test]
    fn organize_note_clear_topics_unlocks_and_records_negative_correction_and_keywords() {
        let dir = tempdir().unwrap();
        let mut cfg = GlobalConfig::default();
        cfg.vault_path = dir.path().to_path_buf();
        cfg.embedding_preset = EmbeddingPreset::LexicalOnly;

        let vault = Vault::open_with_config(&cfg).unwrap();
        let created = vault
            .create_note(CreateNoteInput {
                title: Some("季度财报复盘".into()),
                body: "梳理现金流、毛利率与应收账款周转天数，复盘利润率变化".into(),
                topics: Some(vec!["做菜".into()]),
                ..Default::default()
            })
            .unwrap();

        // 1. 人工纠偏从「做菜」改为「财务分析」并锁定：应同时沉淀负样本 removed_topics 与正向 topic_keywords
        let fixed = vault
            .organize_note(
                &created.meta.id,
                OrganizeNoteInput {
                    topics: Some(vec!["财务分析".into()]),
                    lock_topics: Some(true),
                    force_override_locked: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(fixed.meta.topics, vec!["财务分析"]);
        assert!(fixed.meta.topics_locked);

        let store = crate::organize::load_taxonomy_store(&vault.taxonomy_path()).unwrap();
        let corr = store
            .corrections
            .iter()
            .find(|c| c.note_id == created.meta.id)
            .expect("correction should be recorded");
        assert_eq!(corr.topics, vec!["财务分析"]);
        assert_eq!(corr.removed_topics, vec!["做菜"]);
        assert!(
            store
                .topic_keywords
                .get("财务分析")
                .map(|kws| !kws.is_empty())
                .unwrap_or(false),
            "topic_keywords should be automatically populated from corrections"
        );

        // 2. 删光错分类时即便传入 lock_topics=Some(true)，也必须自动解锁，绝不锁死为空分类
        let cleared = vault
            .organize_note(
                &created.meta.id,
                OrganizeNoteInput {
                    topics: Some(vec![]),
                    lock_topics: Some(true),
                    force_override_locked: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(cleared.meta.topics.is_empty());
        assert!(
            !cleared.meta.topics_locked,
            "clearing topics must unlock note instead of permanently locking it as uncategorized"
        );
    }

    #[test]
    fn classification_audit_keeps_healthy_fixes_misplaced_removes_noise_secondary_and_supports_undo()
    {
        let dir = tempdir().unwrap();
        let mut cfg = GlobalConfig::default();
        cfg.vault_path = dir.path().to_path_buf();
        cfg.embedding_preset = EmbeddingPreset::LexicalOnly;
        cfg.auto_organize_enabled = false;

        let vault = Vault::open_with_config(&cfg).unwrap();

        // 1. 4 篇健康的「金融投资」老笔记（第 1 篇锁定）
        let mut fin_ids = Vec::new();
        for i in 0..4 {
            let n = vault
                .create_note(CreateNoteInput {
                    title: Some(format!("股票估值与财报现金流分析 {}", i)),
                    body: format!(
                        "复盘财报净利润、股息率、资产负债表与股票估值模型，评估长期投资组合风险 {}",
                        i
                    ),
                    topics: Some(vec!["金融投资".into()]),
                    lock_topics: i == 0,
                    ..Default::default()
                })
                .unwrap();
            fin_ids.push(n.meta.id);
        }

        // 2. 4 篇健康的「美食烹饪」老笔记
        let mut cook_ids = Vec::new();
        for i in 0..4 {
            let n = vault
                .create_note(CreateNoteInput {
                    title: Some(format!("红烧排骨火候与炖煮食谱 {}", i)),
                    body: format!(
                        "焯水去腥后冰糖炒糖色，加入生抽老抽八角桂皮小火慢炖四十分钟收汁，记录厨房调味食谱 {}",
                        i
                    ),
                    topics: Some(vec!["美食烹饪".into()]),
                    lock_topics: false,
                    ..Default::default()
                })
                .unwrap();
            cook_ids.push(n.meta.id);
        }

        // 3. 3 篇跨领域单标签客户流「远邦」（技术/合同/报价语义跨度极大，但正文均明确提及「远邦」）
        let mut yb_ids = Vec::new();
        for (title, body) in [
            ("远邦接口联调记录", "今天与远邦研发团队排查 Webhook 签名超时问题"),
            ("远邦年度框架合同条款", "法务审核远邦年度服务合同付款节点与违约金"),
            ("远邦三期硬件采购报价", "整理远邦三期机柜与服务器硬件采购清单报价"),
        ] {
            let n = vault
                .create_note(CreateNoteInput {
                    title: Some(title.into()),
                    body: body.into(),
                    topics: Some(vec!["远邦".into()]),
                    lock_topics: false,
                    ..Default::default()
                })
                .unwrap();
            yb_ids.push(n.meta.id);
        }

        // 4. 历史遗留双流老笔记：通过直接落盘模拟旧版本遗留的双流 ["金融投资", "美食烹饪"]，检验体检单流收敛与撤销
        let noise_secondary = vault
            .create_note(CreateNoteInput {
                title: Some("财报股息率与估值复盘".into()),
                body: "核对年度财报净利润、股息率与股票估值安全边际，更新资产负债表跟踪".into(),
                topics: Some(vec!["金融投资".into()]),
                lock_topics: false,
                ..Default::default()
            })
            .unwrap();
        {
            use crate::frontmatter::{parse_note_file, serialize_note_file};
            let p = vault.note_path(&noise_secondary.meta.id);
            let raw = std::fs::read_to_string(&p).unwrap();
            let (meta_opt, body) = parse_note_file(&raw).unwrap();
            let mut m = meta_opt.unwrap();
            m.topics = vec!["金融投资".into(), "美食烹饪".into()];
            m.topic_sources.insert("美食烹饪".into(), TopicSource::Ai);
            std::fs::write(&p, serialize_note_file(&m, &body).unwrap()).unwrap();
            vault.reindex().unwrap();
        }

        // 5. 单流孤立错配老笔记：纯金融内容被误贴到「美食烹饪」
        let misplaced_single = vault
            .create_note(CreateNoteInput {
                title: Some("长期投资组合资产负债表分析".into()),
                body: "分析股票估值、财报净利润与股息率回报，调整长期投资组合仓位".into(),
                topics: Some(vec!["美食烹饪".into()]),
                lock_topics: false,
                ..Default::default()
            })
            .unwrap();

        // 6. 格式同义分裂笔记：「金融 投资」（带空格）
        let format_dup = vault
            .create_note(CreateNoteInput {
                title: Some("季度估值与股息率备忘".into()),
                body: "跟踪股票估值与财报净利润变化，评估长期投资组合".into(),
                topics: Some(vec!["金融 投资".into()]),
                lock_topics: false,
                ..Default::default()
            })
            .unwrap();

        // 7. 未分类老笔记：纯美食烹饪内容
        let uncategorized = vault
            .create_note(CreateNoteInput {
                title: Some("红烧肉炒糖色炖煮心得".into()),
                body: "焯水后冰糖炒糖色，加入生抽老抽八角桂皮小火慢炖收汁的厨房调味食谱".into(),
                topics: Some(vec![]),
                lock_topics: false,
                ..Default::default()
            })
            .unwrap();

        // 执行纯只读分类体检
        let report = vault
            .audit_classification_with_progress(&cfg, |_| {})
            .unwrap();

        // 校验纯只读：未应用前磁盘零变动
        assert_eq!(
            vault.get_note(&misplaced_single.meta.id).unwrap().meta.topics,
            vec!["美食烹饪"]
        );

        let change_map: std::collections::HashMap<&str, &NoteClassificationChange> = report
            .changes
            .iter()
            .map(|c| (c.note_id.as_str(), c))
            .collect();

        // 健康老流（金融投资、美食烹饪、跨领域客户流远邦）必须 100% 保持不动！
        for id in fin_ids.iter().chain(cook_ids.iter()).chain(yb_ids.iter()) {
            assert!(
                !change_map.contains_key(id.as_str()),
                "healthy old note {} should stay untouched, got {:?}",
                id,
                change_map.get(id.as_str())
            );
        }

        // 多流错贴副标签应精准摘除「美食烹饪」，保留「金融投资」
        let ch_noise = change_map
            .get(noise_secondary.meta.id.as_str())
            .expect("misplaced secondary tag should be detected");
        assert_eq!(ch_noise.change_kind, AuditChangeKind::RemoveNoiseTag);
        assert_eq!(ch_noise.new_topics, vec!["金融投资"]);

        // 单流孤立错配应精准纠正为「金融投资」
        let ch_mis = change_map
            .get(misplaced_single.meta.id.as_str())
            .expect("misplaced single-topic note should be detected");
        assert_eq!(ch_mis.change_kind, AuditChangeKind::FixMisplaced);
        assert_eq!(ch_mis.new_topics, vec!["金融投资"]);

        // 格式同义流应检出合并建议
        assert!(
            report
                .stream_merges
                .iter()
                .any(|m| m.from_topics.contains(&"金融 投资".to_string())
                    && m.target_topic == "金融投资"),
            "canonical duplicate stream should be proposed for merge"
        );
        let ch_dup = change_map
            .get(format_dup.meta.id.as_str())
            .expect("canonical duplicate note should be updated");
        assert_eq!(ch_dup.new_topics, vec!["金融投资"]);

        // 未分类烹饪笔记应精准归入「美食烹饪」
        let ch_uncat = change_map
            .get(uncategorized.meta.id.as_str())
            .expect("uncategorized note should be assigned");
        assert_eq!(ch_uncat.change_kind, AuditChangeKind::AssignUncategorized);
        assert_eq!(ch_uncat.new_topics, vec!["美食烹饪"]);

        // 应用账单
        let apply_items: Vec<ApplyAuditNoteChange> = report
            .changes
            .iter()
            .map(|c| ApplyAuditNoteChange {
                note_id: c.note_id.clone(),
                old_topics: c.old_topics.clone(),
                new_topics: c.new_topics.clone(),
            })
            .collect();
        let applied = vault
            .apply_classification_audit(&report.audit_id, &apply_items, &report.stream_merges)
            .unwrap();
        assert_eq!(applied.updated_notes, 4);
        assert!(applied.can_undo);
        assert_eq!(
            vault.get_note(&misplaced_single.meta.id).unwrap().meta.topics,
            vec!["金融投资"]
        );
        assert_eq!(
            vault.get_note(&noise_secondary.meta.id).unwrap().meta.topics,
            vec!["金融投资"]
        );
        assert_eq!(
            vault.get_note(&uncategorized.meta.id).unwrap().meta.topics,
            vec!["美食烹饪"]
        );

        // 一键无损撤销：4 篇全部精准恢复原分类
        let undone = vault.undo_classification_audit(&report.audit_id).unwrap();
        assert_eq!(undone.restored_notes, 4);
        assert_eq!(
            vault.get_note(&misplaced_single.meta.id).unwrap().meta.topics,
            vec!["美食烹饪"]
        );
        assert_eq!(
            vault.get_note(&noise_secondary.meta.id).unwrap().meta.topics,
            vec!["金融投资", "美食烹饪"]
        );
        assert!(vault.get_note(&uncategorized.meta.id).unwrap().meta.topics.is_empty());
    }

    #[test]
    fn audit_protects_single_project_stream_and_recovers_cross_stream_entity() {
        use crate::organize::extract_stream_core_entity;

        assert_eq!(
            extract_stream_core_entity("01 珂睿斯 AI 项目").as_deref(),
            Some("珂睿斯")
        );
        assert_eq!(
            extract_stream_core_entity("远邦CRM项目").as_deref(),
            Some("远邦")
        );
        assert_eq!(extract_stream_core_entity("实施项目"), None);
        assert_eq!(extract_stream_core_entity("销售流程"), None);
        assert_eq!(extract_stream_core_entity("AI视频制作"), None);

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        // 构造一个 6 篇的「销售流程」流，其中混入了 1 篇属于珂睿斯项目的复盘
        let sales_bodies = [
            ("240724 销售部需求调研", "销售线索转化 商机漏斗 客户分级 销售报价单审批流程"),
            ("240718 LTC流程沟通", "销售流程 LTC 从线索到回款 报价合同评审 商机跟进"),
            ("240722 销售1部调研", "大客户销售团队 拜访计划 商机预测 季度销售回款目标"),
            ("240716 客户分类分级", "KA重点客户分级标准 销售区域划分 商机分配规则"),
            ("240723 销售3部访谈", "线索分配 报价单折扣权限 销售提成与回款周期"),
        ];
        for (t, b) in sales_bodies {
            vault
                .create_note(CreateNoteInput {
                    title: Some(t.into()),
                    body: b.into(),
                    topics: Some(vec!["销售流程".into()]),
                    ..Default::default()
                })
                .unwrap();
        }
        let keruisi_retro = vault
            .create_note(CreateNoteInput {
                title: Some("珂睿斯AI客服项目复盘".into()),
                body: "复盘滤芯制造客户珂睿斯的扣子AI客服知识库项目，存在知识库分块不可自定义问题。".into(),
                topics: Some(vec!["销售流程".into()]),
                ..Default::default()
            })
            .unwrap();

        // 1 篇具体项目流「01 珂睿斯 AI 项目」（单流极简），正文没出现“珂睿斯”字样
        let keruisi_questions = vault
            .create_note(CreateNoteInput {
                title: Some("问题列表".into()),
                body: "1. 知识库上传时是否可以支持自定义分块设置\n2. 现有的知识库上传分块规则是什么？".into(),
                topics: Some(vec!["01 珂睿斯 AI 项目".into()]),
                ..Default::default()
            })
            .unwrap();

        let report = vault
            .audit_classification_with_progress(&GlobalConfig::default(), |_| {})
            .unwrap();
        let change_map: std::collections::HashMap<&str, &NoteClassificationChange> = report
            .changes
            .iter()
            .map(|c| (c.note_id.as_str(), c))
            .collect();

        // 1. 「问题列表」绝不能被删掉「01 珂睿斯 AI 项目」，更不能被塞进「销售流程」
        if let Some(ch_q) = change_map.get(keruisi_questions.meta.id.as_str()) {
            assert!(
                ch_q.new_topics.iter().any(|t| t == "01 珂睿斯 AI 项目"),
                "specific project stream must be preserved, got: {:?}",
                ch_q.new_topics
            );
            assert!(
                !ch_q.new_topics.iter().any(|t| t == "销售流程"),
                "project questions must NEVER be swallowed into 销售流程, got: {:?}",
                ch_q.new_topics
            );
        }

        // 2. 混在「销售流程」里的「珂睿斯AI客服项目复盘」应被实体捞回，建议归拢到「01 珂睿斯 AI 项目」
        let ch_retro = change_map
            .get(keruisi_retro.meta.id.as_str())
            .expect("keruisi retro note in 销售流程 should be flagged for project recovery");
        assert!(
            ch_retro.new_topics.iter().any(|t| t == "01 珂睿斯 AI 项目"),
            "retro note mentioning 珂睿斯 should recover to 01 珂睿斯 AI 项目, got: {:?}",
            ch_retro.new_topics
        );
    }

    #[test]
    fn topic_sources_keyword_rules_and_prefix_normalize_undo_end_to_end() {
        use crate::organize::strip_leading_sort_prefix;

        // 1. 旧编号规范化只剥离 1~2 位排序前缀，绝不误伤 4 位年份
        assert_eq!(
            strip_leading_sort_prefix("01 珂睿斯 AI 项目").as_deref(),
            Some("珂睿斯AI项目")
        );
        assert_eq!(strip_leading_sort_prefix("2025年度计划"), None);

        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        let n1 = vault
            .create_note(CreateNoteInput {
                title: Some("问题列表".into()),
                body: "1. 知识库分块规则\n2. 上传配置".into(),
                topics: Some(vec!["实施项目".into()]),
                lock_topics: false,
                ..Default::default()
            })
            .unwrap();
        let n1_proj = vault
            .create_note(CreateNoteInput {
                title: Some("珂睿斯知识库问题清单".into()),
                body: "1. 知识库分块规则\n2. 上传配置".into(),
                topics: Some(vec!["01 珂睿斯 AI 项目".into()]),
                lock_topics: false,
                ..Default::default()
            })
            .unwrap();
        let n2 = vault
            .create_note(CreateNoteInput {
                title: Some("GlacierFresh 提示词".into()),
                body: "You are GlacierFresh official support assistant.".into(),
                topics: Some(vec!["销售流程".into()]),
                lock_topics: false,
                ..Default::default()
            })
            .unwrap();

        // 2. 按流批量标记「实施项目」为手动来源 -> 侧边栏 has_manual_or_imported=true 且体检绝对保护不删
        let marked = vault
            .mark_stream_source("实施项目", TopicSource::Manual)
            .unwrap();
        assert_eq!(marked.updated_notes, 1);
        let overview = vault.list_taxonomy().unwrap();
        let impl_info = overview
            .active_topics
            .iter()
            .find(|t| t.name == "实施项目")
            .expect("实施项目 should exist");
        assert!(impl_info.has_manual_or_imported);

        // 3. 保存确定性关键词规则：包含 GlacierFresh 归入「01 珂睿斯 AI 项目」、排除「销售流程」
        vault
            .save_classification_rules(ClassificationRules {
                stream_descriptions: std::collections::BTreeMap::from([(
                    "销售流程".to_string(),
                    "仅放销售商机与回款，不放客服提示词".to_string(),
                )]),
                keyword_rules: vec![
                    TopicKeywordRule {
                        id: "r1".into(),
                        keyword: "GlacierFresh".into(),
                        topic: "01 珂睿斯 AI 项目".into(),
                        mode: KeywordRuleMode::Include,
                    },
                    TopicKeywordRule {
                        id: "r2".into(),
                        keyword: "GlacierFresh".into(),
                        topic: "销售流程".into(),
                        mode: KeywordRuleMode::Exclude,
                    },
                ],
            })
            .unwrap();

        let report = vault
            .audit_classification_with_progress(&GlobalConfig::default(), |_| {})
            .unwrap();

        // 4. 旧编号规范化提案默认不勾选
        let norm_merge = report
            .stream_merges
            .iter()
            .find(|m| m.proposal_kind == "normalize_prefix" && m.target_topic == "珂睿斯AI项目")
            .expect("should propose prefix normalization for 01 珂睿斯 AI 项目");
        assert!(!norm_merge.default_selected);

        // 5. 「问题列表」的手动标记流「实施项目」必须被绝对保留
        if let Some(ch1) = report.changes.iter().find(|c| c.note_id == n1.meta.id) {
            assert!(ch1.new_topics.contains(&"实施项目".to_string()));
        }

        // 6. 「GlacierFresh 提示词」命中确定性规则：移出销售流程、归入「01 珂睿斯 AI 项目」
        let ch2 = report
            .changes
            .iter()
            .find(|c| c.note_id == n2.meta.id)
            .expect("GlacierFresh note should be fixed by keyword rules");
        assert!(ch2.new_topics.contains(&"01 珂睿斯 AI 项目".to_string()));
        assert!(!ch2.new_topics.contains(&"销售流程".to_string()));

        // 7. 若用户主动勾选改名提案并应用 -> 笔记、规则全部迁移；一键撤销后全部无损还原
        let apply_items = vec![ApplyAuditNoteChange {
            note_id: ch2.note_id.clone(),
            old_topics: ch2.old_topics.clone(),
            new_topics: ch2.new_topics.clone(),
        }];
        let applied = vault
            .apply_classification_audit_with_pins(
                &report.audit_id,
                &apply_items,
                std::slice::from_ref(norm_merge),
                Some(&vec!["01 珂睿斯 AI 项目".to_string()]),
            )
            .unwrap();
        assert!(applied.can_undo);
        assert_eq!(applied.merged_streams, 1);
        assert_eq!(
            vault.get_note(&n1_proj.meta.id).unwrap().meta.topics,
            vec!["珂睿斯AI项目"]
        );
        assert_eq!(
            vault.get_classification_rules().unwrap().keyword_rules[0].topic,
            "珂睿斯AI项目"
        );

        let (undone, restored_pins) = vault
            .undo_classification_audit_with_pins(&report.audit_id)
            .unwrap();
        assert_eq!(undone.restored_notes, 2);
        assert_eq!(
            restored_pins,
            Some(vec!["01 珂睿斯 AI 项目".to_string()])
        );
        assert_eq!(
            vault.get_note(&n1_proj.meta.id).unwrap().meta.topics,
            vec!["01 珂睿斯 AI 项目"]
        );
        assert_eq!(
            vault.get_classification_rules().unwrap().keyword_rules[0].topic,
            "01 珂睿斯 AI 项目"
        );
    }

    #[test]
    fn wave2_audit_audio_never_quick_note_rejected_meeting_and_source_invariants() {
        let dir = tempdir().unwrap();
        let vault = Vault::init(dir.path()).unwrap();

        // 1. 短正文含录音笔记：体检绝不能将其归入「随手记」
        let audio_note = vault
            .create_note(CreateNoteInput {
                title: Some("周会".into()),
                body: "周会".into(),
                ..Default::default()
            })
            .unwrap();
        vault
            .attach_recording(
                &audio_note.meta.id,
                RecordingMeta {
                    id: "rec-1".into(),
                    created_at: chrono::Local::now(),
                    duration_secs: 60,
                    audio_rel_path: format!(".mote/recordings/{}/rec-1.m4a", audio_note.meta.id),
                    transcript_rel_path: format!(
                        ".mote/recordings/{}/rec-1.transcript.md",
                        audio_note.meta.id
                    ),
                    dual_track: false,
                    template_id: None,
                },
            )
            .unwrap();

        // 用户手动移除「会议纪要」-> 记入笔记级负样本，之后 ai_organize 与 attach_recording 均绝不可加回
        let cleared = vault
            .organize_note(
                &audio_note.meta.id,
                OrganizeNoteInput {
                    topics: Some(vec![]),
                    lock_topics: Some(false),
                    force_override_locked: true,
                    source: Some(TopicSource::Manual),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(cleared.meta.topics.is_empty());

        let cfg = GlobalConfig::default();
        let after_ai = vault.ai_organize_note(&audio_note.meta.id, &cfg).unwrap();
        assert!(
            !after_ai.meta.topics.contains(&"随手记".to_string()),
            "audio note must NEVER be assigned to 随手记"
        );
        assert!(
            !after_ai.meta.topics.contains(&"会议纪要".to_string()),
            "rejected 会议纪要 must NEVER be re-added by ensure_meeting_topic_clue"
        );

        let audit_report = vault.audit_classification_with_progress(&cfg, |_| {}).unwrap();
        if let Some(ch) = audit_report
            .changes
            .iter()
            .find(|c| c.note_id == audio_note.meta.id)
        {
            assert!(
                !ch.new_topics.contains(&"随手记".to_string()),
                "audit must NEVER suggest 随手记 for audio note, got {:?}",
                ch.new_topics
            );
        }

        // 2. MCP / AI 来源调用 organize_note 绝不误标 Manual
        let mcp_note = vault
            .create_note(CreateNoteInput {
                body: "测试 MCP 写入 AI 来源标签".into(),
                ..Default::default()
            })
            .unwrap();
        let mcp_org = vault
            .organize_note(
                &mcp_note.meta.id,
                OrganizeNoteInput {
                    topics: Some(vec!["工程".into()]),
                    source: Some(TopicSource::Ai),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(mcp_org.meta.topic_sources.get("工程"), Some(&TopicSource::Ai));
        assert!(!mcp_org.meta.topics_locked);

        // 3. mark_stream_source 降级为 Ai 必须同步解除 topics_locked
        let locked_note = vault
            .create_note(CreateNoteInput {
                body: "手动锁定后降级为 AI 的笔记".into(),
                topics: Some(vec!["待降级流".into()]),
                lock_topics: true,
                ..Default::default()
            })
            .unwrap();
        assert!(locked_note.meta.topics_locked);
        vault
            .mark_stream_source("待降级流", TopicSource::Ai)
            .unwrap();
        let after_demote = vault.get_note(&locked_note.meta.id).unwrap();
        assert_eq!(
            after_demote.meta.topic_sources.get("待降级流"),
            Some(&TopicSource::Ai)
        );
        assert!(!after_demote.meta.topics_locked);

        // 4. 历史多流健康旧笔记：体检必须提出单流收敛建议（不再直接 Keep）
        let legacy_multi = vault
            .create_note(CreateNoteInput {
                title: Some("工程和架构融合笔记".into()),
                body: "工程实践与系统架构双流遗留测试内容".into(),
                topics: Some(vec!["工程".into()]),
                ..Default::default()
            })
            .unwrap();
        {
            use crate::frontmatter::{parse_note_file, serialize_note_file};
            let p = vault.note_path(&legacy_multi.meta.id);
            let raw = std::fs::read_to_string(&p).unwrap();
            let (meta_opt, body) = parse_note_file(&raw).unwrap();
            let mut m = meta_opt.unwrap();
            m.topics = vec!["工程".into(), "系统架构".into()];
            m.topic_sources.insert("工程".into(), TopicSource::Ai);
            m.topic_sources.insert("系统架构".into(), TopicSource::Ai);
            std::fs::write(&p, serialize_note_file(&m, &body).unwrap()).unwrap();
            vault.reindex().unwrap();
        }
        // 确保两流都成为健康流
        for i in 0..2 {
            vault
                .create_note(CreateNoteInput {
                    body: format!("工程系统架构健康流样本 {}", i),
                    topics: Some(vec!["系统架构".into()]),
                    ..Default::default()
                })
                .unwrap();
            vault
                .create_note(CreateNoteInput {
                    body: format!("工程规范健康流样本 {}", i),
                    topics: Some(vec!["工程".into()]),
                    ..Default::default()
                })
                .unwrap();
        }
        let multi_report = vault.audit_classification_with_progress(&cfg, |_| {}).unwrap();
        let ch_multi = multi_report
            .changes
            .iter()
            .find(|c| c.note_id == legacy_multi.meta.id)
            .expect("legacy multi-stream healthy note must be proposed for single-stream convergence");
        assert_eq!(ch_multi.new_topics.len(), 1);
    }
}
