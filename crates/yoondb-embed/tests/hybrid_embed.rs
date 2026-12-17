use std::fs;
use std::path::PathBuf;

use serde_json::json;
use yoondb_core::{
    CompileRequest, EmbedStatus, Node, NodeStatus, NodeType, QueryFilter, QueryIr, TxMutation,
    YoonDb,
};
use yoondb_embed::{
    compile_context_lock_free, query_with_text, sync_pending_embeddings_lock_free, EmbedError,
    EmbedResult, EmbeddingProvider,
};

fn temp_db_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("yoondb_p2_{}_{}.ydb", std::process::id(), name));
    let _ = fs::remove_file(&p);
    p
}

fn make_node(id: &str, project: &str, status: NodeStatus, title: &str, content: &str) -> Node {
    Node {
        id: id.to_string(),
        node_type: NodeType::Decision,
        status,
        project: project.to_string(),
        title: title.to_string(),
        content: content.to_string(),
        tags: vec!["core".to_string()],
        metadata: json!({}),
        embed_status: EmbedStatus::Pending,
        updated_at_ms: 1_700_000_000_000,
    }
}

/// 4차원 결정론적 모의 임베더 (축0: SAP/ABAP, 축1: DB/스토리지, 축2: UI/디자인, 축3: 네트워크)
struct DeterministicEmbedder;

impl EmbeddingProvider for DeterministicEmbedder {
    fn model_id(&self) -> &str {
        "mock-embed-v1"
    }

    fn embed_batch(&self, texts: &[String]) -> EmbedResult<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| {
                let low = t.to_lowercase();
                let sap = if low.contains("abap") || low.contains("rfc") || low.contains("내부테이블") || low.contains("오탐") {
                    1.0
                } else {
                    0.05
                };
                let db = if low.contains("superblock") || low.contains("fsync") || low.contains("스토리지") {
                    1.0
                } else {
                    0.05
                };
                let ui = if low.contains("yds") || low.contains("토큰") || low.contains("바텀시트") {
                    1.0
                } else {
                    0.05
                };
                vec![sap, db, ui, 0.1]
            })
            .collect())
    }
}

struct OfflineEmbedder;

impl EmbeddingProvider for OfflineEmbedder {
    fn model_id(&self) -> &str {
        "offline-ollama"
    }

    fn embed_batch(&self, _texts: &[String]) -> EmbedResult<Vec<Vec<f32>>> {
        Err(EmbedError::Http("connection refused".to_string()))
    }
}

#[test]
fn hybrid_rrf_search_and_lock_free_vector_sync() {
    let path = temp_db_path("hybrid_rrf");

    {
        let mut db = YoonDb::open(&path).unwrap();
        db.commit(
            "main",
            "seed knowledge",
            vec![
                TxMutation::UpsertNode(make_node(
                    "n1",
                    "SampleApp",
                    NodeStatus::Active,
                    "StatementClassifier 내부테이블 오탐 방지",
                    "MODIFY itab 같은 내부테이블 쓰기를 DB 쓰기로 오분류하지 않도록 차단",
                )),
                TxMutation::UpsertNode(make_node(
                    "n2",
                    "SampleApp",
                    NodeStatus::Superseded,
                    "StatementClassifier 구버전 규칙",
                    "구버전 내부테이블 판별 로직 (폐기됨)",
                )),
                TxMutation::UpsertNode(make_node(
                    "n3",
                    "YoonDB",
                    NodeStatus::Active,
                    "Superblock A/B 2-Barrier fsync",
                    "단일 파일 스토리지 크래시 복구 설계",
                )),
                TxMutation::UpsertNode(make_node(
                    "n4",
                    "YDS",
                    NodeStatus::Active,
                    "YDS Light 디자인 토큰",
                    "모바일 바텀시트 모달 적용",
                )),
            ],
        )
        .unwrap();
    }

    // 1) 락 분리형 임베딩 동기화 실행 (4개 노드 -> 4개 VectorPatch 커밋)
    let embedder = DeterministicEmbedder;
    let rep1 = sync_pending_embeddings_lock_free(&path, "main", &embedder, 10).unwrap();
    assert_eq!(rep1.processed, 4);
    assert!(rep1.committed_generation.is_some());

    // 2) 재실행 시 이미 벡터가 존재하므로 0건 처리 (멱등성 검증)
    let rep2 = sync_pending_embeddings_lock_free(&path, "main", &embedder, 10).unwrap();
    assert_eq!(rep2.processed, 0);
    assert!(rep2.committed_generation.is_none());

    // 3) 재오픈 후 정형(Active) + 영문 심볼/한글 복합어 BM25 + 벡터 RRF 검색
    let db = YoonDb::open(&path).unwrap();
    let ir = QueryIr {
        branch: "main".to_string(),
        filter: QueryFilter {
            statuses: Some(vec![NodeStatus::Active]),
            ..Default::default()
        },
        lexical: Some("StatementClassifier 내부테이블에서".to_string()),
        limit: 5,
        ..Default::default()
    };

    let res = query_with_text(
        &db,
        ir,
        Some("ABAP 내부테이블 DB 오탐 차단 규칙"),
        Some(&embedder),
    )
    .unwrap();

    assert!(res.used_semantic);
    assert!(!res.degraded_offline);
    assert!(!res.hits.is_empty());
    // Superseded인 n2는 필터링되고, n1이 1위로 부상해야 함
    assert_eq!(res.hits[0].node.id, "n1");
    assert!(res.hits[0].lexical_score.is_some());
    assert!(res.hits[0].semantic_score.is_some());
    assert!(res.hits.iter().all(|h| h.node.id != "n2"));

    drop(db);
    let _ = fs::remove_file(&path);
}

