use std::fs;
use std::path::PathBuf;

use serde_json::json;
use yoondb_core::{
    Edge, EdgeType, EmbedStatus, Node, NodeStatus, NodeType, TxMutation, YoonDb, YoonError,
};

fn temp_db_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("yoondb_dag_{}_{}.ydb", std::process::id(), name));
    let _ = fs::remove_file(&p);
    p
}

fn sample_node(id: &str, title: &str, status: NodeStatus) -> Node {
    Node {
        id: id.to_string(),
        node_type: NodeType::Decision,
        status,
        project: "SampleApp".to_string(),
        title: title.to_string(),
        content: format!("content for {title}"),
        tags: vec!["architecture".to_string()],
        metadata: json!({ "owner": "core" }),
        embed_status: EmbedStatus::Pending,
        updated_at_ms: 1_700_000_000_000,
    }
}

#[test]
fn cow_branch_isolation_time_travel_and_diff() {
    let path = temp_db_path("branch_diff");

    let (c1, c_main2, c_exp2) = {
        let mut db = YoonDb::open(&path).unwrap();

        // 1) main 초기 커밋
        let c1 = db
            .commit(
                "main",
                "initial decision",
                vec![
                    TxMutation::UpsertNode(sample_node("d1", "Use SQLite", NodeStatus::Active)),
                    TxMutation::UpsertNode(sample_node("d2", "Keep Markdown", NodeStatus::Active)),
                ],
            )
            .unwrap();

        // 2) c1 시점에서 experiment 브랜치 분기
        db.create_branch("experiment", c1).unwrap();

        // 3) experiment에서 d1을 d3로 대체(SupersededBy)하고 d2 삭제
        let c_exp2 = db
            .commit(
                "experiment",
                "supersede d1 with yoondb",
                vec![
                    TxMutation::UpsertNode(sample_node(
                        "d1",
                        "Use SQLite",
                        NodeStatus::Superseded,
                    )),
                    TxMutation::UpsertNode(sample_node(
                        "d3",
                        "Use YoonDB CoW",
                        NodeStatus::Active,
                    )),
                    TxMutation::UpsertEdge(Edge {
                        id: "e1".to_string(),
                        from_node_id: "d1".to_string(),
                        to_node_id: "d3".to_string(),
                        edge_type: EdgeType::SupersededBy,
                        metadata: json!({}),
                    }),
                    TxMutation::DeleteNode("d2".to_string()),
                ],
            )
            .unwrap();

        // 4) main에서도 독립적으로 d4 추가
        let c_main2 = db
            .commit(
                "main",
                "add audit note",
                vec![TxMutation::UpsertNode(sample_node(
                    "d4",
                    "Audit Policy",
                    NodeStatus::Active,
                ))],
            )
            .unwrap();

        (c1, c_main2, c_exp2)
    };

    // 디스크 재오픈 후 전체 DAG 영속성 + 타임트래블 + Diff 검증
    let db = YoonDb::open(&path).unwrap();

    let snap_c1 = db.snapshot_at(c1).unwrap();
    assert_eq!(snap_c1.nodes.len(), 2);
    assert_eq!(snap_c1.nodes["d1"].status, NodeStatus::Active);

    let snap_main = db.snapshot_branch("main").unwrap();
    assert_eq!(snap_main.commit_id, c_main2);
    assert!(snap_main.nodes.contains_key("d2"));
    assert!(snap_main.nodes.contains_key("d4"));
    assert!(!snap_main.nodes.contains_key("d3"));

    let snap_exp = db.snapshot_branch("experiment").unwrap();
    assert_eq!(snap_exp.commit_id, c_exp2);
    assert_eq!(snap_exp.nodes["d1"].status, NodeStatus::Superseded);
    assert!(snap_exp.nodes.contains_key("d3"));
    assert!(!snap_exp.nodes.contains_key("d2"));
    assert_eq!(snap_exp.edges.len(), 1);

    let diff = db.diff(c1, c_exp2).unwrap();
    assert_eq!(diff.added_nodes.len(), 1);
    assert_eq!(diff.added_nodes[0].id, "d3");
    assert_eq!(diff.removed_nodes.len(), 1);
    assert_eq!(diff.removed_nodes[0].id, "d2");
    assert_eq!(diff.modified_nodes.len(), 1);
    assert_eq!(diff.modified_nodes[0].node_id, "d1");
    assert_eq!(diff.added_edges.len(), 1);

    drop(db);
    let _ = fs::remove_file(&path);
}

#[test]
fn exclusive_os_lock_blocks_concurrent_writer_until_drop() {
    let path = temp_db_path("lock_busy");

    let db1 = YoonDb::open(&path).unwrap();
    let err = YoonDb::open(&path).err().unwrap();
    assert!(matches!(err, YoonError::LockBusy));

    // 첫 핸들 해제 즉시 재오픈 성공
    drop(db1);
    let _db2 = YoonDb::open(&path).unwrap();

    drop(_db2);
    let _ = fs::remove_file(&path);
}

#[test]
fn shared_read_lock_allows_concurrent_readers() {
    let path = temp_db_path("shared_read");
    {
        let mut db = YoonDb::open(&path).unwrap();
        db.commit("main", "seed", vec![TxMutation::UpsertNode(sample_node("r1", "read shared", NodeStatus::Active))]).unwrap();
    }

    let r1 = YoonDb::open_read_only(&path).unwrap();
    let r2 = YoonDb::open_read_only(&path).unwrap();
    assert!(r1.snapshot_branch("main").unwrap().nodes.contains_key("r1"));
    assert!(r2.snapshot_branch("main").unwrap().nodes.contains_key("r1"));

    drop(r2);
    drop(r1);
    let _ = fs::remove_file(&path);
}