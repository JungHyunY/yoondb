//! 감사 기록은 달마다 파일을 나누고, 깨진 줄이 있어도 나머지를 읽는다.

use std::fs;
use std::path::PathBuf;

use yoondb_core::{read_audit_file, rfc3339_utc_now, ActorType, AuditLogger, AuditRecord};

fn log_in(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("yoondb-audit-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.join("memory.ydb.audit.jsonl")
}

fn record(ts: &str, op: &str) -> AuditRecord {
    AuditRecord {
        ts: ts.into(),
        op: op.into(),
        transport: "http".into(),
        actor_id: "tester".into(),
        actor_type: ActorType::User,
        session_id: None,
        node_ids: vec![],
        node_count: 0,
        prefix_hash: None,
        status: "ok".into(),
        error: None,
        latency_ms: 0.0,
    }
}

fn line(ts: &str, op: &str) -> String {
    serde_json::to_string(&record(ts, op)).unwrap() + "\n"
}

fn ops(path: &PathBuf, limit: usize) -> Vec<String> {
    read_audit_file(path, limit, None, None).unwrap().into_iter().map(|r| r.op).collect()
}

#[test]
fn a_broken_line_does_not_hide_the_others() {
    let path = log_in("broken");
    let mut bytes = line("2026-12-01T00:00:00Z", "first").into_bytes();
    bytes.extend(b"{\"ts\":\"2026-12-0\n\xff\xfe\n");
    bytes.extend(line("2026-12-02T00:00:00Z", "last").into_bytes());
    fs::write(&path, bytes).unwrap();
    assert_eq!(ops(&path, 10), ["last", "first"]);
}

#[test]
fn records_of_an_earlier_month_move_to_their_own_file() {
    let path = log_in("month");
    fs::write(&path, line("2020-01-31T00:00:00Z", "old")).unwrap();
    let logger = AuditLogger::open(&path).unwrap();
    logger.log(&record(&rfc3339_utc_now(), "new")).unwrap();
    logger.log(&record(&rfc3339_utc_now(), "newer")).unwrap();

    let old = path.with_file_name("memory.ydb.audit-2020-01.jsonl");
    assert_eq!(fs::read_to_string(old).unwrap().lines().count(), 1);
    assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2);
}

#[test]
fn recent_records_are_read_across_months() {
    let path = log_in("across");
    for (name, op) in [("memory.ydb.audit-2019-12.jsonl", "a"), ("memory.ydb.audit-2020-01.jsonl", "b"), ("memory.ydb.audit-notes.jsonl", "x")] {
        fs::write(path.with_file_name(name), line("2020-01-01T00:00:00Z", op)).unwrap();
    }
    fs::write(&path, line("2020-02-01T00:00:00Z", "c") + &line("2020-02-02T00:00:00Z", "d")).unwrap();
    assert_eq!(ops(&path, 10), ["d", "c", "b", "a"]);
    assert_eq!(ops(&path, 3), ["d", "c", "b"]);
    assert_eq!(ops(&path, 1), ["d"]);
}

#[test]
fn an_earlier_month_that_already_has_a_file_is_added_to_it() {
    let path = log_in("again");
    let old = path.with_file_name("memory.ydb.audit-2020-01.jsonl");
    fs::write(&old, line("2020-01-01T00:00:00Z", "a")).unwrap();
    fs::write(&path, line("2020-01-02T00:00:00Z", "b")).unwrap();
    AuditLogger::open(&path).unwrap().log(&record(&rfc3339_utc_now(), "c")).unwrap();
    assert_eq!(ops(&path, 10), ["c", "b", "a"]);
    assert_eq!(fs::read_to_string(&old).unwrap().lines().count(), 2);
}
