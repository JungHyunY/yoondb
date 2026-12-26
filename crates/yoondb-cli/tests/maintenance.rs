use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};
use tokio::net::TcpListener;
use yoondb_cli::maintenance::daily_backup;
use yoondb_cli::server::{build_router, AppState, ServeConfig, ServeLock};
use yoondb_core::{
    default_audit_log_path, read_audit_file, EmbedStatus, Node, NodeStatus, NodeType, TxMutation,
    YoonDb,
};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_db_path(label: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "yoondb_maint_test_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
    fs::create_dir_all(&dir).unwrap();
    dir.join("test.ydb")
}

fn cleanup(db_path: &Path) {
    if let Some(parent) = db_path.parent() {
        let _ = fs::remove_dir_all(parent);
    }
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
        metadata: json!({}),
        embed_status: EmbedStatus::Skipped,
        updated_at_ms: 1,
    }
}

fn seed_churn(db_path: &Path, revisions: usize) {
    let mut db = YoonDb::open(db_path).unwrap();
    for rev in 0..revisions {
        db.commit(
            "main",
            "churn",
            vec![TxMutation::UpsertNode(node(
                "a",
                &format!("revision {rev} {}", "x".repeat(300)),
            ))],
        )
        .unwrap();
    }
}

fn backups_next_to(db_path: &Path, label: &str) -> Vec<PathBuf> {
    fs::read_dir(db_path.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(label) && n.ends_with(".bak"))
        })
        .collect()
}

fn run_cli(args: &[&str]) -> (bool, Value, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_yoondb"))
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let parsed = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    (out.status.success(), parsed, stderr)
}

async fn spawn_test_server(db_path: PathBuf) -> (String, ServeLock, tokio::task::JoinHandle<()>) {
    let cfg = ServeConfig {
        db_path,
        host: "127.0.0.1".to_string(),
        port: 0,
        api_key: None,
        audit_log_path: None,
        no_audit_log: false,
        allow_anonymous_writes: false,
        no_ui: true,
        require_approval: false,
        embedder: None,
        backup_days: 0,
    };
    let (state, lock) = AppState::open(&cfg).expect("open AppState");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let app = build_router(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), lock, handle)
}

fn post_json(url: &str, body: Value) -> (u16, Value) {
    match ureq::post(url).send_json(body) {
        Ok(resp) => (resp.status(), resp.into_json().unwrap_or(Value::Null)),
        Err(ureq::Error::Status(code, resp)) => (code, resp.into_json().unwrap_or(Value::Null)),
        Err(e) => panic!("request failed: {e}"),
    }
}

#[test]
fn cli_compact_keeps_history_by_default_and_writes_no_backup() {
    let db_path = temp_db_path("cli_keep");
    seed_churn(&db_path, 30);
    let db = db_path.to_str().unwrap();

    let (ok, report, stderr) = run_cli(&["compact", "--db", db]);

    assert!(ok, "stderr: {stderr}");
    assert_eq!(report["drop_history"], json!(false));
    assert_eq!(report["commits_after"], json!(30));
    assert_eq!(report["backup_path"], Value::Null);
    assert!(backups_next_to(&db_path, "pre-compact").is_empty());

    cleanup(&db_path);
}

#[test]
fn cli_compact_drop_history_shrinks_file_and_keeps_a_full_backup() {
    let db_path = temp_db_path("cli_drop");
    seed_churn(&db_path, 300);
    let db = db_path.to_str().unwrap();
    let len_before = fs::metadata(&db_path).unwrap().len();

    let (ok, report, stderr) = run_cli(&["compact", "--db", db, "--drop-history"]);

    assert!(ok, "stderr: {stderr}");
    assert_eq!(report["commits_after"], json!(1));
    assert!(fs::metadata(&db_path).unwrap().len() * 10 < len_before);

    let backups = backups_next_to(&db_path, "pre-compact");
    assert_eq!(backups.len(), 1);
    assert_eq!(fs::metadata(&backups[0]).unwrap().len(), len_before);
    assert_eq!(
        YoonDb::open(&backups[0]).unwrap().branches().len(),
        1,
        "backup must be an openable database with the original history"
    );

    let reopened = YoonDb::open(&db_path).unwrap();
    let snap = reopened.snapshot_branch("main").unwrap();
    assert!(snap.nodes["a"].content.starts_with("revision 299 "));

    drop(reopened);
    cleanup(&db_path);
}

#[test]
fn cli_compact_no_backup_flag_skips_the_backup_file() {
    let db_path = temp_db_path("cli_nobak");
    seed_churn(&db_path, 10);

    let (ok, report, stderr) = run_cli(&[
        "compact",
        "--db",
        db_path.to_str().unwrap(),
        "--drop-history",
        "--no-backup",
    ]);

    assert!(ok, "stderr: {stderr}");
    assert_eq!(report["backup_path"], Value::Null);
    assert!(backups_next_to(&db_path, "pre-compact").is_empty());

    cleanup(&db_path);
}

