use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};
use tokio::net::TcpListener;
use yoondb_cli::server::{build_router, AppState, ServeConfig};

static QE_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_db_path(label: &str) -> PathBuf {
    let id = QE_TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "yoondb_qe_test_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("studio_qe.ydb")
}

fn cleanup(db_path: &PathBuf) {
    if let Some(parent) = db_path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

async fn spawn_server(
    db_path: PathBuf,
    api_key: Option<String>,
) -> (String, yoondb_cli::server::ServeLock, tokio::task::JoinHandle<()>) {
    let cfg = ServeConfig {
        db_path,
        host: "127.0.0.1".to_string(),
        port: 0,
        api_key,
        audit_log_path: None,
        no_audit_log: false,
        allow_anonymous_writes: false,
        no_ui: false,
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

async fn seed_sample_nodes(base: &str) {
    let url = format!("{base}/v1/commit");
    tokio::task::spawn_blocking(move || {
        ureq::post(&url)
            .set("X-YoonDB-Actor-Id", "user:lead")
            .set("X-YoonDB-Actor-Type", "user")
            .send_json(json!({
                "branch": "main",
                "upsert_nodes": [
                    {
                        "id": "r-utc",
                        "node_type": "constraint",
                        "project": "default",
                        "title": "UTC Timestamps",
                        "content": "Always store timestamps in UTC ISO-8601 format.",
                        "tags": ["time", "api"],
                        "metadata": { "compact_text": "Use UTC ISO-8601.", "priority": 5 }
                    },
                    {
                        "id": "r-json",
                        "node_type": "constraint",
                        "project": "default",
                        "title": "Raw JSON Only",
                        "content": "Return raw JSON without markdown code fences.",
                        "tags": ["json"],
                        "metadata": { "compact_text": "Raw JSON only.", "priority": 3 }
                    },
                    {
                        "id": "ap-pii",
                        "node_type": "antipattern",
                        "project": "default",
                        "title": "No PII In Logs",
                        "content": "Never log email addresses or tokens.",
                        "tags": ["security"],
                        "metadata": { "compact_text": "No PII in logs.", "priority": 4 }
                    },
                    {
                        "id": "f-db",
                        "node_type": "fact",
                        "project": "default",
                        "title": "Single File Engine",
                        "content": "Database persists to one single .ydb file.",
                        "tags": ["storage"],
                        "metadata": { "priority": 1 }
                    }
                ]
            }))
            .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn serve_query_dsl_filters_sorts_and_returns_metadata() {
    let db_path = temp_db_path("query_dsl");
    let (base, lock, handle) = spawn_server(db_path.clone(), None).await;
    seed_sample_nodes(&base).await;

    // Archive one node
    let arch_url = format!("{base}/v1/nodes/f-db/archive");
    tokio::task::spawn_blocking(move || {
        ureq::post(&arch_url)
            .set("X-YoonDB-Actor-Id", "user:lead")
            .set("X-YoonDB-Actor-Type", "user")
            .send_json(json!({ "branch": "main" }))
            .unwrap();
    })
    .await
    .unwrap();

    // Filter active constraints sorted by priority desc
    let q_url = format!("{base}/v1/query");
    let res: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&q_url)
            .send_json(json!({
                "query": "kind:constraint status:active sort:priority:desc limit:10"
            }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();

    assert_eq!(res["total_matched"], 2);
    assert_eq!(res["returned"], 2);
    assert_eq!(res["rows"][0]["id"], "r-utc");
    assert_eq!(res["rows"][1]["id"], "r-json");
    assert!(res["rows"][0]["metadata"].is_object());
    assert_eq!(res["rows"][0]["metadata"]["actor_id"], "user:lead");

    // Archived filter
    let q_arch = format!("{base}/v1/query");
    let arch_res: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&q_arch)
            .send_json(json!({ "query": "status:archived" }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(arch_res["total_matched"], 1);
    assert_eq!(arch_res["rows"][0]["id"], "f-db");

    // Invalid DSL returns 400
    let q_bad = format!("{base}/v1/query");
    let bad = tokio::task::spawn_blocking(move || {
        ureq::post(&q_bad).send_json(json!({ "query": "status:bogus" }))
    })
    .await
    .unwrap();
    match bad {
        Err(ureq::Error::Status(400, _)) => {}
        other => panic!("expected 400 for invalid DSL, got: {other:?}"),
    }

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_query_enforces_json_and_auth() {
    let db_path = temp_db_path("query_auth");
    let (base, lock, handle) =
        spawn_server(db_path.clone(), Some("qe-secret-token".to_string())).await;

    // Missing auth -> 401
    let u1 = format!("{base}/v1/query");
    let r1 = tokio::task::spawn_blocking(move || ureq::post(&u1).send_json(json!({ "query": "" })))
        .await
        .unwrap();
    match r1 {
        Err(ureq::Error::Status(401, _)) => {}
        other => panic!("expected 401 without bearer token, got: {other:?}"),
    }

    // Wrong Content-Type with auth -> 415
    let u2 = format!("{base}/v1/query");
    let r2 = tokio::task::spawn_blocking(move || {
        ureq::post(&u2)
            .set("Authorization", "Bearer qe-secret-token")
            .set("Content-Type", "text/plain")
            .send_string("kind:constraint")
    })
    .await
    .unwrap();
    match r2 {
        Err(ureq::Error::Status(415, _)) => {}
        other => panic!("expected 415 for non-JSON content type, got: {other:?}"),
    }

    // Stats without auth -> 401
    let u3 = format!("{base}/v1/stats");
    let r3 = tokio::task::spawn_blocking(move || ureq::get(&u3).call())
        .await
        .unwrap();
    match r3 {
        Err(ureq::Error::Status(401, _)) => {}
        other => panic!("expected 401 on /v1/stats without auth, got: {other:?}"),
    }

    // Valid auth -> 200
    let u4 = format!("{base}/v1/query");
    let r4: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&u4)
            .set("Authorization", "Bearer qe-secret-token")
            .send_json(json!({ "query": "status:all" }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(r4["total_matched"], 0);

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_compile_returns_explain_entries() {
    let db_path = temp_db_path("compile_explain");
    let (base, lock, handle) = spawn_server(db_path.clone(), None).await;
    seed_sample_nodes(&base).await;

    let arch_url = format!("{base}/v1/nodes/f-db/archive");
    tokio::task::spawn_blocking(move || {
        ureq::post(&arch_url)
            .set("X-YoonDB-Actor-Id", "user:lead")
            .set("X-YoonDB-Actor-Type", "user")
            .send_json(json!({ "branch": "main" }))
            .unwrap();
    })
    .await
    .unwrap();

    let c1 = format!("{base}/v1/compile");
    let without: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&c1)
            .send_json(json!({
                "profile": "compact",
                "include_explain": false
            }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();

    let c2 = format!("{base}/v1/compile");
    let with: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&c2)
            .send_json(json!({
                "profile": "compact",
                "include_explain": true
            }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();

    assert_eq!(without["markdown"], with["markdown"]);
    assert_eq!(without["stats"]["prefix_hash"], with["stats"]["prefix_hash"]);
    assert!(without.get("explain").is_none());

    let explain = with["explain"].as_array().expect("explain array");
    assert_eq!(explain.len(), 4);
    let arch_entry = explain.iter().find(|e| e["id"] == "f-db").unwrap();
    assert_eq!(arch_entry["decision"], "excluded");
    assert_eq!(arch_entry["reason"], "archived");

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_stats_returns_counts_schema_without_leaking_host_path() {
    let db_path = temp_db_path("stats_safe");
    let parent_str = db_path.parent().unwrap().to_string_lossy().to_string();
    let (base, lock, handle) = spawn_server(db_path.clone(), None).await;
    seed_sample_nodes(&base).await;

    let arch_url = format!("{base}/v1/nodes/f-db/archive");
    tokio::task::spawn_blocking(move || {
        ureq::post(&arch_url)
            .set("X-YoonDB-Actor-Id", "user:lead")
            .set("X-YoonDB-Actor-Type", "user")
            .send_json(json!({ "branch": "main" }))
            .unwrap();
    })
    .await
    .unwrap();

    let s_url = format!("{base}/v1/stats");
    let stats: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&s_url).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();

    assert_eq!(stats["db_file"], "studio_qe.ydb");
    let raw = stats.to_string();
    assert!(!raw.contains(&parent_str), "stats must never leak host path");
    assert_eq!(stats["total_nodes"], 4);
    assert_eq!(stats["active_nodes"], 3);
    assert_eq!(stats["archived_nodes"], 1);
    assert_eq!(stats["counts_by_kind"]["constraint"], 2);
    assert_eq!(stats["counts_by_kind"]["antipattern"], 1);
    assert!(!stats["counts_by_actor"].as_array().unwrap().is_empty());
    assert!(!stats["schema"].as_array().unwrap().is_empty());

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn studio_html_has_three_tabs_query_explain_without_xss_or_cdn() {
    let db_path = temp_db_path("studio_3tab");
    let (base, lock, handle) = spawn_server(db_path.clone(), None).await;

    let root_url = format!("{base}/");
    let body = tokio::task::spawn_blocking(move || ureq::get(&root_url).call().unwrap().into_string().unwrap())
        .await
        .unwrap();

    assert!(body.contains("Data Explorer"));
    assert!(body.contains("Query & Explain"));
    assert!(body.contains("Schema & Audit"));
    assert!(body.contains("/v1/query"));
    assert!(body.contains("/v1/stats"));
    assert!(body.contains("include_explain"));
    assert!(!body.contains("innerHTML"));
    assert!(!body.contains("outerHTML"));
    assert!(!body.contains("insertAdjacentHTML"));
    assert!(!body.contains("document.write"));
    assert!(!body.contains("window.confirm"));
    assert!(!body.contains("http://"));
    assert!(!body.contains("https://"));

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}
