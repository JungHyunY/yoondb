use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use yoondb_core::{
    CompactOptions, Edge, EdgeType, EmbedStatus, Node, NodeStatus, NodeType, Snapshot, TxMutation,
    VectorPatch, YoonDb, YoonError,
};

fn temp_db_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("yoondb_compact_{}_{}.ydb", std::process::id(), name));
    let _ = fs::remove_file(&p);
    p
}

fn node(id: &str, content: &str) -> Node {
    Node {
        id: id.to_string(),
        node_type: NodeType::Fact,
        status: NodeStatus::Active,
        project: "p".to_string(),
        title: format!("title {id}"),
        content: content.to_string(),
        tags: vec!["t".to_string()],
        metadata: serde_json::json!({}),
        embed_status: EmbedStatus::Pending,
        updated_at_ms: 1,
    }
}

fn edge(id: &str, from: &str, to: &str) -> Edge {
    Edge {
        id: id.to_string(),
        from_node_id: from.to_string(),
        to_node_id: to.to_string(),
        edge_type: EdgeType::DependsOn,
        metadata: serde_json::json!({}),
    }
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).unwrap().len()
}

/// main에 3개 커밋, dev 브랜치에 1개 커밋, 동일 노드에 벡터 패치 2회(중복)를 만든다.
fn build_history(path: &Path) -> (Vec<u64>, u64) {
    let mut db = YoonDb::open(path).unwrap();
    let c1 = db
        .commit(
            "main",
            "c1",
            vec![
                TxMutation::UpsertNode(node("a", "a v1")),
                TxMutation::UpsertNode(node("b", "b v1")),
                TxMutation::UpsertEdge(edge("e1", "a", "b")),
            ],
        )
        .unwrap();
    let c2 = db
        .commit("main", "c2", vec![TxMutation::UpsertNode(node("a", "a v2"))])
        .unwrap();
    let dev = db.create_branch("dev", c2).unwrap();
    let c3 = db
        .commit(
            "main",
            "c3",
            vec![
                TxMutation::DeleteNode("b".to_string()),
                TxMutation::DeleteEdge("e1".to_string()),
                TxMutation::UpsertNode(node("c", "c v1")),
            ],
        )
        .unwrap();
    let d1 = db
        .commit("dev", "d1", vec![TxMutation::UpsertNode(node("d", "dev only"))])
        .unwrap();

    let live_a = db.pending_embeddings("main", "m", 10).unwrap();
    let a_lsn = live_a.iter().find(|(_, n)| n.id == "a").unwrap().0;
    for values in [[1.0f32, 0.0, 0.0], [0.0f32, 1.0, 0.0]] {
        db.apply_vector_patches(vec![VectorPatch::from_f32("a", a_lsn, "m", &values)])
            .unwrap();
    }

    (vec![c1, c2, dev, c3, d1], a_lsn)
}

fn snapshots(db: &YoonDb, commits: &[u64]) -> Vec<Snapshot> {
    commits.iter().map(|&c| db.snapshot_at(c).unwrap()).collect()
}

#[test]
fn compact_preserves_every_commit_snapshot_and_drops_duplicate_vectors() {
    let path = temp_db_path("keep_history");
    let (commits, a_lsn) = build_history(&path);

    let mut db = YoonDb::open(&path).unwrap();
    let before = snapshots(&db, &commits);
    let branches_before = db.branches().clone();
    let len_before = file_len(&path);

    let report = db.compact(&CompactOptions::default()).unwrap();

    assert_eq!(snapshots(&db, &commits), before);
    assert_eq!(db.branches(), &branches_before);
    assert!(db.has_vector(a_lsn, "m"));
    assert!(file_len(&path) < len_before, "duplicate vector patch must be dropped");
    assert_eq!(report.bytes_before, len_before);
    assert_eq!(report.bytes_after, file_len(&path));
    assert_eq!(report.commits_after, report.commits_before);
    assert!(report.frames_after < report.frames_before);

    drop(db);
    let reopened = YoonDb::open(&path).unwrap();
    assert_eq!(snapshots(&reopened, &commits), before);
    assert!(reopened.has_vector(a_lsn, "m"));

    drop(reopened);
    let _ = fs::remove_file(&path);
}

