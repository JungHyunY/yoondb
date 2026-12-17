use serde_json::json;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use yoondb_core::{
    estimate_tokens, CompileProfile, CompileRequest, Edge, EdgeType, EmbedStatus, Node, NodeStatus,
    NodeType, TxMutation, YoonDb,
};

fn temp_db_path(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("yoondb_{name}_{nanos}.ydb"))
}

fn make_node(
    id: &str,
    node_type: NodeType,
    project: &str,
    title: &str,
    content: &str,
) -> Node {
    Node {
        id: id.to_string(),
        node_type,
        status: NodeStatus::Active,
        project: project.to_string(),
        title: title.to_string(),
        content: content.to_string(),
        tags: vec![],
        metadata: json!({}),
        embed_status: EmbedStatus::Pending,
        updated_at_ms: 1_700_000_000_000,
    }
}

fn make_edge(id: &str, from: &str, to: &str, edge_type: EdgeType) -> Edge {
    Edge {
        id: id.to_string(),
        from_node_id: from.to_string(),
        to_node_id: to.to_string(),
        edge_type,
        metadata: json!({}),
    }
}

#[test]
fn compiler_prunes_superseded_expands_1hop_and_renders_4_sections() {
    let db_path = temp_db_path("compiler_test");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed v0.2 nodes",
        vec![
            TxMutation::UpsertNode(make_node(
                "c-1",
                NodeType::Constraint,
                "*",
                "Zero SQL Injection",
                "Always use parameterized queries.",
            )),
            TxMutation::UpsertNode(make_node(
                "a-1",
                NodeType::Antipattern,
                "sample-app",
                "RFC Timeout",
                "Never call RFC synchronously inside UI thread.",
            )),
            TxMutation::UpsertNode(make_node(
                "e-1",
                NodeType::Exemplar,
                "sample-app",
                "RFC Wrapper",
                "Input: RFC transport -> Output: ZTR_QUEUE_WRAPPER",
            )),
            TxMutation::UpsertNode(make_node(
                "d-old",
                NodeType::Decision,
                "sample-app",
                "Old Transport Strategy",
                "RFC direct transport over HTTP.",
            )),
            TxMutation::UpsertNode(make_node(
                "d-new",
                NodeType::Decision,
                "sample-app",
                "New Transport Strategy",
                "RFC queued background transport via ZTR_QUEUE.",
            )),
            TxMutation::UpsertNode(make_node(
                "f-dep",
                NodeType::Fact,
                "sample-app",
                "ZTR_QUEUE Table",
                "Table ZTR_QUEUE stores pending RFC payloads.",
            )),
            TxMutation::UpsertEdge(make_edge(
                "edge-sup",
                "d-old",
                "d-new",
                EdgeType::SupersededBy,
            )),
            TxMutation::UpsertEdge(make_edge(
                "edge-dep",
                "d-new",
                "f-dep",
                EdgeType::DependsOn,
            )),
        ],
    )
    .unwrap();

    let req = CompileRequest {
        project: Some("sample-app".to_string()),
        query: Some("RFC transport".to_string()),
        limit: Some(1),
        max_antipatterns: 2,
        max_exemplars: Some(1),
        max_hops: 1,
        max_tokens: Some(1500),
        ..Default::default()
    };

    let compiled = db.compile_context(&req).unwrap();

    assert_eq!(compiled.pruned_superseded_count, 1);
    assert_eq!(compiled.graph_expanded_count, 1);
    assert!(!compiled.included_ids.contains(&"d-old".to_string()));
    assert!(compiled.included_ids.contains(&"c-1".to_string()));
    assert!(compiled.included_ids.contains(&"a-1".to_string()));
    assert!(compiled.included_ids.contains(&"e-1".to_string()));
    assert!(compiled.included_ids.contains(&"d-new".to_string()));
    assert!(compiled.included_ids.contains(&"f-dep".to_string()));
    assert!(compiled.markdown.contains("## [MUST OBEY]"));
    assert!(compiled.markdown.contains("## [AVOID]"));
    assert!(compiled.markdown.contains("## [REFERENCE EXAMPLES]"));
    assert!(compiled.markdown.contains("## [CONTEXT]"));
}

