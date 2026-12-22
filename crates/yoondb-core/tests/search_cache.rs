use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use yoondb_core::search::{execute_query, execute_query_with, LexCache};
use yoondb_core::{EmbedStatus, Node, NodeStatus, NodeType, QueryIr, TxMutation, YoonDb};

fn temp_db_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("yoondb_search_{}_{}.ydb", std::process::id(), name));
    let _ = fs::remove_file(&p);
    p
}

fn node(id: &str, title: &str, content: &str, tags: &[&str]) -> Node {
    Node {
        id: id.to_string(),
        node_type: NodeType::Fact,
        status: NodeStatus::Active,
        project: "p".to_string(),
        title: title.to_string(),
        content: content.to_string(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        metadata: serde_json::json!({}),
        embed_status: EmbedStatus::Skipped,
        updated_at_ms: 1,
    }
}

fn corpus() -> Vec<(u64, Node)> {
    vec![
        (1, node("a", "cacheReadTier 정책", "캐시 조회는 읽기 전용이다. SELECT only.", &["cache"])),
        (2, node("b", "결제 승인 한도", "승인 금액 한도는 500만 원이다.", &["payment", "limit"])),
        (3, node("c", "UTC timestamps", "Store timestamps as UTC ISO-8601 only.", &["time"])),
        (4, node("d", "캐시 무효화", "cache invalidation runs after payment 승인.", &["cache", "payment"])),
        (5, node("e", "unrelated", "nothing to see here", &[])),
    ]
}

fn lexical_ir(q: &str) -> QueryIr {
    QueryIr {
        lexical: Some(q.to_string()),
        ..QueryIr::default()
    }
}

#[test]
fn cached_query_returns_same_hits_as_uncached_query() {
    let docs = corpus();
    let vectors = HashMap::new();
    let cache = LexCache::default();

    for q in ["cache 승인", "cacheReadTier", "UTC ISO payment 한도 캐시", "없는단어"] {
        let ir = lexical_ir(q);
        let baseline = execute_query(docs.clone(), &vectors, &ir);
        let cold = execute_query_with(docs.iter().map(|(l, n)| (*l, n)), &vectors, &ir, None);
        let first = execute_query_with(docs.iter().map(|(l, n)| (*l, n)), &vectors, &ir, Some(&cache));
        let second = execute_query_with(docs.iter().map(|(l, n)| (*l, n)), &vectors, &ir, Some(&cache));

        assert_eq!(baseline, cold, "uncached path diverged for {q:?}");
        assert_eq!(baseline, first, "first cached call diverged for {q:?}");
        assert_eq!(baseline, second, "warm cached call diverged for {q:?}");
    }
    assert_eq!(cache.len(), docs.len());
}

#[test]
fn lexical_scores_are_bit_identical_across_repeated_runs() {
    let docs = corpus();
    let vectors = HashMap::new();
    let ir = lexical_ir("cache payment 승인 한도 UTC timestamps 캐시 조회 SELECT");

    let reference: Vec<(String, u32)> = execute_query(docs.clone(), &vectors, &ir)
        .into_iter()
        .map(|h| (h.node.id, h.score.to_bits()))
        .collect();

    for _ in 0..200 {
        let again: Vec<(String, u32)> = execute_query(docs.clone(), &vectors, &ir)
            .into_iter()
            .map(|h| (h.node.id, h.score.to_bits()))
            .collect();
        assert_eq!(reference, again);
    }
}

#[test]
fn engine_query_reflects_updated_node_content_after_warm_cache() {
    let path = temp_db_path("stale");
    let mut db = YoonDb::open(&path).unwrap();
    db.commit(
        "main",
        "v1",
        vec![TxMutation::UpsertNode(node("a", "alpha", "original zebra text", &[]))],
    )
    .unwrap();

    assert_eq!(db.query(&lexical_ir("zebra")).unwrap().len(), 1);

    db.commit(
        "main",
        "v2",
        vec![TxMutation::UpsertNode(node("a", "alpha", "rewritten giraffe text", &[]))],
    )
    .unwrap();

    assert!(db.query(&lexical_ir("zebra")).unwrap().is_empty());
    let hits = db.query(&lexical_ir("giraffe")).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].node.content, "rewritten giraffe text");

    drop(db);
    let _ = fs::remove_file(&path);
}
