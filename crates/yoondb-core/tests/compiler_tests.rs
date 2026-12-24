use serde_json::json;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use yoondb_core::{
    estimate_tokens, CompileFormat, CompileProfile, CompileRequest, Edge, EdgeType, EmbedStatus,
    ExplainDecision, ExplainReason, Node, NodeStatus, NodeType, TxMutation, YoonDb,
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
        max_antipatterns: Some(2),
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

fn make_node_meta(
    id: &str,
    node_type: NodeType,
    project: &str,
    title: &str,
    content: &str,
    tags: Vec<&str>,
    metadata: serde_json::Value,
) -> Node {
    Node {
        id: id.to_string(),
        node_type,
        status: NodeStatus::Active,
        project: project.to_string(),
        title: title.to_string(),
        content: content.to_string(),
        tags: tags.into_iter().map(|s| s.to_string()).collect(),
        metadata,
        embed_status: EmbedStatus::Pending,
        updated_at_ms: 1_700_000_000_000,
    }
}

#[test]
fn compact_prefers_english_compact_text_over_korean_body() {
    let db_path = temp_db_path("compact_text");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed compact_text",
        vec![TxMutation::UpsertNode(make_node_meta(
            "c-eng",
            NodeType::Constraint,
            "orm-app",
            "UTF-8 Rule",
            "모든 문자열 타임스탬프는 반드시 UTC ISO-8601 형식으로 저장해야 하며 로컬 타임존을 섞으면 안 된다.",
            vec!["utc"],
            json!({ "compact_text": "Store timestamps as UTC ISO-8601 only." }),
        ))],
    )
    .unwrap();

    let res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(res.format, CompileFormat::Dense);
    assert_eq!(res.stats.compact_text_hits, 1);
    assert!(res.markdown.contains("Store timestamps as UTC ISO-8601 only."));
    assert!(!res.markdown.contains("로컬 타임존"));
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compact_falls_back_to_deterministic_truncation_without_compact_text() {
    let db_path = temp_db_path("compact_trunc");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    let long_rule = "Always validate input bounds before allocating buffers and never trust unverified external lengths in memory copy operations across boundaries or unguarded pointer offsets in FFI layers when handling untrusted payloads.";
    db.commit(
        "main",
        "seed long node",
        vec![TxMutation::UpsertNode(make_node_meta(
            "c-long",
            NodeType::Constraint,
            "orm-app",
            "Bounds",
            long_rule,
            vec!["safety"],
            json!({}),
        ))],
    )
    .unwrap();

    let res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(res.stats.compact_text_hits, 0);
    assert_eq!(res.stats.truncated_nodes_count, 1);
    assert!(res.markdown.contains("..."));
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compact_strips_exemplar_notes_and_formats_io_pair() {
    let db_path = temp_db_path("compact_ex");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed exemplar",
        vec![TxMutation::UpsertNode(make_node_meta(
            "ex-1",
            NodeType::Exemplar,
            "orm-app",
            "Cache Read",
            "SELECT id FROM cache_tbl => {\"tier\":\"read_only\",\"is_db_write\":false}",
            vec!["sql"],
            json!({ "reason": "extra verbose explanation to omit", "notes": "internal note" }),
        ))],
    )
    .unwrap();

    let dense_res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            query: Some("cache_tbl".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert!(dense_res
        .markdown
        .contains("E:\n- `SELECT id FROM cache_tbl` => {\"tier\":\"read_only\",\"is_db_write\":false}"));
    assert!(!dense_res.markdown.contains("verbose explanation"));

    let xml_res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            format: Some(CompileFormat::Xml),
            project: Some("orm-app".to_string()),
            query: Some("cache_tbl".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(xml_res
        .markdown
        .contains("<e in=\"SELECT id FROM cache_tbl\">{\"tier\":\"read_only\",\"is_db_write\":false}</e>"));
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compact_enforces_anti_oversteering_max_per_tag() {
    let db_path = temp_db_path("compact_tag_cap");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed antipatterns",
        vec![
            TxMutation::UpsertNode(make_node_meta(
                "ap-1",
                NodeType::Antipattern,
                "orm-app",
                "Cache Trap 1",
                "Avoid marking cache read as write 1.",
                vec!["cache"],
                json!({}),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "ap-2",
                NodeType::Antipattern,
                "orm-app",
                "Cache Trap 2",
                "Avoid marking cache read as write 2.",
                vec!["cache"],
                json!({}),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "ap-3",
                NodeType::Antipattern,
                "orm-app",
                "Lock Trap",
                "Avoid holding exclusive lock over network.",
                vec!["locking"],
                json!({}),
            )),
        ],
    )
    .unwrap();

    let res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(res.stats.deduped_by_tag_count, 1);
    let ap_count = res
        .included_ids
        .iter()
        .filter(|id| id.starts_with("ap-"))
        .count();
    assert_eq!(ap_count, 2);
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compact_disables_1hop_by_default_and_caps_budget() {
    let db_path = temp_db_path("compact_no_1hop");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed 1hop",
        vec![
            TxMutation::UpsertNode(make_node_meta(
                "d-core",
                NodeType::Decision,
                "orm-app",
                "Core Policy",
                "Use pooled worker connections.",
                vec!["pool"],
                json!({}),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "f-prereq",
                NodeType::Fact,
                "orm-app",
                "Prereq Spec",
                "Pool size defaults to 16.",
                vec!["pool"],
                json!({}),
            )),
            TxMutation::UpsertEdge(make_edge("e-dep", "d-core", "f-prereq", EdgeType::DependsOn)),
        ],
    )
    .unwrap();

    let res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            query: Some("pooled worker".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(res.graph_expanded_count, 0);
    assert!(!res.included_ids.contains(&"f-prereq".to_string()));
    assert!(res.estimated_tokens <= 300);
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compact_stable_prefix_sort_preserves_prefix_hash_under_score_jitter() {
    let db_path = temp_db_path("compact_hash");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed rules",
        vec![
            TxMutation::UpsertNode(make_node_meta(
                "c-alpha",
                NodeType::Constraint,
                "orm-app",
                "Alpha",
                "Alpha invariant.",
                vec![],
                json!({ "priority": 10 }),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "c-beta",
                NodeType::Constraint,
                "orm-app",
                "Beta",
                "Beta invariant.",
                vec![],
                json!({ "priority": 20 }),
            )),
        ],
    )
    .unwrap();

    let r1 = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            query: Some("Alpha".to_string()),
            ..Default::default()
        })
        .unwrap();
    let r2 = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            query: Some("Beta".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(r1.stats.prefix_hash.len(), 16);
    assert_eq!(r1.stats.prefix_hash, r2.stats.prefix_hash);
    assert!(r1.markdown.find("Beta invariant.").unwrap() < r1.markdown.find("Alpha invariant.").unwrap());
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compact_supports_format_override_dense_xml_markdown() {
    let db_path = temp_db_path("compact_formats");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed format test",
        vec![TxMutation::UpsertNode(make_node_meta(
            "c-fmt",
            NodeType::Constraint,
            "orm-app",
            "Format Rule",
            "Keep output deterministic.",
            vec![],
            json!({}),
        ))],
    )
    .unwrap();

    let dense = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(dense.markdown.starts_with("R:\n- Keep output deterministic."));
    assert!(!dense.markdown.contains("X:"));

    let xml = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            format: Some(CompileFormat::Xml),
            project: Some("orm-app".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        xml.markdown,
        "<context><rules><r>Keep output deterministic.</r></rules></context>"
    );

    let md = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            format: Some(CompileFormat::Markdown),
            project: Some("orm-app".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(md.markdown.contains("## [MUST OBEY]"));
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn legacy_v030_request_json_deserializes_with_defaults() {
    let raw = r#"{"profile":"small_llm","project":"sample","query":"test","limit":4}"#;
    let req: CompileRequest = serde_json::from_str(raw).unwrap();
    assert_eq!(req.profile, CompileProfile::SmallLlm);
    assert_eq!(req.format, None);
    assert_eq!(req.limit, Some(4));
    assert_eq!(req.max_per_tag, None);
    assert_eq!(req.include_1hop, None);
    assert_eq!(req.stable_prefix_sort, None);
}

#[test]
fn first_sentence_skips_ellipsis_in_antipattern() {
    let db_path = temp_db_path("compact_ellipsis_ap");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed ellipsis",
        vec![TxMutation::UpsertNode(make_node_meta(
            "ap-ell",
            NodeType::Antipattern,
            "orm-app",
            "Select Ellipsis",
            "SELECT ... INTO TABLE cache_tbl must be read_only. Secondary note.",
            vec!["sql"],
            json!({}),
        ))],
    )
    .unwrap();

    let res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            query: Some("SELECT".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert!(res
        .markdown
        .contains("SELECT ... INTO TABLE cache_tbl must be read_only."));
    assert!(!res.markdown.contains("Secondary note."));
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compact_preserves_db_write_boolean_within_node_cap() {
    let db_path = temp_db_path("compact_40tok");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed db_write rule",
        vec![TxMutation::UpsertNode(make_node_meta(
            "c-dbw",
            NodeType::Constraint,
            "orm-app",
            "DB Write",
            "Only transparent zt_*/zmm_*/zfi_* writes (no INTO TABLE) or COMMIT_TX => db_write, is_db_write=true.",
            vec!["db_write"],
            json!({ "compact_text": "Only transparent zt_*/zmm_*/zfi_* writes (no INTO TABLE) or COMMIT_TX => db_write, is_db_write=true." }),
        ))],
    )
    .unwrap();

    let res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("orm-app".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(res.stats.truncated_nodes_count, 0);
    assert!(res.markdown.contains("is_db_write=true."));
    assert!(res.stats.compile_ms >= 0.0);
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compiler_excludes_archived_nodes_and_restores_them() {
    let db_path = temp_db_path("archived_filter");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    // Seed 2 active nodes (one without metadata.status for backward compat)
    db.commit(
        "main",
        "seed active",
        vec![
            TxMutation::UpsertNode(make_node_meta(
                "c-keep",
                NodeType::Constraint,
                "app",
                "Keep Rule",
                "Always use UTC timestamps.",
                vec!["time"],
                json!({}),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "c-arch",
                NodeType::Constraint,
                "app",
                "Archive Rule",
                "Deprecated legacy formatting rule.",
                vec!["legacy"],
                json!({}),
            )),
        ],
    )
    .unwrap();

    let before = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("app".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(before.included_ids.contains(&"c-keep".to_string()));
    assert!(before.included_ids.contains(&"c-arch".to_string()));

    // Archive via metadata.status = "archived" while keeping NodeStatus::Active to verify metadata filter directly
    db.commit(
        "main",
        "archive metadata",
        vec![TxMutation::UpsertNode(make_node_meta(
            "c-arch",
            NodeType::Constraint,
            "app",
            "Archive Rule",
            "Deprecated legacy formatting rule.",
            vec!["legacy"],
            json!({ "status": "archived" }),
        ))],
    )
    .unwrap();

    let archived = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("app".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(archived.included_ids.contains(&"c-keep".to_string()));
    assert!(!archived.included_ids.contains(&"c-arch".to_string()));
    assert!(!archived.markdown.contains("Deprecated legacy"));
    assert_ne!(before.stats.prefix_hash, archived.stats.prefix_hash);

    // Restore to metadata.status = "active"
    db.commit(
        "main",
        "restore metadata",
        vec![TxMutation::UpsertNode(make_node_meta(
            "c-arch",
            NodeType::Constraint,
            "app",
            "Archive Rule",
            "Deprecated legacy formatting rule.",
            vec!["legacy"],
            json!({ "status": "active" }),
        ))],
    )
    .unwrap();

    let restored = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("app".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(restored.included_ids.contains(&"c-arch".to_string()));
    assert_eq!(before.stats.prefix_hash, restored.stats.prefix_hash);

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compile_explain_reports_included_and_excluded_reasons() {
    let db_path = temp_db_path("explain_reasons");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed explain nodes",
        vec![
            TxMutation::UpsertNode(make_node_meta(
                "r-keep",
                NodeType::Constraint,
                "app",
                "Keep Rule",
                "Always use UTC timestamps.",
                vec!["time"],
                json!({ "compact_text": "Use UTC timestamps.", "priority": 5, "actor_id": "user:pm" }),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "r-arch",
                NodeType::Constraint,
                "app",
                "Archived Rule",
                "Legacy formatting rule.",
                vec!["legacy"],
                json!({ "status": "archived" }),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "r-other-proj",
                NodeType::Constraint,
                "other",
                "Other Project Rule",
                "Only applies to other project.",
                vec!["misc"],
                json!({}),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "r-old",
                NodeType::Constraint,
                "app",
                "Old Rule",
                "Superseded old rule.",
                vec!["time"],
                json!({}),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "ap-1",
                NodeType::Antipattern,
                "app",
                "Avoid Trap 1",
                "Never skip input bounds checks.",
                vec!["sec"],
                json!({ "compact_text": "Check input bounds.", "priority": 3 }),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "ap-2",
                NodeType::Antipattern,
                "app",
                "Avoid Trap 2",
                "Never skip output escaping.",
                vec!["sec"],
                json!({ "compact_text": "Escape outputs.", "priority": 1 }),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "r-budget",
                NodeType::Constraint,
                "app",
                "Huge Rule",
                "A very long constraint text that exceeds the tiny token budget cap easily when packed after higher priority rules.",
                vec!["long"],
                json!({ "priority": 0 }),
            )),
            TxMutation::UpsertEdge(Edge {
                id: "edge-sup-1".to_string(),
                from_node_id: "r-old".to_string(),
                to_node_id: "r-keep".to_string(),
                edge_type: EdgeType::SupersededBy,
                metadata: json!({}),
            }),
        ],
    )
    .unwrap();

    let res = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("app".to_string()),
            max_tokens: Some(45),
            include_explain: true,
            ..Default::default()
        })
        .unwrap();

    assert!(!res.explain.is_empty());
    let find = |id: &str| res.explain.iter().find(|e| e.id == id).unwrap();

    let keep = find("r-keep");
    assert_eq!(keep.decision, ExplainDecision::Included);
    assert_eq!(keep.reason, ExplainReason::Selected);
    assert_eq!(keep.actor_id.as_deref(), Some("user:pm"));
    assert!(keep.rank.is_some());

    let arch = find("r-arch");
    assert_eq!(arch.decision, ExplainDecision::Excluded);
    assert_eq!(arch.reason, ExplainReason::Archived);

    let other = find("r-other-proj");
    assert_eq!(other.decision, ExplainDecision::Excluded);
    assert_eq!(other.reason, ExplainReason::ProjectOrTagFiltered);

    let old = find("r-old");
    assert_eq!(old.decision, ExplainDecision::Excluded);
    assert_eq!(old.reason, ExplainReason::Superseded);

    let ap2 = find("ap-2");
    assert_eq!(ap2.decision, ExplainDecision::Excluded);
    assert_eq!(ap2.reason, ExplainReason::TagCapExceeded);

    let budget = find("r-budget");
    assert_eq!(budget.decision, ExplainDecision::Excluded);
    assert!(
        budget.reason == ExplainReason::TokenBudgetExceeded
            || budget.reason == ExplainReason::ChannelLimitExceeded
    );

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compile_explain_preserves_deterministic_output_and_prefix_hash() {
    let db_path = temp_db_path("explain_determinism");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed determinism",
        vec![
            TxMutation::UpsertNode(make_node_meta(
                "r-1",
                NodeType::Constraint,
                "app",
                "Rule 1",
                "Return strict JSON with no markdown fences.",
                vec!["json"],
                json!({ "compact_text": "Return raw JSON only.", "priority": 4 }),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "r-2",
                NodeType::Constraint,
                "app",
                "Rule 2",
                "Keep responses concise and deterministic.",
                vec!["style"],
                json!({ "compact_text": "Be concise.", "priority": 2 }),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "ap-1",
                NodeType::Antipattern,
                "app",
                "Avoid Fence",
                "Never wrap JSON in code blocks.",
                vec!["json"],
                json!({ "compact_text": "No markdown fences.", "priority": 3 }),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "ap-2",
                NodeType::Antipattern,
                "app",
                "Avoid Filler",
                "Never add greetings.",
                vec!["json"],
                json!({ "compact_text": "No greetings.", "priority": 1 }),
            )),
            TxMutation::UpsertNode(make_node_meta(
                "r-3",
                NodeType::Constraint,
                "app",
                "Rule 3 Overflow",
                "Extra constraint that pushes past the tight budget cap so pack_bucket records a budget exclusion.",
                vec!["overflow"],
                json!({ "priority": 0 }),
            )),
        ],
    )
    .unwrap();

    let without_explain = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("app".to_string()),
            max_tokens: Some(40),
            include_explain: false,
            ..Default::default()
        })
        .unwrap();

    let with_explain = db
        .compile_context(&CompileRequest {
            profile: CompileProfile::Compact,
            project: Some("app".to_string()),
            max_tokens: Some(40),
            include_explain: true,
            ..Default::default()
        })
        .unwrap();

    assert_eq!(without_explain.markdown, with_explain.markdown);
    assert_eq!(
        without_explain.stats.prefix_hash,
        with_explain.stats.prefix_hash
    );
    assert_eq!(without_explain.included_ids, with_explain.included_ids);
    assert_eq!(
        without_explain.stats.compact_text_hits,
        with_explain.stats.compact_text_hits
    );
    assert_eq!(
        without_explain.stats.truncated_nodes_count,
        with_explain.stats.truncated_nodes_count
    );
    assert_eq!(
        without_explain.stats.deduped_by_tag_count,
        with_explain.stats.deduped_by_tag_count
    );
    assert!(without_explain.explain.is_empty());
    assert!(!with_explain.explain.is_empty());

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn compile_explain_omits_explain_when_false_backward_compat() {
    let db_path = temp_db_path("explain_omitted");
    let _ = std::fs::remove_file(&db_path);
    let mut db = YoonDb::open(&db_path).unwrap();

    db.commit(
        "main",
        "seed compat",
        vec![TxMutation::UpsertNode(make_node_meta(
            "r-1",
            NodeType::Constraint,
            "app",
            "Rule 1",
            "Always log actor_id on writes.",
            vec!["audit"],
            json!({}),
        ))],
    )
    .unwrap();

    let req: CompileRequest = serde_json::from_value(json!({
        "profile": "compact",
        "project": "app"
    }))
    .unwrap();
    assert!(!req.include_explain);

    let res = db.compile_context(&req).unwrap();
    assert!(res.explain.is_empty());
    let serialized = serde_json::to_value(&res).unwrap();
    assert!(
        serialized.get("explain").is_none(),
        "explain key must be omitted when include_explain is false"
    );

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn shared_antipatterns_apply_to_every_project_like_shared_constraints() {
    let db_path = temp_db_path("shared_antipatterns");
    let mut db = YoonDb::open(&db_path).unwrap();
    let node = |id: &str, kind, project: &str| TxMutation::UpsertNode(make_node(id, kind, project, id, "body"));
    db.commit(
        "main",
        "seed",
        vec![
            node("rule-shared", NodeType::Constraint, "*"),
            node("anti-shared", NodeType::Antipattern, "*"),
            node("anti-app", NodeType::Antipattern, "app"),
            node("anti-other", NodeType::Antipattern, "other"),
            node("fact-shared", NodeType::Fact, "*"),
        ],
    )
    .unwrap();

    let compiled = db
        .compile_context(&CompileRequest { project: Some("app".into()), ..Default::default() })
        .unwrap();

    let mut ids = compiled.included_ids;
    ids.sort();
    assert_eq!(ids, ["anti-app", "anti-shared", "rule-shared"]);
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn a_priority_written_as_text_orders_like_a_number() {
    let db_path = temp_db_path("text_priority");
    let mut db = YoonDb::open(&db_path).unwrap();
    let with_priority = |id: &str, priority| {
        let mut node = make_node(id, NodeType::Constraint, "*", id, "body");
        node.metadata = json!({ "priority": priority });
        TxMutation::UpsertNode(node)
    };
    db.commit(
        "main",
        "seed",
        vec![with_priority("rule-number", json!(100)), with_priority("rule-text", json!("110"))],
    )
    .unwrap();

    let compiled = db.compile_context(&CompileRequest::default()).unwrap();

    assert_eq!(compiled.included_ids, ["rule-text", "rule-number"]);
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn a_query_orders_antipatterns_but_does_not_hide_them_while_there_is_room() {
    let db_path = temp_db_path("antipattern_room");
    let mut db = YoonDb::open(&db_path).unwrap();
    let anti = |id: &str, content: &str| {
        TxMutation::UpsertNode(make_node(id, NodeType::Antipattern, "*", id, content))
    };
    db.commit(
        "main",
        "seed",
        vec![anti("anti-a", "no neon"), anti("anti-b", "no drift"), anti("anti-c", "no camera shake")],
    )
    .unwrap();
    let compile = |max_antipatterns| {
        db.compile_context(&CompileRequest {
            query: Some("camera".into()),
            max_antipatterns: Some(max_antipatterns),
            ..Default::default()
        })
        .unwrap()
        .included_ids
    };

    assert_eq!(compile(1), ["anti-c"]);
    assert_eq!(compile(10), ["anti-c", "anti-a", "anti-b"]);
    let _ = std::fs::remove_file(&db_path);
}
