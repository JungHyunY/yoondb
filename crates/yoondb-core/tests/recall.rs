//! recall: 전역 + 현재 프로젝트를 한 문서 집합으로 검색하고 의미 점수와 단어 점수를 합산한다.

use serde_json::json;
use yoondb_core::{
    EmbedStatus, Fusion, Node, NodeStatus, NodeType, QueryFilter, QueryIr, TxMutation, VectorPatch, YoonDb,
};

struct TempDb(std::path::PathBuf);
impl TempDb {
    fn new(label: &str) -> Self {
        let p = std::env::temp_dir().join(format!("yoondb_recall_{label}_{}.ydb", std::process::id()));
        let _ = std::fs::remove_file(&p);
        Self(p)
    }
}
impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn node(id: &str, project: &str, content: &str) -> Node {
    Node {
        id: id.into(),
        node_type: NodeType::Fact,
        status: NodeStatus::Active,
        project: project.into(),
        title: id.into(),
        content: content.into(),
        tags: vec![],
        metadata: json!({}),
        embed_status: EmbedStatus::Pending,
        updated_at_ms: 1,
    }
}

fn seed(db: &mut YoonDb, nodes: Vec<Node>, vectors: &[(&str, [f32; 2])]) {
    db.commit("main", "seed", nodes.into_iter().map(TxMutation::UpsertNode).collect()).unwrap();
    let patches = db
        .pending_embeddings("main", "m", 100)
        .unwrap()
        .into_iter()
        .filter_map(|(lsn, n)| {
            vectors.iter().find(|(id, _)| *id == n.id).map(|(_, v)| VectorPatch::from_f32(n.id.clone(), lsn, "m", v))
        })
        .collect();
    db.apply_vector_patches(patches).unwrap();
}

fn ids(db: &YoonDb, ir: &QueryIr) -> Vec<String> {
    db.query(ir).unwrap().into_iter().map(|h| h.node.id).collect()
}

fn recall_ir(lexical: &str, vector: Option<Vec<f32>>, projects: &[&str]) -> QueryIr {
    QueryIr {
        filter: QueryFilter { projects: Some(projects.iter().map(|p| p.to_string()).collect()), ..Default::default() },
        lexical: Some(lexical.into()),
        semantic_vector: vector,
        model_id: Some("m".into()),
        fusion: Some(Fusion::ScoreSum { lexical_weight: 0.1 }),
        ..Default::default()
    }
}

#[test]
fn projects_filter_searches_global_and_current_project_only() {
    let t = TempDb::new("projects");
    let mut db = YoonDb::open(&t.0).unwrap();
    seed(&mut db, vec![node("a", "*", "port"), node("b", "app", "port"), node("c", "other", "port")], &[]);
    let mut got = ids(&db, &recall_ir("port", None, &["*", "app"]));
    got.sort();
    assert_eq!(got, ["a", "b"]);
}

#[test]
fn score_sum_keeps_a_strong_meaning_match_above_an_accidental_word_match() {
    let t = TempDb::new("fusion");
    let mut db = YoonDb::open(&t.0).unwrap();
    // "meaning"은 단어가 전혀 겹치지 않지만 뜻이 가깝고, "word"는 단어만 겹친다.
    seed(
        &mut db,
        vec![node("meaning", "*", "alpha"), node("word", "*", "merge branch"), node("mid", "*", "merge")],
        &[("meaning", [1.0, 0.0]), ("word", [0.3, 0.95]), ("mid", [0.6, 0.8])],
    );
    let ir = recall_ir("merge branch", Some(vec![1.0, 0.0]), &["*"]);
    assert_eq!(ids(&db, &ir)[0], "meaning");
    let rrf = QueryIr { fusion: None, ..ir };
    assert_ne!(ids(&db, &rrf)[0], "meaning", "기본 RRF 동작은 그대로여야 한다");
}

#[test]
fn score_sum_does_not_bury_entries_that_have_no_vector_yet() {
    let t = TempDb::new("pending");
    let mut db = YoonDb::open(&t.0).unwrap();
    // "fresh"는 방금 저장되어 벡터가 없다. 단어가 정확히 맞으므로 무관한 항목들보다 앞서야 한다.
    seed(
        &mut db,
        vec![node("fresh", "*", "quota limit"), node("x", "*", "alpha"), node("y", "*", "beta")],
        &[("x", [0.5, 0.86]), ("y", [0.45, 0.89])],
    );
    assert_eq!(ids(&db, &recall_ir("quota limit", Some(vec![1.0, 0.0]), &["*"]))[0], "fresh");
}

#[test]
fn score_sum_without_a_query_vector_falls_back_to_word_order() {
    let t = TempDb::new("fallback");
    let mut db = YoonDb::open(&t.0).unwrap();
    seed(&mut db, vec![node("a", "*", "quota"), node("b", "*", "quota limit")], &[("a", [1.0, 0.0])]);
    assert_eq!(ids(&db, &recall_ir("quota limit", None, &["*"]))[0], "b");
}
