use std::fs;
use std::sync::Arc;
use std::time::Instant;

use chrono::{Datelike, Local, TimeZone, Timelike};
use mote_core::embedder::{Embedder, LocalLexicalEmbedder};
use mote_core::frontmatter::serialize_note_file;
use mote_core::index::{new_shared_vector_cache, IndexDb};
use mote_core::local_asr::{SileroVadStream, VadConfig};
use mote_core::organize::analyze_body;
use mote_core::storage::{sync_dir, write_atomic_fast};
use mote_core::{
    CreateNoteInput, NoteMeta, SearchMode, SearchQuery, TitleSource, Vault,
};
use tempfile::tempdir;

const DOMAINS: &[(&str, &str, &[&str], &str)] = &[
    (
        "Rust 并发",
        "Rust Tokio async runtime mutex rwlock channel send sync lifetime",
        &["rust", "concurrency"],
        "异步运行时、读写锁拆分与零拷贝通道吞吐量优化笔记",
    ),
    (
        "SQLite 索引",
        "SQLite WAL FTS5 BTree cursor pagination covering index query planner",
        &["sqlite", "database"],
        "游标分页、覆盖索引与复合主键避免全表扫描实测记录",
    ),
    (
        "Redis 缓存",
        "Redis cluster cache penetration avalanche bloom filter TTL eviction",
        &["redis", "cache"],
        "高并发缓存穿透布隆过滤器与热点 key 续期方案复盘",
    ),
    (
        "React 虚拟列表",
        "React virtualizer tanstack scrollMargin measureElement reflow Zustand",
        &["react", "frontend"],
        "万级瀑布流虚拟滚动动态高度测量与 selector 引用稳定优化",
    ),
    (
        "端侧量化推理",
        "ONNX Runtime INT8 quantization KV cache matmul SIMD NEON batching",
        &["onnx", "ml"],
        "端侧模型量化内存水位协调、批处理吞吐与冷启动耗时",
    ),
    (
        "语音识别 ASR",
        "ASR FunASR SenseVoice Silero VAD mel filterbank LFR CTC decode",
        &["asr", "speech"],
        "端侧语音端点检测与双轨说话人去重逐字稿管线调优",
    ),
];

fn make_ts(i: usize) -> chrono::DateTime<Local> {
    let now = Local::now();
    let total_months = now.year() * 12 + (now.month() as i32 - 1) - (i % 24) as i32;
    let year = total_months.div_euclid(12);
    let month = (total_months.rem_euclid(12) + 1) as u32;
    let day = (((i / 24) % 28) + 1) as u32;
    let hour = ((i / 7) % 24) as u32;
    let minute = (i % 60) as u32;
    let sec = ((i * 13) % 60) as u32;
    Local
        .with_ymd_and_hms(year, month, day, hour, minute, sec)
        .earliest()
        .unwrap_or(now)
}