#[test]
fn compact_drop_history_keeps_branch_heads_and_shrinks_file() {
    let path = temp_db_path("drop_history");
    let (commits, a_lsn) = build_history(&path);

    let mut db = YoonDb::open(&path).unwrap();
    for rev in 0..200 {
        db.commit(
            "main",
            "churn",
            vec![TxMutation::UpsertNode(node("c", &format!("c revision {rev} {}", "x".repeat(200))))],
        )
        .unwrap();
    }
    let branches_before = db.branches().clone();
    let main_before = db.snapshot_branch("main").unwrap();
    let dev_before = db.snapshot_branch("dev").unwrap();
    let len_before = file_len(&path);

    let report = db
        .compact(&CompactOptions { drop_history: true })
        .unwrap();

    assert_eq!(db.branches(), &branches_before, "head commit ids must stay stable");
    assert_eq!(db.snapshot_branch("main").unwrap(), main_before);
    assert_eq!(db.snapshot_branch("dev").unwrap(), dev_before);
    assert!(db.has_vector(a_lsn, "m"));
    assert_eq!(report.commits_after, 2);
    assert!(
        file_len(&path) * 10 < len_before,
        "expected >10x shrink, got {} -> {}",
        len_before,
        file_len(&path)
    );
    assert!(matches!(
        db.snapshot_at(commits[0]),
        Err(YoonError::CommitNotFound(_))
    ));

    drop(db);
    let reopened = YoonDb::open(&path).unwrap();
    assert_eq!(reopened.snapshot_branch("main").unwrap(), main_before);
    assert_eq!(reopened.snapshot_branch("dev").unwrap(), dev_before);

    drop(reopened);
    let _ = fs::remove_file(&path);
}

#[test]
fn commits_after_compaction_continue_lsn_sequence_and_survive_reopen() {
    let path = temp_db_path("continue");
    let (commits, _) = build_history(&path);

    let mut db = YoonDb::open(&path).unwrap();
    db.compact(&CompactOptions { drop_history: true }).unwrap();

    let next = db
        .commit("main", "after", vec![TxMutation::UpsertNode(node("z", "post compaction"))])
        .unwrap();
    assert!(next > *commits.iter().max().unwrap(), "LSNs must never be reused");
    let expected = db.snapshot_branch("main").unwrap();
    assert!(expected.nodes.contains_key("z"));

    drop(db);
    let reopened = YoonDb::open(&path).unwrap();
    assert_eq!(reopened.snapshot_branch("main").unwrap(), expected);

    drop(reopened);
    let _ = fs::remove_file(&path);
}

#[test]
fn compact_overwrites_stale_temp_file_from_interrupted_run() {
    let path = temp_db_path("stale_tmp");
    let (commits, _) = build_history(&path);

    let mut tmp = path.clone().into_os_string();
    tmp.push(".compact-tmp");
    fs::write(&tmp, b"garbage left by a crashed compaction").unwrap();

    let mut db = YoonDb::open(&path).unwrap();
    let before = snapshots(&db, &commits);
    db.compact(&CompactOptions::default()).unwrap();

    assert_eq!(snapshots(&db, &commits), before);
    assert!(!Path::new(&tmp).exists(), "temp file must be consumed by the swap");

    drop(db);
    let _ = fs::remove_file(&path);
}

#[test]
fn read_only_handle_refuses_to_compact() {
    let path = temp_db_path("read_only");
    build_history(&path);

    let mut ro = YoonDb::open_read_only(&path).unwrap();
    assert!(matches!(
        ro.compact(&CompactOptions::default()),
        Err(YoonError::ReadOnly)
    ));

    drop(ro);
    let _ = fs::remove_file(&path);
}

#[test]
fn writer_waiting_for_lock_during_compaction_lands_on_the_new_file() {
    let path = temp_db_path("waiter");
    build_history(&path);

    let mut db = YoonDb::open(&path).unwrap();

    let waiter_path = path.clone();
    let waiter = thread::spawn(move || {
        // 컴팩션 이전에 열린 핸들로 잠금 대기에 들어간다.
        let mut late = YoonDb::open(&waiter_path).unwrap();
        late.commit(
            "main",
            "late writer",
            vec![TxMutation::UpsertNode(node("late", "written after swap"))],
        )
        .unwrap()
    });

    thread::sleep(Duration::from_millis(300));
    db.compact(&CompactOptions { drop_history: true }).unwrap();
    drop(db);

    waiter.join().unwrap();

    let reopened = YoonDb::open(&path).unwrap();
    assert!(
        reopened.snapshot_branch("main").unwrap().nodes.contains_key("late"),
        "commit from the waiting writer was lost on the replaced file"
    );

    drop(reopened);
    let _ = fs::remove_file(&path);
}
