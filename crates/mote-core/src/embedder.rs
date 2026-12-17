use std::collections::HashMap;

use crate::tokenizer::tokenize_vec;

/// 可插拔的向量化接口：
/// - 默认本地轻量词项兜底 (`LocalLexicalEmbedder`)
/// - 后续可直接挂载 `fastembed-rs` (`EmbeddingGemma300MQ4` / `BGESmallZHV15` / `Qwen3Embedding06B`)
/// - 或外部 OpenAI 兼容 / Ollama HTTP Embedding
pub trait Embedder: Send + Sync {
    fn model_id(&self) -> &str;
    fn dims(&self) -> usize;
    fn embed_document(&self, text: &str) -> Vec<f32>;
    fn embed_query(&self, query: &str) -> Vec<f32> {
        self.embed_document(query)
    }

    /// 安全向量化（文档）：底层模型加载或推理失败时返回 `None`，
    /// 避免把降级词项向量或全零向量错误地写入带有语义模型 ID 的索引表。
    fn try_embed_document(&self, text: &str) -> Option<Vec<f32>> {
        let v = self.embed_document(text);
        if is_valid_vector(&v) {
            Some(v)
        } else {
            None
        }
    }

    /// 安全向量化（查询）：失败时返回 `None`，由调用方优雅跳过语义召回。
    fn try_embed_query(&self, query: &str) -> Option<Vec<f32>> {
        let v = self.embed_query(query);
        if is_valid_vector(&v) {
            Some(v)
        } else {
            None
        }
    }

    /// 批量安全向量化（文档）：默认逐条调用 `try_embed_document`，
    /// 本地 ONNX 与远端 HTTP 模型应重写以启用批处理吞吐优化。
    fn try_embed_documents_batch(&self, texts: &[String]) -> Vec<Option<Vec<f32>>> {
        texts.iter().map(|t| self.try_embed_document(t)).collect()
    }

    /// 是否为远端网络 HTTP Embedding（新建笔记时据此走本地无阻塞落盘 + 后台异步补算）
    fn is_remote(&self) -> bool {
        false
    }

    /// 主动释放底层推理引擎内存（供端侧内存协调器在重负载前卸载闲置模型）
    fn force_unload(&self) {}

    /// 是否为真实稠密语义向量模型（ONNX / HTTP Embedding）；
    /// 稠密向量与词项哈希的余弦分布不同，系统据此自动调整检索与聚类阈值。
    fn is_dense_semantic(&self) -> bool {
        false
    }

    fn clustering_threshold(&self) -> f64 {
        if self.is_dense_semantic() {
            0.62
        } else {
            0.19
        }
    }

    fn semantic_search_threshold(&self) -> f64 {
        if self.is_dense_semantic() {
            0.42
        } else {
            0.14
        }
    }

    fn related_threshold(&self) -> f64 {
        if self.is_dense_semantic() {
            0.60
        } else {
            0.18
        }
    }

    fn topic_infer_threshold(&self) -> f64 {
        if self.is_dense_semantic() {
            0.56
        } else {
            0.22
        }
    }
}

/// 零外部权重依赖的本地 256 维 L2 归一化特征哈希向量器：
/// 结合中文 jieba 词项 + 2-gram 字符特征，保证无模型下载时即可离线计算笔记相似度与原型归类。
#[derive(Debug, Clone)]
pub struct LocalLexicalEmbedder {
    dims: usize,
}

impl Default for LocalLexicalEmbedder {
    fn default() -> Self {
        Self { dims: 512 }
    }
}

impl LocalLexicalEmbedder {
    pub fn new(dims: usize) -> Self {
        Self { dims: dims.max(32) }
    }

    fn hash_feature(feat: &str) -> (u64, f32) {
        // FNV-1a 64-bit hash
        let mut h: u64 = 0xcbf29ce484222325;
        for b in feat.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
        (h, sign)
    }
}

impl Embedder for LocalLexicalEmbedder {
    fn model_id(&self) -> &str {
        "local-lexical-hash-v1"
    }

    fn dims(&self) -> usize {
        self.dims
    }