#[test]
fn compiler_truncates_oversized_node_with_marker_and_respects_budget() {
    let db_path = temp_db_path("budget_test");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    let long_body = "한글과English혼합텍스트 ".repeat(120);
    db.commit(
        "main",
        "oversized node",
        vec![TxMutation::UpsertNode(make_node(
            "d-big",
            NodeType::Decision,
            "proj",
            "Big Decision",
            &long_body,
        ))],
    )
    .unwrap();

    let req = CompileRequest {
        project: Some("proj".to_string()),
        max_tokens: Some(120),
        ..Default::default()
    };

    let compiled = db.compile_context(&req).unwrap();
    assert!(compiled.markdown.contains("...[truncated]"));
    assert!(estimate_tokens(&long_body) > 120);
    assert!(compiled.estimated_tokens <= 180);
}

#[test]
fn compiler_guards_cyclic_edges_korean_utf8_and_profile_budgets() {
    let db_path = temp_db_path("profile_cycle_utf8");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    let korean_only = "가나다라마바사아자차카타파하".repeat(40);
    db.commit(
        "main",
        "cycle and profiles",
        vec![
            TxMutation::UpsertNode(make_node(
                "node-a",
                NodeType::Decision,
                "p",
                "Cycle A",
                &korean_only,
            )),
            TxMutation::UpsertNode(make_node(
                "node-b",
                NodeType::Fact,
                "p",
                "Cycle B",
                "Cyclic dependency target B.",
            )),
            TxMutation::UpsertEdge(make_edge("e-ab", "node-a", "node-b", EdgeType::DependsOn)),
            TxMutation::UpsertEdge(make_edge("e-ba", "node-b", "node-a", EdgeType::DependsOn)),
            TxMutation::UpsertNode(make_node(
                "ex-1",
                NodeType::Exemplar,
                "p",
                "Exemplar 1",
                "가나다라마바사 예시 1",
            )),
            TxMutation::UpsertNode(make_node(
                "ex-2",
                NodeType::Exemplar,
                "p",
                "Exemplar 2",
                "가나다라마바사 예시 2",
            )),
            TxMutation::UpsertNode(make_node(
                "ex-3",
                NodeType::Exemplar,
                "p",
                "Exemplar 3",
                "가나다라마바사 예시 3",
            )),
        ],
    )
    .unwrap();

    // 1) Cyclic A <-> B + Korean UTF-8 truncation safety
    let cycle_res = db
        .compile_context(&CompileRequest {
            project: Some("p".to_string()),
            query: Some("Cycle".to_string()),
            limit: Some(1),
            max_hops: 2,
            max_tokens: Some(80),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(cycle_res.graph_expanded_count, 1);
    assert!(cycle_res.markdown.contains("...[truncated]"));
    assert!(std::str::from_utf8(cycle_res.markdown.as_bytes()).is_ok());

    // 2) Agent vs SmallLlm profile defaults (agent: max_exemplars=1, small_llm: max_exemplars=3)
    let agent_res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Agent,
            project: Some("p".to_string()),
            query: Some("가나다라마바사".to_string()),
            ..Default::default()
        })
        .unwrap();
    let small_res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::SmallLlm,
            project: Some("p".to_string()),
            query: Some("가나다라마바사".to_string()),
            ..Default::default()
        })
        .unwrap();

    let agent_ex_count = agent_res
        .included_ids
        .iter()
        .filter(|id| id.starts_with("ex-"))
        .count();
    let small_ex_count = small_res
        .included_ids
        .iter()
        .filter(|id| id.starts_with("ex-"))
        .count();

    assert_eq!(agent_ex_count, 1);
    assert_eq!(small_ex_count, 3);
    let _ = std::fs::remove_file(&db_path);
}