#[test]
fn benchmark_blindspots_10k_and_vad_and_import() {
    const TOTAL_NOTES: usize = 10_000;
    const RARE_NEEDLE: &str = "qxzmote7741";
    const ZERO_NEEDLE: &str = "zzzneverexists9981";
    const TRASH_COUNT: usize = 150;
    const IMPORT_COUNT: usize = 500;

    let dir = tempdir().expect("create tempdir");
    let embedder: Arc<dyn Embedder> = Arc::new(LocalLexicalEmbedder::default());
    let vault = Vault::open_with_shared_embedder(dir.path(), embedder.clone(), 14, Vec::new())
        .expect("init vault");

    // 1. Seed 10,000 notes (note #4321 embeds rare substring needle for trigram test)
    let mut target_update_ids = Vec::with_capacity(10);
    let mut target_remove_ids = Vec::with_capacity(10);
    let mut trash_ids = Vec::with_capacity(TRASH_COUNT);
    let mut rare_note_id = String::new();

    for i in 0..TOTAL_NOTES {
        let (d_zh, d_en, d_tags, d_desc) = DOMAINS[i % DOMAINS.len()];
        let created_at = make_ts(i);
        let id = format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}-{:05}",
            created_at.year(),
            created_at.month(),
            created_at.day(),
            created_at.hour(),
            created_at.minute(),
            created_at.second(),
            i
        );
        if i == 4321 {
            rare_note_id = id.clone();
        }
        if (100..110).contains(&i) {
            target_update_ids.push(id.clone());
        }
        if (200..210).contains(&i) {
            target_remove_ids.push(id.clone());
        }
        if (300..300 + TRASH_COUNT).contains(&i) {
            trash_ids.push(id.clone());
        }

        let mut body = format!(
            "{} 盲区压测笔记 #{}\n{}\n术语：{}\n#{} #{}\n",
            d_zh, i, d_desc, d_en, d_tags[0], d_tags[1]
        );
        if i == 4321 {
            body.push_str(&format!("\n罕见中缀子串锚点：prefix_{}_suffix\n", RARE_NEEDLE));
        }

        let analysis = analyze_body(&body);
        let meta = NoteMeta {
            id: id.clone(),
            title: analysis.auto_title,
            title_source: TitleSource::Auto,
            created_at,
            updated_at: created_at,
            deleted_at: None,
            version: 1,
            topics: vec![d_zh.to_string()],
            topics_locked: false,
            topic_sources: std::collections::BTreeMap::new(),
            note_kind: mote_core::NoteKind::Note,
            tags: analysis.inline_tags,
            summary: analysis.auto_summary,
            has_image: analysis.has_image,
            has_code: analysis.has_code,
            has_todo: analysis.has_todo,
            has_link: analysis.has_link,
            has_audio: false,
            recordings: Vec::new(),
        };
        let md = serialize_note_file(&meta, &body).expect("serialize");
        write_atomic_fast(&vault.note_path(&id), md.as_bytes()).expect("write");
    }
    sync_dir(&vault.notes_dir());
    let indexed = vault.reindex().expect("reindex 10k");
    assert_eq!(indexed, TOTAL_NOTES);

    println!("\n==================== MOTE BLINDSPOTS BENCHMARK ====================");

    // ------------------------------------------------------------------
    // [1] 10k 冷门子串（trigram 路径）& 零命中搜索
    // ------------------------------------------------------------------
    let mut rare_times = Vec::with_capacity(5);
    for _ in 0..5 {
        let t = Instant::now();
        let hits = vault
            .search_notes(&SearchQuery {
                query: RARE_NEEDLE.into(),
                mode: SearchMode::Keyword,
                limit: Some(20),
                ..Default::default()
            })
            .expect("rare substring search");
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(hits.len(), 1, "trigram should find exact rare substring note");
        assert_eq!(hits[0].note.id, rare_note_id);
        rare_times.push(ms);
    }
    let rare_avg = rare_times.iter().sum::<f64>() / rare_times.len() as f64;
    let rare_max = rare_times.iter().cloned().fold(0.0f64, f64::max);

    let mut zero_times = Vec::with_capacity(5);
    for _ in 0..5 {
        let t = Instant::now();
        let hits = vault
            .search_notes(&SearchQuery {
                query: ZERO_NEEDLE.into(),
                mode: SearchMode::Keyword,
                limit: Some(20),
                ..Default::default()
            })
            .expect("zero-hit search");
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert!(hits.is_empty(), "zero-hit search should return 0 hits");
        zero_times.push(ms);
    }
    let zero_avg = zero_times.iter().sum::<f64>() / zero_times.len() as f64;
    let zero_max = zero_times.iter().cloned().fold(0.0f64, f64::max);

    println!(
        "[1] 10k trigram search: rare_substring avg={:.3} ms max={:.3} ms (1 hit) | zero_hit avg={:.3} ms max={:.3} ms (0 hits)",
        rare_avg, rare_max, zero_avg, zero_max
    );

    // ------------------------------------------------------------------
    // [2] 10k 单篇 update_note_content & 单篇 remove_note (rowid FTS5)
    // ------------------------------------------------------------------
    let mut update_times = Vec::with_capacity(target_update_ids.len());
    for (idx, id) in target_update_ids.iter().enumerate() {
        let new_body = format!(
            "更新后的 Rust 并发正文 #{}\n新增测试内容与验证点 #updated\n",
            idx
        );
        let t = Instant::now();
        let updated = vault
            .update_note_content(id, new_body, None, Some(1))
            .expect("update_note_content");
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(updated.meta.version, 2);
        update_times.push(ms);
    }
    let upd_avg = update_times.iter().sum::<f64>() / update_times.len() as f64;
    let upd_max = update_times.iter().cloned().fold(0.0f64, f64::max);

    let raw_index = IndexDb::open_with_cache(&vault.index_db_path(), vault.vector_cache())
        .expect("open index db");
    let mut remove_times = Vec::with_capacity(target_remove_ids.len());
    for id in &target_remove_ids {
        let t = Instant::now();
        raw_index.remove_note(id).expect("remove_note");
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        remove_times.push(ms);
    }
    let rem_avg = remove_times.iter().sum::<f64>() / remove_times.len() as f64;
    let rem_max = remove_times.iter().cloned().fold(0.0f64, f64::max);

    println!(
        "[2] 10k single-note FTS5 rowid: update_note_content avg={:.3} ms max={:.3} ms | remove_note avg={:.3} ms max={:.3} ms",
        upd_avg, upd_max, rem_avg, rem_max
    );

    // ------------------------------------------------------------------
    // [3] 10k VectorMatrixCache 跨进程冷全量加载 vs Δ=1 增量同步 (vec_changelog)
    // ------------------------------------------------------------------
    let peer_cache = new_shared_vector_cache();
    let peer_db = IndexDb::open_read_only(&vault.index_db_path(), peer_cache.clone())
        .expect("open read-only peer db");

    let t_cold_load = Instant::now();
    peer_db
        .ensure_vector_cache_loaded(embedder.model_id())
        .expect("cold full vector cache load");
    let cold_load_ms = t_cold_load.elapsed().as_secs_f64() * 1000.0;

    // 写入端新增 1 篇笔记（触发 vec_changelog Δ=1）
    let delta_note = vault
        .create_note(CreateNoteInput {
            body: "跨进程增量同步验证笔记 SQLite WAL vec_changelog delta=1 #sqlite".into(),
            ..Default::default()
        })
        .expect("create delta note");

    let t_inc_sync = Instant::now();
    peer_db
        .ensure_vector_cache_loaded(embedder.model_id())
        .expect("incremental delta=1 sync");
    let inc_sync_ms = t_inc_sync.elapsed().as_secs_f64() * 1000.0;

    // 验证新笔记已同步进入 peer_cache 且可查到
    {
        let guard = peer_cache.read().unwrap();
        assert!(
            guard.id_to_row.contains_key(&delta_note.meta.id),
            "peer cache should contain newly created note via vec_changelog"
        );
    }
    let speedup = cold_load_ms / inc_sync_ms.max(0.0001);
    println!(
        "[3] 10k VectorMatrixCache: cold_full_load={:.3} ms | cross_proc_delta_1={:.3} ms ({:.1}x faster)",
        cold_load_ms, inc_sync_ms, speedup
    );

    // ------------------------------------------------------------------
    // [4] 回收站 >100 条（150 条）：count_trash() & list_trash() 完整性与耗时
    // ------------------------------------------------------------------
    for id in &trash_ids {
        vault.trash_note(id).expect("trash note");
    }
    let mut count_trash_us = Vec::with_capacity(20);
    for _ in 0..20 {
        let t = Instant::now();
        let cnt = vault.count_trash().expect("count_trash");
        let us = t.elapsed().as_secs_f64() * 1_000_000.0;
        assert_eq!(cnt, TRASH_COUNT, "count_trash must return exact 150");
        count_trash_us.push(us);
    }
    let ct_avg_us = count_trash_us.iter().sum::<f64>() / count_trash_us.len() as f64;
    let ct_max_us = count_trash_us.iter().cloned().fold(0.0f64, f64::max);

    let t_list_trash = Instant::now();
    let trashed = vault.list_trash().expect("list_trash");
    let list_trash_ms = t_list_trash.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(trashed.len(), TRASH_COUNT, "list_trash must NOT truncate at 100");

    println!(
        "[4] Trash (>100, n={}): count_trash avg={:.1} us ({:.4} ms) max={:.1} us | list_trash={:.3} ms (returned {})",
        TRASH_COUNT, ct_avg_us, ct_avg_us / 1000.0, ct_max_us, list_trash_ms, trashed.len()
    );

    // ------------------------------------------------------------------
    // [5] SileroVadStream 大音频线性复杂度（10 分钟 & 1 小时 16kHz PCM）
    // ------------------------------------------------------------------
    let mut vad_10m = SileroVadStream::energy_fallback(0.02, VadConfig::default());
    let samples_10m = 16_000 * 60 * 10; // 9.6M samples
    let mut buf_10m = vec![0.0f32; samples_10m];
    // 每 10 秒插入 2 秒合成语音，模拟真实会议语音/静音交替
    for sec in (0..600).step_by(10) {
        let start = sec * 16_000;
        let end = (start + 32_000).min(samples_10m);
        for (k, s) in buf_10m[start..end].iter_mut().enumerate() {
            *s = ((k as f32) * 0.1).sin() * 0.25;
        }
    }
    let t_vad_10m = Instant::now();
    let mut segs_10m = vad_10m.push_samples(&buf_10m).expect("vad 10m");
    if let Some(last) = vad_10m.flush() {
        segs_10m.push(last);
    }
    let vad_10m_ms = t_vad_10m.elapsed().as_secs_f64() * 1000.0;
    assert!(!segs_10m.is_empty());

    // 1 小时：57.6M samples（按 60 分钟分段或整块 10 分钟 × 6 喂入，验证线性无 O(T²)）
    let mut vad_1h = SileroVadStream::energy_fallback(0.02, VadConfig::default());
    let t_vad_1h = Instant::now();
    let mut segs_1h_count = 0usize;
    for _ in 0..6 {
        segs_1h_count += vad_1h.push_samples(&buf_10m).expect("vad 1h chunk").len();
    }
    if vad_1h.flush().is_some() {
        segs_1h_count += 1;
    }
    let vad_1h_ms = t_vad_1h.elapsed().as_secs_f64() * 1000.0;
    let ratio_1h_vs_10m = vad_1h_ms / vad_10m_ms.max(0.001);
    println!(
        "[5] SileroVadStream large audio: 10min(9.6M)={:.2} ms (segs={}) | 1hr(57.6M)={:.2} ms (segs={}) | scaling_6x_ratio={:.2}x (linear ideal ~6.0x)",
        vad_10m_ms,
        segs_10m.len(),
        vad_1h_ms,
        segs_1h_count,
        ratio_1h_vs_10m
    );

    // ------------------------------------------------------------------
    // [6] import_markdown_dir 批量导入（500 篇外部 Markdown）
    // ------------------------------------------------------------------
    let import_src = tempdir().expect("create import src");
    for i in 0..IMPORT_COUNT {
        let (d_zh, d_en, d_tags, d_desc) = DOMAINS[i % DOMAINS.len()];
        let content = format!(
            "# {} 外部导入文档 #{}\n\n{}\n关键词：{}\n#{} #{}\n",
            d_zh, i, d_desc, d_en, d_tags[0], d_tags[1]
        );
        fs::write(import_src.path().join(format!("import_{:04}.md", i)), content)
            .expect("write external md");
    }
    let import_vault_dir = tempdir().expect("create import vault dir");
    let import_vault =
        Vault::open_with_shared_embedder(import_vault_dir.path(), embedder.clone(), 14, Vec::new())
            .expect("open import vault");

    let t_import = Instant::now();
    let report = import_vault
        .import_markdown_dir(import_src.path())
        .expect("import_markdown_dir 500");
    let import_ms = t_import.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(report.imported, IMPORT_COUNT);
    assert_eq!(report.skipped, 0);

    // ------------------------------------------------------------------
    // [7] 10k list_taxonomy 计时
    // ------------------------------------------------------------------
    let t_tax = Instant::now();
    let tax = vault.list_taxonomy().expect("list_taxonomy");
    let tax_ms = t_tax.elapsed().as_secs_f64() * 1000.0;
    assert!(tax.total_notes > 9000);

    println!(
        "[6] import_markdown_dir ({} files): {:.2} ms ({:.2} ms/note)",
        IMPORT_COUNT,
        import_ms,
        import_ms / IMPORT_COUNT as f64
    );
    println!(
        "[7] 10k list_taxonomy: {:.3} ms (active_topics={} top_tags={})",
        tax_ms,
        tax.active_topics.len(),
        tax.top_tags.len()
    );
    println!("===================================================================\n");
}
