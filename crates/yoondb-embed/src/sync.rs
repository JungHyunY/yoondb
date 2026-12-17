use std::path::Path;

use serde::{Deserialize, Serialize};
use yoondb_core::{
    format_node_for_embedding, CompileRequest, CompiledContext, QueryIr, SearchHit, VectorPatch,
    YoonDb,
};

use crate::provider::{EmbedResult, EmbeddingProvider};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    pub processed: usize,
    pub committed_generation: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HybridQueryResponse {
    pub hits: Vec<SearchHit>,
    pub used_semantic: bool,
    pub degraded_offline: bool,
}

/// 락 분리형 임베딩 동기화:
/// 1) DB 오픈 -> 대기 노드 수집 -> DB 드롭(OS 락 해제)
/// 2) 락 없는 상태에서 HTTP 임베딩 API 호출
/// 3) DB 재오픈 -> VectorPatch 배치 원자적 커밋
pub fn sync_pending_embeddings_lock_free<P: AsRef<Path>>(
    db_path: P,
    branch: &str,
    provider: &dyn EmbeddingProvider,
    batch_size: usize,
) -> EmbedResult<SyncReport> {
    let pending = {
        let db = YoonDb::open(&db_path)?;
        db.pending_embeddings(branch, provider.model_id(), batch_size)?
    };

    if pending.is_empty() {
        return Ok(SyncReport {
            processed: 0,
            committed_generation: None,
        });
    }

    let texts: Vec<String> = pending
        .iter()
        .map(|(_, node)| format_node_for_embedding(node))
        .collect();

    let embeddings = provider.embed_batch(&texts)?;

    let patches: Vec<VectorPatch> = pending
        .into_iter()
        .zip(embeddings)
        .map(|((lsn, node), vec)| {
            VectorPatch::from_f32(node.id, lsn, provider.model_id(), &vec)
        })
        .collect();

    let count = patches.len();
    let receipt = {
        let mut db = YoonDb::open(&db_path)?;
        db.apply_vector_patches(patches)?
    };

    Ok(SyncReport {
        processed: count,
        committed_generation: Some(receipt.generation),
    })
}

/// 이미 열린 핸들 기준 동기화 (단일 프로세스/FFI 내부용)
pub fn sync_pending_embeddings_in_process(
    db: &mut YoonDb,
    branch: &str,
    provider: &dyn EmbeddingProvider,
    batch_size: usize,
) -> EmbedResult<SyncReport> {
    let pending = db.pending_embeddings(branch, provider.model_id(), batch_size)?;
    if pending.is_empty() {
        return Ok(SyncReport {
            processed: 0,
            committed_generation: None,
        });
    }

    let texts: Vec<String> = pending
        .iter()
        .map(|(_, node)| format_node_for_embedding(node))
        .collect();
    let embeddings = provider.embed_batch(&texts)?;

    let patches: Vec<VectorPatch> = pending
        .into_iter()
        .zip(embeddings)
        .map(|((lsn, node), vec)| {
            VectorPatch::from_f32(node.id, lsn, provider.model_id(), &vec)
        })
        .collect();

    let count = patches.len();
    let receipt = db.apply_vector_patches(patches)?;

    Ok(SyncReport {
        processed: count,
        committed_generation: Some(receipt.generation),
    })
}

/// 텍스트 질의를 임베딩해 하이브리드 검색 수행 (엔드포인트 장애 시 BM25/정형으로 무중단 폴백)
pub fn query_with_text(
    db: &YoonDb,
    mut ir: QueryIr,
    semantic_text: Option<&str>,
    provider: Option<&dyn EmbeddingProvider>,
) -> EmbedResult<HybridQueryResponse> {
    let mut used_semantic = ir.semantic_vector.is_some();
    let mut degraded_offline = false;

    if ir.semantic_vector.is_none() {
        if let (Some(text), Some(prov)) = (semantic_text, provider) {
            if !text.trim().is_empty() {
                match prov.embed_batch(&[text.to_string()]) {
                    Ok(mut vecs) if !vecs.is_empty() => {
                        ir.semantic_vector = Some(vecs.remove(0));
                        ir.model_id = Some(prov.model_id().to_string());
                        used_semantic = true;
                    }
                    Ok(_) | Err(_) => {
                        ir.semantic_vector = None;
                        degraded_offline = true;
                    }
                }
            }
        }
    }

    let hits = db.query(&ir)?;
    Ok(HybridQueryResponse {
        hits,
        used_semantic,
        degraded_offline,
    })
}

/// 락 밖에서 HTTP 임베딩 계산 후 Shared Read Lock으로 조회하는 동시성 안전 쿼리
pub fn query_with_text_lock_free<P: AsRef<Path>>(
    db_path: P,
    mut ir: QueryIr,
    semantic_text: Option<&str>,
    provider: Option<&dyn EmbeddingProvider>,
) -> EmbedResult<HybridQueryResponse> {
    let mut used_semantic = ir.semantic_vector.is_some();
    let mut degraded_offline = false;

    if ir.semantic_vector.is_none() {
        if let (Some(text), Some(prov)) = (semantic_text, provider) {
            if !text.trim().is_empty() {
                match prov.embed_batch(&[text.to_string()]) {
                    Ok(mut vecs) if !vecs.is_empty() => {
                        ir.semantic_vector = Some(vecs.remove(0));
                        ir.model_id = Some(prov.model_id().to_string());
                        used_semantic = true;
                    }
                    Ok(_) | Err(_) => {
                        ir.semantic_vector = None;
                        degraded_offline = true;
                    }
                }
            }
        }
    }

    let db = YoonDb::open_read_only(&db_path)?;
    let hits = db.query(&ir)?;
    Ok(HybridQueryResponse {
        hits,
        used_semantic,
        degraded_offline,
    })
}

/// 락 밖에서 HTTP 임베딩 계산 후 Shared Read Lock으로 결정론적 컨텍스트 컴파일
pub fn compile_context_lock_free<P: AsRef<Path>>(
    db_path: P,
    mut req: CompileRequest,
    semantic_text: Option<&str>,
    provider: Option<&dyn EmbeddingProvider>,
) -> EmbedResult<CompiledContext> {
    let mut degraded_offline = false;

    if req.query_vector.is_none() {
        let text_opt = semantic_text.or(req.query.as_deref());
        if let (Some(text), Some(prov)) = (text_opt, provider) {
            if !text.trim().is_empty() {
                match prov.embed_batch(&[text.to_string()]) {
                    Ok(mut vecs) if !vecs.is_empty() => {
                        req.query_vector = Some(vecs.remove(0));
                        req.model_id = Some(prov.model_id().to_string());
                    }
                    Ok(_) | Err(_) => {
                        req.query_vector = None;
                        degraded_offline = true;
                    }
                }
            }
        }
    }

    let db = YoonDb::open_read_only(&db_path)?;
    let mut compiled = db.compile_context(&req)?;
    compiled.degraded_offline = degraded_offline;
    Ok(compiled)
}