    fn embed_document(&self, text: &str) -> Vec<f32> {
        let mut vec = vec![0.0f32; self.dims];
        let tokens = tokenize_vec(text, true);
        if tokens.is_empty() {
            return vec;
        }

        // 先统计词频并用 sublinear TF (1 + ln(tf)) 防单个高频词拉歪向量
        let mut tf: HashMap<&str, usize> = HashMap::new();
        for tok in &tokens {
            if tok.chars().count() == 1
                && matches!(
                    tok.as_str(),
                    "的" | "了" | "是" | "在" | "和" | "与" | "我" | "你" | "他" | "这" | "那" | "有" | "不" | "就" | "都" | "也" | "很" | "要" | "一" | "个"
                )
            {
                continue;
            }
            *tf.entry(tok.as_str()).or_insert(0) += 1;
        }

        for (tok, count) in tf {
            let (h, sign) = Self::hash_feature(tok);
            let idx = (h as usize) % self.dims;
            let base = if tok.chars().count() >= 2 { 1.4 } else { 0.5 };
            let sublinear = 1.0 + (count as f32).ln();
            vec[idx] += base * sublinear * sign;
        }

        // 中文字符 2-gram 轻量辅助（去重后加权，防止稀释主词项）
        let cjk_chars: Vec<char> = text
            .chars()
            .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
            .collect();
        let mut seen_c2 = std::collections::HashSet::new();
        for win in cjk_chars.windows(2) {
            let mut s = String::with_capacity(8);
            s.push(win[0]);
            s.push(win[1]);
            if seen_c2.insert(s.clone()) {
                let (h, sign) = Self::hash_feature(&format!("c2:{}", s));
                let idx = (h as usize) % self.dims;
                vec[idx] += 0.22 * sign;
            }
        }

        l2_normalize(&mut vec);
        vec
    }
}

pub fn is_valid_vector(vec: &[f32]) -> bool {
    !vec.is_empty()
        && vec.iter().all(|v| v.is_finite())
        && vec.iter().any(|v| v.abs() > 1e-8)
}

