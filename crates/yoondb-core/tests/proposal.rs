//! 제안: 승인 전에는 어떤 검색과 컴파일에도 나타나지 않고, 승인하면 원래 내용 그대로 활성화된다.

use serde_json::json;
use yoondb_core::{
    effective_node_status, is_proposal, ActorContext, ActorType, CompileRequest, EmbedStatus, Node, NodeStatus, NodeType, Proposal, ProposalOp, QueryIr, TxMutation, YoonDb,
};

fn actor(id: &str) -> ActorContext {
    ActorContext::new(id, ActorType::Agent, None, "mcp-http").unwrap()
}

fn node(content: &str, updated: u64) -> Node {
    Node {
        id: "rule-a".into(),
        node_type: NodeType::Constraint,
        status: NodeStatus::Active,
        project: "app".into(),
        title: "Rule A".into(),
        content: content.into(),
        tags: vec!["t".into()],
        metadata: json!({"priority": 90}),
        embed_status: EmbedStatus::Pending,
        updated_at_ms: updated,
    }
}

#[test]
fn proposal_round_trips_the_node_and_uses_a_separate_id() {
    let p = Proposal::upsert(node("new", 5), Some(&node("old", 3))).into_node(&actor("claude"), "2026-01-01T00:00:00Z", 9);
    assert!(is_proposal(&p));
    assert_eq!(effective_node_status(&p), "proposed");
    assert_eq!(p.metadata["actor_id"], "claude");
    assert_eq!(p.id, "proposal:rule-a:claude");
    assert_eq!(p.updated_at_ms, 9);
    let back = Proposal::from_node(&p).unwrap();
    assert_eq!(back.op, ProposalOp::Upsert);
    assert_eq!(back.target_id, "rule-a");
    assert_eq!(back.base_updated_at_ms, Some(3));
    assert_eq!(back.node.unwrap(), node("new", 5));
}

#[test]
fn delete_proposal_shows_what_would_be_removed() {
    let p = Proposal::delete(&node("old", 3)).into_node(&actor("claude"), "2026-01-01T00:00:00Z", 9);
    assert_eq!(p.content, "old");
    let back = Proposal::from_node(&p).unwrap();
    assert_eq!(back.op, ProposalOp::Delete);
    assert!(back.node.is_none());
}

#[test]
fn ordinary_nodes_are_not_proposals() {
    assert!(!is_proposal(&node("x", 1)));
    assert!(Proposal::from_node(&node("x", 1)).is_none());
}

#[test]
fn proposals_never_reach_search_or_compiled_context() {
    let path = std::env::temp_dir().join(format!("yoondb_proposal_{}.ydb", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut db = YoonDb::open(&path).unwrap();
    let p = Proposal::upsert(node("secretword", 5), None).into_node(&actor("claude"), "2026-01-01T00:00:00Z", 9);
    db.commit("main", "p", vec![TxMutation::UpsertNode(p)]).unwrap();
    let q = QueryIr { lexical: Some("secretword".into()), ..Default::default() };
    assert!(db.query(&q).unwrap().is_empty());
    assert!(db.query(&QueryIr::default()).unwrap().is_empty());
    let c = db.compile_context(&CompileRequest { project: Some("app".into()), query: Some("secretword".into()), ..Default::default() }).unwrap();
    assert!(c.included_ids.is_empty());
    drop(db);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn proposals_from_different_agents_for_one_entry_do_not_overwrite_each_other() {
    let a = Proposal::upsert(node("a", 1), None).into_node(&actor("a"), "t", 9);
    let b = Proposal::upsert(node("b", 1), None).into_node(&actor("b"), "t", 9);
    assert_ne!(a.id, b.id);
}
