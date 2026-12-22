use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use yoondb_core::{
    repair_database, EmbedStatus, FrameType, Node, NodeStatus, NodeType, TxMutation, YoonDb,
    YoonError, YoonStore, SUPERBLOCK_SIZE,
};

fn temp_db_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("yoondb_repair_{}_{}.ydb", std::process::id(), name));
    let _ = fs::remove_file(&p);
    p
}

fn backup_path(db: &Path) -> PathBuf {
    let mut os = db.to_path_buf().into_os_string();
    os.push(".bak");
    let p = PathBuf::from(os);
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
        tags: Vec::new(),
        metadata: serde_json::json!({}),
        embed_status: EmbedStatus::Skipped,
        updated_at_ms: 1,
    }
}

fn build_three_commits(path: &Path) -> [u64; 3] {
    let mut db = YoonDb::open(path).unwrap();
    let c1 = db
        .commit("main", "c1", vec![TxMutation::UpsertNode(node("a", "first"))])
        .unwrap();
    let c2 = db
        .commit("main", "c2", vec![TxMutation::UpsertNode(node("b", "second"))])
        .unwrap();
    let c3 = db
        .commit("main", "c3", vec![TxMutation::UpsertNode(node("c", "third"))])
        .unwrap();
    [c1, c2, c3]
}

fn flip_byte(path: &Path, offset: u64) {
    let mut raw = OpenOptions::new().read(true).write(true).open(path).unwrap();
    let mut b = [0u8; 1];
    raw.seek(SeekFrom::Start(offset)).unwrap();
    raw.read_exact(&mut b).unwrap();
    b[0] ^= 0xFF;
    raw.seek(SeekFrom::Start(offset)).unwrap();
    raw.write_all(&b).unwrap();
    raw.sync_all().unwrap();
}

fn wipe_superblocks(path: &Path) {
    let mut raw = OpenOptions::new().write(true).open(path).unwrap();
    raw.seek(SeekFrom::Start(0)).unwrap();
    raw.write_all(&[0xFF; SUPERBLOCK_SIZE * 2]).unwrap();
    raw.sync_all().unwrap();
}

#[test]
fn repair_truncates_at_corrupted_frame_and_database_opens_again() {
    let path = temp_db_path("bad_frame");
    let bak = backup_path(&path);
    let [_, c2, _] = build_three_commits(&path);

    let (expected, third_commit_node_offset) = {
        let db = YoonDb::open(&path).unwrap();
        let expected = db.snapshot_at(c2).unwrap();
        drop(db);
        let mut store = YoonStore::open(&path).unwrap();
        let frames = store.read_all_frames().unwrap();
        // 프레임 순서: Node,Commit, Node,Commit, Node,Commit
        (expected, frames[4].offset)
    };
    let len_before = fs::metadata(&path).unwrap().len();

    flip_byte(&path, third_commit_node_offset + 25);
    assert!(matches!(
        YoonDb::open(&path),
        Err(YoonError::ChecksumMismatch { .. })
    ));

    let report = repair_database(&path, Some(&bak)).unwrap();

    assert!(!report.was_clean);
    assert!(report.backup_written);
    assert_eq!(report.commits_kept, 2);
    assert_eq!(report.frames_kept, 4);
    assert_eq!(report.head_commit_id, Some(c2));
    assert_eq!(report.bytes_before, len_before);
    assert_eq!(report.bytes_after, third_commit_node_offset);
    assert_eq!(fs::metadata(&bak).unwrap().len(), len_before, "backup keeps the damaged original");

    let mut db = YoonDb::open(&path).unwrap();
    assert_eq!(db.snapshot_branch("main").unwrap(), expected);
    let next = db
        .commit("main", "after repair", vec![TxMutation::UpsertNode(node("d", "fourth"))])
        .unwrap();
    assert!(next > c2);

    drop(db);
    let reopened = YoonDb::open(&path).unwrap();
    assert!(reopened.snapshot_branch("main").unwrap().nodes.contains_key("d"));

    drop(reopened);
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&bak);
}

#[test]
fn repair_rebuilds_superblocks_when_both_are_destroyed() {
    let path = temp_db_path("no_superblocks");
    let bak = backup_path(&path);
    let [_, _, c3] = build_three_commits(&path);
    let expected = YoonDb::open(&path).unwrap().snapshot_at(c3).unwrap();

    wipe_superblocks(&path);
    assert!(matches!(
        YoonDb::open(&path),
        Err(YoonError::CorruptedSuperblocks)
    ));

    let report = repair_database(&path, Some(&bak)).unwrap();

    assert!(!report.was_clean);
    assert!(report.superblocks_rebuilt);
    assert_eq!(report.commits_kept, 3);
    assert_eq!(report.head_commit_id, Some(c3));
    assert_eq!(report.bytes_after, report.bytes_before);

    let db = YoonDb::open(&path).unwrap();
    assert_eq!(db.snapshot_branch("main").unwrap(), expected);

    drop(db);
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&bak);
}

#[test]
fn repair_leaves_a_healthy_file_untouched() {
    let path = temp_db_path("healthy");
    let bak = backup_path(&path);
    build_three_commits(&path);
    let bytes_before = fs::read(&path).unwrap();

    let report = repair_database(&path, Some(&bak)).unwrap();

    assert!(report.was_clean);
    assert!(!report.backup_written);
    assert!(!bak.exists());
    assert_eq!(fs::read(&path).unwrap(), bytes_before);

    let _ = fs::remove_file(&path);
}

#[test]
fn repair_drops_trailing_frames_that_never_got_a_commit() {
    let path = temp_db_path("orphan_tail");
    let bak = backup_path(&path);
    let [_, _, c3] = build_three_commits(&path);
    {
        let mut store = YoonStore::open(&path).unwrap();
        store
            .append_batch(&[(FrameType::Node, br#"{"orphan":true}"#.as_slice())])
            .unwrap();
    }
    wipe_superblocks(&path);

    let report = repair_database(&path, Some(&bak)).unwrap();

    assert_eq!(report.frames_kept, 6);
    assert_eq!(report.head_commit_id, Some(c3));
    assert_eq!(report.last_lsn, c3);

    let mut db = YoonDb::open(&path).unwrap();
    let next = db
        .commit("main", "next", vec![TxMutation::UpsertNode(node("e", "fifth"))])
        .unwrap();
    assert_eq!(next, c3 + 2, "node frame takes c3+1, its commit takes c3+2");

    drop(db);
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&bak);
}

#[test]
fn repair_refuses_to_touch_a_database_that_is_open_elsewhere() {
    let path = temp_db_path("locked");
    build_three_commits(&path);

    let holder = YoonDb::open(&path).unwrap();
    assert!(matches!(
        repair_database(&path, None),
        Err(YoonError::LockBusy)
    ));

    drop(holder);
    let _ = fs::remove_file(&path);
}