#[test]
fn offline_embedding_endpoint_falls_back_gracefully_to_bm25() {
    let path = temp_db_path("offline_fallback");

    {
        let mut db = YoonDb::open(&path).unwrap();
        db.commit(
            "main",
            "seed",
            vec![TxMutation::UpsertNode(make_node(
                "n1",
                "YoonDB",
                NodeStatus::Active,
                "DoubleBufferedSuperblock",
                "크래시 복구용 이중화 슈퍼블록",
            ))],
        )
        .unwrap();
    }

    let db = YoonDb::open(&path).unwrap();
    let ir = QueryIr {
        lexical: Some("슈퍼블록".to_string()),
        ..Default::default()
    };

    let offline = OfflineEmbedder;
    let res = query_with_text(&db, ir, Some("크래시 복구"), Some(&offline)).unwrap();

    assert!(!res.used_semantic);
    assert!(res.degraded_offline);
    assert_eq!(res.hits.len(), 1);
    assert_eq!(res.hits[0].node.id, "n1");

    drop(db);
    let _ = fs::remove_file(&path);
}

#[test]
fn compile_context_lock_free_offline_fallback() {
    let path = temp_db_path("compile_offline_fallback");

    {
        let mut db = YoonDb::open(&path).unwrap();
        db.commit(
            "main",
            "seed",
            vec![
                TxMutation::UpsertNode(Node {
                    id: "c1".to_string(),
                    node_type: NodeType::Constraint,
                    status: NodeStatus::Active,
                    project: "YoonDB".to_string(),
                    title: "Lock Free Rule".to_string(),
                    content: "Never hold file lock across HTTP calls.".to_string(),
                    tags: vec![],
                    metadata: serde_json::json!({}),
                    embed_status: EmbedStatus::Pending,
                    updated_at_ms: 1_700_000_000_000,
                }),
                TxMutation::UpsertNode(make_node(
                    "n1",
                    "YoonDB",
                    NodeStatus::Active,
                    "DoubleBufferedSuperblock",
                    "크래시 복구용 이중화 슈퍼블록",
                )),
            ],
        )
        .unwrap();
    }

    let offline = OfflineEmbedder;
    let req = CompileRequest {
        project: Some("YoonDB".to_string()),
        query: Some("슈퍼블록".to_string()),
        ..Default::default()
    };

    let compiled = compile_context_lock_free(&path, req, Some("크래시 복구"), Some(&offline)).unwrap();
    assert!(compiled.degraded_offline);
    assert!(compiled.included_ids.contains(&"c1".to_string()));
    assert!(compiled.included_ids.contains(&"n1".to_string()));
    assert!(compiled.markdown.contains("## [MUST OBEY]"));

    let _ = fs::remove_file(&path);
}