use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_db_path(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("yoondb_cli_{name}_{nanos}.ydb"))
}

#[test]
fn cli_rejects_compact_text_on_multi_node_batch_and_allows_single_node() {
    let db_path = temp_db_path("compact_guard");
    let _ = std::fs::remove_file(&db_path);
    let bin = env!("CARGO_BIN_EXE_yoondb");

    // 1) Multi-node batch with --compact-text must fail cleanly
    let batch_json = r#"{
        "branch": "main",
        "message": "batch",
        "upsert_nodes": [
            {"id": "c-1", "node_type": "constraint", "project": "p", "title": "R1", "content": "Rule 1"},
            {"id": "ap-1", "node_type": "antipattern", "project": "p", "title": "X1", "content": "Avoid 1"}
        ]
    }"#;
    let mut child = Command::new(bin)
        .args(["commit", "--db", db_path.to_str().unwrap(), "--json", "-", "--compact-text", "Single summary"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(batch_json.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot be used with multi-node batch commits (got 2 nodes)"));

    // 2) Single-node commit with --compact-text succeeds and injects metadata.compact_text
    let single_json = r#"{
        "branch": "main",
        "message": "single",
        "upsert_nodes": [
            {"id": "c-1", "node_type": "constraint", "project": "p", "title": "R1", "content": "긴 한글 설명 본문입니다."}
        ]
    }"#;
    let mut child2 = Command::new(bin)
        .args(["commit", "--db", db_path.to_str().unwrap(), "--json", "-", "--compact-text", "Concise English summary."])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child2.stdin.as_mut().unwrap().write_all(single_json.as_bytes()).unwrap();
    let out2 = child2.wait_with_output().unwrap();
    assert!(out2.status.success());

    let compile_out = Command::new(bin)
        .args(["compile", "--db", db_path.to_str().unwrap(), "--profile", "compact", "--format", "dense", "--project", "p"])
        .output()
        .unwrap();
    assert!(compile_out.status.success());
    let compiled_str = String::from_utf8_lossy(&compile_out.stdout);
    assert!(compiled_str.contains("Concise English summary."));

    let _ = std::fs::remove_file(&db_path);
}
