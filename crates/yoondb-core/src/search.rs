use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, RwLock};

use half::f16;
use serde::{Deserialize, Serialize};

use crate::model::{Node, NodeStatus, NodeType};
use crate::proposal::is_proposal;
use crate::vector::{dot_f32_f16, normalize_f32};

const BM25_K1: f32 = 1.2;
const BM25_B: f32 = 0.75;
const DEFAULT_RRF_K: f32 = 60.0;

fn default_branch() -> String {
    "main".to_string()
}

fn default_limit() -> usize {
    10
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueryFilter {
    #[serde(default)]
    pub project: Option<String>,
    /// 여러 프로젝트를 한 문서 집합으로 검색한다. BM25 통계가 공유되므로 점수를 서로 비교할 수 있다.
    #[serde(default)]
    pub projects: Option<Vec<String>>,
    #[serde(default)]
    pub node_types: Option<Vec<NodeType>>,
    #[serde(default)]
    pub statuses: Option<Vec<NodeStatus>>,
    #[serde(default)]
    pub tags_all: Option<Vec<String>>,
}

/// 단어 채널과 의미 채널을 합치는 방법.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fusion {
    /// 순위 역수 합. 점수 크기는 쓰지 않는다.
    #[default]
    Rrf,
    /// `cosine + lexical_weight * (bm25 / 최고 bm25)`. 우연히 단어가 겹친 항목이 뜻이 맞는 항목을 밀어내지 않는다.
    ScoreSum { lexical_weight: f32 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryIr {
    #[serde(default = "default_branch")]
    pub branch: String,
    #[serde(default)]
    pub as_of: Option<u64>,
    #[serde(default)]
    pub filter: QueryFilter,
    #[serde(default)]
    pub lexical: Option<String>,
    #[serde(default)]
    pub semantic_vector: Option<Vec<f32>>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub rrf_k: Option<f32>,
    #[serde(default)]
    pub fusion: Option<Fusion>,
    #[serde(default = "default_limit")]
    pub limit: usize,
}

impl Default for QueryIr {
    fn default() -> Self {
        Self {
            branch: default_branch(),
            as_of: None,
            filter: QueryFilter::default(),
            lexical: None,
            semantic_vector: None,
            model_id: None,
            rrf_k: None,
            fusion: None,
            limit: default_limit(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub node: Node,
    pub score: f32,
    pub lexical_score: Option<f32>,
    pub semantic_score: Option<f32>,
    pub lexical_rank: Option<usize>,
    pub semantic_rank: Option<usize>,
}

fn is_hangul(c: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&c)
}

/// 영문 코드 식별자(camelCase/PascalCase) + 한글 복합어(원형 + 2-gram) 통합 토크나이저
pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();

    for ch in text.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            emit_segment(&current, &mut tokens);
            current.clear();
        }
    }
    if !current.is_empty() {
        emit_segment(&current, &mut tokens);
    }

    tokens
}

fn emit_segment(seg: &str, out: &mut Vec<String>) {
    let lower_full = seg.to_lowercase();
    out.push(lower_full);

    let chars: Vec<char> = seg.chars().collect();
    let mut parts: Vec<String> = Vec::new();
    let mut buf = String::new();

    for i in 0..chars.len() {
        let c = chars[i];
        if i > 0 {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();

            let camel_boundary = prev.is_lowercase() && c.is_uppercase();
            let acronym_boundary =
                prev.is_uppercase() && c.is_uppercase() && next.is_some_and(|n| n.is_lowercase());
            let script_boundary = is_hangul(prev) != is_hangul(c);

            if camel_boundary || acronym_boundary || script_boundary {
                if !buf.is_empty() {
                    parts.push(buf.to_lowercase());
                    buf.clear();
                }
            }
        }
        buf.push(c);
    }
    if !buf.is_empty() {
        parts.push(buf.to_lowercase());
    }

    if parts.len() > 1 {
        for p in &parts {
            out.push(p.clone());
        }
    }

    for p in &parts {
        let p_chars: Vec<char> = p.chars().collect();
        if p_chars.len() >= 2 && p_chars.iter().all(|&c| is_hangul(c)) {
            for win in p_chars.windows(2) {
                let mut bg = String::with_capacity(6);
                bg.push(win[0]);
                bg.push(win[1]);
                out.push(bg);
            }
        }
    }
}

fn matches_filter(node: &Node, filter: &QueryFilter) -> bool {
    if let Some(ref proj) = filter.project {
        if &node.project != proj {
            return false;
        }
    }
    if let Some(ref projects) = filter.projects {
        if !projects.contains(&node.project) {
            return false;
        }
    }
    // 승인 전 제안은 상태를 지정해 찾을 때만 보인다.
    if filter.statuses.is_none() && is_proposal(node) {
        return false;
    }
    if let Some(ref types) = filter.node_types {
        if !types.contains(&node.node_type) {
            return false;
        }
    }
    if let Some(ref statuses) = filter.statuses {
        if !statuses.contains(&node.status) {
            return false;
        }
    }
    if let Some(ref required_tags) = filter.tags_all {
        for req in required_tags {
            if !node.tags.iter().any(|t| t == req) {
                return false;
            }
        }
    }
    true
}

/// 노드 한 버전(LSN)의 BM25 통계. 노드 본문은 LSN 단위로 불변이므로 재사용 가능하다.
#[derive(Debug)]
pub struct LexDoc {
    tf: HashMap<String, f32>,
    len: f32,
}

/// LSN -> 토큰 통계 캐시. 장기 실행 프로세스(serve, FFI 핸들)에서 반복 토크나이즈를 제거한다.
#[derive(Debug, Default)]
pub struct LexCache {
    docs: RwLock<HashMap<u64, Arc<LexDoc>>>,
}

impl LexCache {
    pub fn len(&self) -> usize {
        self.docs.read().map(|d| d.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn get_or_build(&self, lsn: u64, node: &Node) -> Arc<LexDoc> {
        if let Ok(docs) = self.docs.read() {
            if let Some(doc) = docs.get(&lsn) {
                return Arc::clone(doc);
            }
        }
        let mut tf: HashMap<String, f32> = HashMap::new();
        let mut len = 0.0f32;
        for_each_weighted_token(node, |token, weight| {
            *tf.entry(token).or_insert(0.0) += weight;
            len += weight;
        });
        let built = Arc::new(LexDoc { tf, len });
        if let Ok(mut docs) = self.docs.write() {
            docs.insert(lsn, Arc::clone(&built));
        }
        built
    }
}

/// 제목/태그 가중치 2, 본문 가중치 1로 토큰을 순회한다.
fn for_each_weighted_token(node: &Node, mut visit: impl FnMut(String, f32)) {
    for t in tokenize(&node.title) {
        visit(t, 2.0);
    }
    for tag in &node.tags {
        for t in tokenize(tag) {
            visit(t, 2.0);
        }
    }
    for t in tokenize(&node.content) {
        visit(t, 1.0);
    }
}

/// 질의어별 TF 벡터와 문서 길이. 캐시가 있으면 조회, 없으면 질의어만 세어 할당을 줄인다.
fn query_term_stats(
    lsn: u64,
    node: &Node,
    q_index: &HashMap<&str, usize>,
    cache: Option<&LexCache>,
) -> (Vec<f32>, f32) {
    let mut tfs = vec![0.0f32; q_index.len()];
    match cache {
        Some(cache) => {
            let doc = cache.get_or_build(lsn, node);
            for (term, &slot) in q_index {
                if let Some(&tf) = doc.tf.get(*term) {
                    tfs[slot] = tf;
                }
            }
            (tfs, doc.len)
        }
        None => {
            let mut len = 0.0f32;
            for_each_weighted_token(node, |token, weight| {
                if let Some(&slot) = q_index.get(token.as_str()) {
                    tfs[slot] += weight;
                }
                len += weight;
            });
            (tfs, len)
        }
    }
}

fn median(mut values: Vec<f32>) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f32::total_cmp);
    values[values.len() / 2]
}

pub fn execute_query(
    candidates: Vec<(u64, Node)>,
    vectors: &HashMap<(u64, String), Vec<f16>>,
    ir: &QueryIr,
) -> Vec<SearchHit> {
    execute_query_with(candidates.iter().map(|(lsn, node)| (*lsn, node)), vectors, ir, None)
}

/// 후보 노드를 복제하지 않고 참조로 받아 검색한다. `cache`가 있으면 LSN별 토큰 통계를 재사용한다.
pub fn execute_query_with<'a>(
    candidates: impl IntoIterator<Item = (u64, &'a Node)>,
    vectors: &HashMap<(u64, String), Vec<f16>>,
    ir: &QueryIr,
    cache: Option<&LexCache>,
) -> Vec<SearchHit> {
    if ir.limit == 0 {
        return Vec::new();
    }

    let filtered: Vec<(u64, &Node)> = candidates
        .into_iter()
        .filter(|(_, node)| matches_filter(node, &ir.filter))
        .collect();

    if filtered.is_empty() {
        return Vec::new();
    }

    let has_lexical = ir
        .lexical
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_semantic = ir
        .semantic_vector
        .as_ref()
        .is_some_and(|v| !v.is_empty());

    // 1) 정형 필터 단독 조회
    if !has_lexical && !has_semantic {
        let mut ordered = filtered;
        ordered.sort_by(|(_, a), (_, b)| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        return ordered
            .into_iter()
            .take(ir.limit)
            .map(|(_, node)| SearchHit {
                node: node.clone(),
                score: 1.0,
                lexical_score: None,
                semantic_score: None,
                lexical_rank: None,
                semantic_rank: None,
            })
            .collect();
    }

    // 2) BM25 Lexical 채널
    let mut lex_scores: HashMap<usize, f32> = HashMap::new();
    let mut lex_ranks: HashMap<usize, usize> = HashMap::new();

    if let Some(ref query_str) = ir.lexical {
        // 정렬된 질의어 순서로 합산해 부동소수점 결과를 실행마다 동일하게 고정한다.
        let q_terms: Vec<String> = tokenize(query_str)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        if !q_terms.is_empty() {
            let q_index: HashMap<&str, usize> = q_terms
                .iter()
                .enumerate()
                .map(|(slot, term)| (term.as_str(), slot))
                .collect();

            let n_docs = filtered.len() as f32;
            let mut doc_stats: Vec<(Vec<f32>, f32)> = Vec::with_capacity(filtered.len());
            let mut df = vec![0usize; q_terms.len()];
            let mut total_len = 0.0f32;

            for &(lsn, node) in &filtered {
                let (tfs, len) = query_term_stats(lsn, node, &q_index, cache);
                for (slot, &tf) in tfs.iter().enumerate() {
                    if tf > 0.0 {
                        df[slot] += 1;
                    }
                }
                total_len += len;
                doc_stats.push((tfs, len));
            }

            let avgdl = (total_len / n_docs).max(1.0);
            let mut ranked: Vec<(usize, f32)> = Vec::new();

            for (idx, (tfs, doc_len)) in doc_stats.iter().enumerate() {
                let mut score = 0.0f32;
                for (slot, &tf) in tfs.iter().enumerate() {
                    if tf > 0.0 {
                        let doc_freq = df[slot] as f32;
                        let idf = (((n_docs - doc_freq + 0.5) / (doc_freq + 0.5)) + 1.0).ln();
                        let denom = tf + BM25_K1 * (1.0 - BM25_B + BM25_B * (*doc_len / avgdl));
                        score += idf * ((tf * (BM25_K1 + 1.0)) / denom);
                    }
                }
                if score > 0.0 {
                    lex_scores.insert(idx, score);
                    ranked.push((idx, score));
                }
            }

            ranked.sort_by(|&(i1, s1), &(i2, s2)| {
                s2.total_cmp(&s1)
                    .then_with(|| filtered[i1].1.id.cmp(&filtered[i2].1.id))
            });
            for (rank0, (idx, _)) in ranked.into_iter().enumerate() {
                lex_ranks.insert(idx, rank0 + 1);
            }
        }
    }

    // 3) Exact f16 SIMD Cosine Semantic 채널
    let mut sem_scores: HashMap<usize, f32> = HashMap::new();
    let mut sem_ranks: HashMap<usize, usize> = HashMap::new();

    if let Some(ref raw_vec) = ir.semantic_vector {
        let q_norm = normalize_f32(raw_vec);
        let mut ranked: Vec<(usize, f32)> = Vec::new();

        for (idx, (lsn, _)) in filtered.iter().enumerate() {
            let stored_opt = match &ir.model_id {
                Some(model) => vectors.get(&(*lsn, model.clone())),
                None => vectors
                    .iter()
                    .find(|((v_lsn, _), v)| *v_lsn == *lsn && v.len() == q_norm.len())
                    .map(|(_, v)| v),
            };

            if let Some(stored) = stored_opt {
                if stored.len() == q_norm.len() {
                    let sim = dot_f32_f16(&q_norm, stored);
                    sem_scores.insert(idx, sim);
                    ranked.push((idx, sim));
                }
            }
        }

        ranked.sort_by(|&(i1, s1), &(i2, s2)| {
            s2.total_cmp(&s1)
                .then_with(|| filtered[i1].1.id.cmp(&filtered[i2].1.id))
        });
        for (rank0, (idx, _)) in ranked.into_iter().enumerate() {
            sem_ranks.insert(idx, rank0 + 1);
        }
    }

    // 4) 단일 채널 또는 RRF 결합
    let rrf_k = ir.rrf_k.unwrap_or(DEFAULT_RRF_K).max(1.0);
    let fusion = ir.fusion.unwrap_or_default();
    let top_lex = lex_scores.values().copied().fold(0.0f32, f32::max);
    // 벡터가 아직 없는 항목은 중간값으로 채운다. 0으로 두면 방금 저장한 항목이 항상 맨 뒤로 밀린다.
    let missing_sem = median(sem_scores.values().copied().collect());
    let mut active_indices: HashSet<usize> = HashSet::new();
    active_indices.extend(lex_ranks.keys().copied());
    active_indices.extend(sem_ranks.keys().copied());

    let mut merged: Vec<(usize, f32)> = active_indices
        .into_iter()
        .map(|idx| {
            let final_score = if let (Fusion::ScoreSum { lexical_weight }, true) = (fusion, has_semantic) {
                let lex = lex_scores.get(&idx).copied().unwrap_or(0.0);
                let lex_share = if top_lex > 0.0 { lex / top_lex } else { 0.0 };
                sem_scores.get(&idx).copied().unwrap_or(missing_sem) + lexical_weight * lex_share
            } else if has_lexical && has_semantic {
                let l = lex_ranks
                    .get(&idx)
                    .map(|&r| 1.0 / (rrf_k + r as f32))
                    .unwrap_or(0.0);
                let s = sem_ranks
                    .get(&idx)
                    .map(|&r| 1.0 / (rrf_k + r as f32))
                    .unwrap_or(0.0);
                l + s
            } else if has_lexical {
                *lex_scores.get(&idx).unwrap_or(&0.0)
            } else {
                *sem_scores.get(&idx).unwrap_or(&0.0)
            };
            (idx, final_score)
        })
        .collect();

    merged.sort_by(|&(i1, s1), &(i2, s2)| {
        s2.total_cmp(&s1)
            .then_with(|| filtered[i2].1.updated_at_ms.cmp(&filtered[i1].1.updated_at_ms))
            .then_with(|| filtered[i1].1.id.cmp(&filtered[i2].1.id))
    });

    merged
        .into_iter()
        .take(ir.limit)
        .map(|(idx, score)| SearchHit {
            node: filtered[idx].1.clone(),
            score,
            lexical_score: lex_scores.get(&idx).copied(),
            semantic_score: sem_scores.get(&idx).copied(),
            lexical_rank: lex_ranks.get(&idx).copied(),
            semantic_rank: sem_ranks.get(&idx).copied(),
        })
        .collect()
}