pub fn l2_normalize(vec: &mut [f32]) {
    if vec.iter().any(|v| !v.is_finite()) {
        vec.fill(0.0);
        return;
    }
    let norm_sq: f64 = vec.iter().map(|&v| (v as f64) * (v as f64)).sum();
    if norm_sq.is_finite() && norm_sq > 1e-12 {
        let inv_norm = 1.0 / norm_sq.sqrt();
        for v in vec.iter_mut() {
            *v = ((*v as f64) * inv_norm) as f32;
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn dot_product_neon(a: &[f32], b: &[f32]) -> f64 {
    use std::arch::aarch64::{vaddq_f32, vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32};

    let len = a.len();
    let mut i = 0usize;
    unsafe {
        let mut acc0 = vdupq_n_f32(0.0);
        let mut acc1 = vdupq_n_f32(0.0);
        let mut acc2 = vdupq_n_f32(0.0);
        let mut acc3 = vdupq_n_f32(0.0);

        let a_ptr = a.as_ptr();
        let b_ptr = b.as_ptr();

        while i + 16 <= len {
            let va0 = vld1q_f32(a_ptr.add(i));
            let vb0 = vld1q_f32(b_ptr.add(i));
            let va1 = vld1q_f32(a_ptr.add(i + 4));
            let vb1 = vld1q_f32(b_ptr.add(i + 4));
            let va2 = vld1q_f32(a_ptr.add(i + 8));
            let vb2 = vld1q_f32(b_ptr.add(i + 8));
            let va3 = vld1q_f32(a_ptr.add(i + 12));
            let vb3 = vld1q_f32(b_ptr.add(i + 12));

            acc0 = vfmaq_f32(acc0, va0, vb0);
            acc1 = vfmaq_f32(acc1, va1, vb1);
            acc2 = vfmaq_f32(acc2, va2, vb2);
            acc3 = vfmaq_f32(acc3, va3, vb3);
            i += 16;
        }

        while i + 4 <= len {
            let va = vld1q_f32(a_ptr.add(i));
            let vb = vld1q_f32(b_ptr.add(i));
            acc0 = vfmaq_f32(acc0, va, vb);
            i += 4;
        }

        let sum_vec = vaddq_f32(vaddq_f32(acc0, acc1), vaddq_f32(acc2, acc3));
        let mut total = vaddvq_f32(sum_vec) as f64;
        while i < len {
            total += (*a.get_unchecked(i) as f64) * (*b.get_unchecked(i) as f64);
            i += 1;
        }
        total
    }
}

#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
#[inline]
fn dot_product_scalar_unrolled(a: &[f32], b: &[f32]) -> f64 {
    let mut s0 = 0.0f32;
    let mut s1 = 0.0f32;
    let mut s2 = 0.0f32;
    let mut s3 = 0.0f32;
    let mut s4 = 0.0f32;
    let mut s5 = 0.0f32;
    let mut s6 = 0.0f32;
    let mut s7 = 0.0f32;

    let mut a_chunks = a.chunks_exact(8);
    let mut b_chunks = b.chunks_exact(8);
    for (ac, bc) in a_chunks.by_ref().zip(b_chunks.by_ref()) {
        s0 += ac[0] * bc[0];
        s1 += ac[1] * bc[1];
        s2 += ac[2] * bc[2];
        s3 += ac[3] * bc[3];
        s4 += ac[4] * bc[4];
        s5 += ac[5] * bc[5];
        s6 += ac[6] * bc[6];
        s7 += ac[7] * bc[7];
    }
    let mut sum = ((s0 + s1) + (s2 + s3)) + ((s4 + s5) + (s6 + s7));
    for (&x, &y) in a_chunks.remainder().iter().zip(b_chunks.remainder().iter()) {
        sum += x * y;
    }
    sum as f64
}

/// 已 L2 归一化向量的高速纯点积（Apple Silicon / aarch64 走显式 4 路 NEON SIMD，其他架构走 8 路展开）
#[inline]
pub fn dot_product(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    #[cfg(target_arch = "aarch64")]
    {
        dot_product_neon(a, b)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        dot_product_scalar_unrolled(a, b)
    }
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        let xf = x as f64;
        let yf = y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    if !dot.is_finite() || !na.is_finite() || !nb.is_finite() || na <= 1e-12 || nb <= 1e-12 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

pub fn encode_vector_le(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

pub fn decode_vector_le(bytes: &[u8]) -> Vec<f32> {
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    out
}

/// Reciprocal Rank Fusion (RRF)：把关键词排名与向量语义排名无量纲融合
pub fn rrf_fuse(keyword_ids: &[String], semantic_ids: &[String], k: f64) -> Vec<(String, f64)> {
    let mut scores: HashMap<String, f64> = HashMap::new();
    for (rank, id) in keyword_ids.iter().enumerate() {
        *scores.entry(id.clone()).or_insert(0.0) += 1.0 / (k + (rank as f64) + 1.0);
    }
    for (rank, id) in semantic_ids.iter().enumerate() {
        *scores.entry(id.clone()).or_insert(0.0) += 0.85 / (k + (rank as f64) + 1.0);
    }
    let mut pairs: Vec<(String, f64)> = scores.into_iter().collect();
    pairs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_embedder_clusters_similar_notes() {
        let emb = LocalLexicalEmbedder::default();
        let v1 = emb.embed_document("Rust SQLite FTS5 中文搜索索引优化");
        let v2 = emb.embed_document("使用 SQLite FTS5 做本地笔记全文搜索");
        let v3 = emb.embed_document("周末去超市买牛奶鸡蛋和苹果");
        assert!(cosine_similarity(&v1, &v2) > cosine_similarity(&v1, &v3));
    }

    #[test]
    fn dot_product_matches_cosine_for_normalized_vectors() {
        let emb = LocalLexicalEmbedder::default();
        let v1 = emb.embed_document("Rust SQLite FTS5 中文搜索索引优化");
        let v2 = emb.embed_document("使用 SQLite FTS5 做本地笔记全文搜索");
        let dot = dot_product(&v1, &v2);
        let cos = cosine_similarity(&v1, &v2);
        assert!((dot - cos).abs() < 1e-5, "dot={} cos={}", dot, cos);
        assert_eq!(dot_product(&[], &[]), 0.0);
        assert_eq!(dot_product(&[1.0, 2.0], &[1.0]), 0.0);
        // 含非 4 倍数余数元素
        assert!((dot_product(&[1.0, 2.0, 3.0, 4.0, 5.0], &[2.0, 3.0, 4.0, 5.0, 6.0]) - 70.0).abs() < 1e-5);
    }

    #[test]
    fn default_embedder_batch_and_flags() {
        let emb = LocalLexicalEmbedder::default();
        assert!(!emb.is_remote());
        emb.force_unload();
        let texts = vec![
            "第一篇笔记内容".to_string(),
            "".to_string(),
            "第二篇笔记内容".to_string(),
        ];
        let batch = emb.try_embed_documents_batch(&texts);
        assert_eq!(batch.len(), 3);
        assert!(batch[0].is_some());
        assert!(batch[1].is_none());
        assert!(batch[2].is_some());
        assert_eq!(batch[0], emb.try_embed_document(&texts[0]));
        assert_eq!(batch[2], emb.try_embed_document(&texts[2]));
    }

    #[test]
    fn rejects_nan_inf_and_prevents_l2_overflow() {
        assert!(!is_valid_vector(&[]));
        assert!(!is_valid_vector(&[0.0, 0.0, 0.0]));
        assert!(!is_valid_vector(&[1.0, f32::NAN, 0.5]));
        assert!(!is_valid_vector(&[1.0, f32::INFINITY, 0.5]));
        assert!(!is_valid_vector(&[1.0, f32::NEG_INFINITY, 0.5]));
        assert!(is_valid_vector(&[0.0, 1e-4, 0.0]));

        // 含 NaN / Inf 的向量应被清零拒绝，不再静默保留
        let mut with_nan = vec![1.0, f32::NAN, 2.0];
        l2_normalize(&mut with_nan);
        assert!(with_nan.iter().all(|&v| v == 0.0));
        assert!(!is_valid_vector(&with_nan));

        let mut with_inf = vec![1.0, f32::INFINITY, 2.0];
        l2_normalize(&mut with_inf);
        assert!(with_inf.iter().all(|&v| v == 0.0));
        assert!(!is_valid_vector(&with_inf));

        // 超大 f32（> 1e19）平方在 f32 下会溢出，f64 累加应正确归一化
        let mut huge = vec![3e20_f32, 4e20_f32, 0.0];
        l2_normalize(&mut huge);
        assert!(is_valid_vector(&huge));
        assert!((huge[0] - 0.6).abs() < 1e-5);
        assert!((huge[1] - 0.8).abs() < 1e-5);
    }

    #[test]
    fn dot_product_simd_matches_scalar_across_lengths() {
        for len in [1usize, 3, 4, 7, 8, 15, 16, 17, 31, 64, 512, 1024] {
            let mut a: Vec<f32> = (0..len)
                .map(|i| ((i as f32 * 0.37).sin()) * 0.5)
                .collect();
            let mut b: Vec<f32> = (0..len)
                .map(|i| ((i as f32 * 0.73).cos()) * 0.5)
                .collect();
            l2_normalize(&mut a);
            l2_normalize(&mut b);

            let simd = dot_product(&a, &b);
            let scalar = dot_product_scalar_unrolled(&a, &b);
            let ref_f64: f64 = a
                .iter()
                .zip(b.iter())
                .map(|(&x, &y)| (x as f64) * (y as f64))
                .sum();
            assert!(
                (simd - ref_f64).abs() < 1e-5,
                "len={} simd={} ref={}",
                len,
                simd,
                ref_f64
            );
            assert!(
                (scalar - ref_f64).abs() < 1e-5,
                "len={} scalar={} ref={}",
                len,
                scalar,
                ref_f64
            );
        }
    }
}