#[test]
fn cli_reports_repair_hint_then_repair_makes_the_database_usable() {
    let db_path = temp_db_path("cli_repair");
    seed_churn(&db_path, 5);
    let db = db_path.to_str().unwrap();
    let len_before = fs::metadata(&db_path).unwrap().len();

    // 마지막 커밋 프레임 안쪽 한 바이트를 손상시킨다.
    {
        let mut raw = OpenOptions::new().write(true).open(&db_path).unwrap();
        raw.seek(SeekFrom::Start(len_before - 10)).unwrap();
        raw.write_all(&[0x00]).unwrap();
        raw.sync_all().unwrap();
    }

    let (ok, _, stderr) = run_cli(&["capsule", "--db", db]);
    assert!(!ok);
    assert!(stderr.contains("yoondb repair --db"), "missing hint: {stderr}");

    let (ok, report, stderr) = run_cli(&["repair", "--db", db]);
    assert!(ok, "stderr: {stderr}");
    assert_eq!(report["was_clean"], json!(false));
    assert_eq!(report["commits_kept"], json!(4));
    let backups = backups_next_to(&db_path, "corrupt");
    assert_eq!(backups.len(), 1);
    assert_eq!(fs::metadata(&backups[0]).unwrap().len(), len_before);

    let (ok, _, stderr) = run_cli(&["capsule", "--db", db]);
    assert!(ok, "stderr: {stderr}");

    let (ok, report, _) = run_cli(&["repair", "--db", db]);
    assert!(ok);
    assert_eq!(report["was_clean"], json!(true));
    assert_eq!(backups_next_to(&db_path, "corrupt").len(), 1, "clean run adds no backup");

    cleanup(&db_path);
}

#[test]
fn cli_compact_and_repair_fail_cleanly_on_missing_database() {
    let db_path = temp_db_path("cli_missing");
    let db = db_path.to_str().unwrap();

    for cmd in ["compact", "repair"] {
        let (ok, _, stderr) = run_cli(&[cmd, "--db", db]);
        assert!(!ok);
        assert!(stderr.contains("database not found"), "{cmd}: {stderr}");
        assert!(!db_path.exists(), "{cmd} must not create an empty database");
    }

    cleanup(&db_path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_compact_requires_actor_then_compacts_and_keeps_serving() {
    let db_path = temp_db_path("serve_compact");
    seed_churn(&db_path, 300);
    let len_before = fs::metadata(&db_path).unwrap().len();
    let (base, lock, handle) = spawn_test_server(db_path.clone()).await;

    let url = format!("{base}/v1/compact");
    let (code, body) = tokio::task::spawn_blocking({
        let url = url.clone();
        move || post_json(&url, json!({ "drop_history": true }))
    })
    .await
    .unwrap();
    assert_eq!(code, 400, "{body}");
    assert_eq!(fs::metadata(&db_path).unwrap().len(), len_before);

    let (code, body) = tokio::task::spawn_blocking({
        let url = url.clone();
        move || post_json(&url, json!({ "drop_history": true, "actor_id": "ops:test" }))
    })
    .await
    .unwrap();
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["commits_after"], json!(1));
    assert_eq!(body["actor_id"], json!("ops:test"));
    assert!(body["bytes_after"].as_u64().unwrap() * 10 < len_before);
    assert!(Path::new(body["backup_path"].as_str().unwrap()).exists());

    // 교체된 새 파일로 서버가 계속 쓰기를 처리해야 한다.
    let commit_url = format!("{base}/v1/commit");
    let (code, body) = tokio::task::spawn_blocking(move || {
        post_json(
            &commit_url,
            json!({
                "actor_id": "ops:test",
                "message": "after compact",
                "upsert_nodes": [{
                    "id": "post", "node_type": "fact", "project": "p",
                    "title": "post", "content": "written after compaction"
                }]
            }),
        )
    })
    .await
    .unwrap();
    assert_eq!(code, 200, "{body}");

    let audit = read_audit_file(&default_audit_log_path(&db_path), 10, None, None).unwrap();
    let compact_ops: Vec<(&str, &str)> = audit
        .iter()
        .filter(|r| r.op.starts_with("compact"))
        .map(|r| (r.actor_id.as_str(), r.status.as_str()))
        .collect();
    assert!(compact_ops.contains(&("ops:test", "ok")));
    assert!(compact_ops.contains(&("<missing>", "error")));

    handle.abort();
    let _ = handle.await;
    drop(lock);

    let reopened = YoonDb::open(&db_path).unwrap();
    let snap = reopened.snapshot_branch("main").unwrap();
    assert!(snap.nodes.contains_key("post"));
    assert!(snap.nodes["a"].content.starts_with("revision 299 "));

    drop(reopened);
    cleanup(&db_path);
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn daily_backup_is_made_once_a_day_and_opens_with_the_same_entries() {
    let db_path = temp_db_path("daily_once");
    seed_churn(&db_path, 3);
    let mut db = YoonDb::open(&db_path).unwrap();
    let expected = db.snapshot_branch("main").unwrap().nodes.len();

    let made = daily_backup(&mut db, &db_path, "2026-12-26", 14).unwrap().expect("first backup of the day");
    assert_eq!(daily_backup(&mut db, &db_path, "2026-12-26", 14).unwrap(), None);

    let copy = YoonDb::open(&made).unwrap();
    assert_eq!(copy.snapshot_branch("main").unwrap().nodes.len(), expected);
}

#[test]
fn daily_backup_keeps_the_newest_days_and_leaves_other_files_alone() {
    let db_path = temp_db_path("daily_keep");
    seed_churn(&db_path, 1);
    let mut db = YoonDb::open(&db_path).unwrap();
    let first = daily_backup(&mut db, &db_path, "2026-12-01", 2).unwrap().unwrap();
    let dir = first.parent().unwrap().to_path_buf();
    let stem = first.file_name().unwrap().to_str().unwrap().replace("2026-12-01.ydb", "");
    fs::write(dir.join("my-own-copy.ydb"), "x").unwrap();
    fs::write(dir.join(format!("{stem}before-move.ydb")), "x").unwrap();

    for day in ["2026-12-02", "2026-12-03"] {
        daily_backup(&mut db, &db_path, day, 2).unwrap();
    }

    let mut expected = vec![
        "my-own-copy.ydb".to_string(),
        format!("{stem}2026-12-02.ydb"),
        format!("{stem}2026-12-03.ydb"),
        format!("{stem}before-move.ydb"),
    ];
    expected.sort();
    assert_eq!(names_in(&dir), expected);
}
