use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};
use tokio::net::TcpListener;
use yoondb_cli::server::{build_router, AppState, ServeConfig};

static UI_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_db_path(label: &str) -> PathBuf {
    let id = UI_TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "yoondb_ui_test_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("studio.ydb")
}

fn cleanup(db_path: &PathBuf) {
    if let Some(parent) = db_path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

async fn spawn_ui_server(
    db_path: PathBuf,
    api_key: Option<String>,
    no_ui: bool,
) -> (String, yoondb_cli::server::ServeLock, tokio::task::JoinHandle<()>) {
    let cfg = ServeConfig {
        db_path,
        host: "127.0.0.1".to_string(),
        port: 0,
        api_key,
        audit_log_path: None,
        no_audit_log: false,
        allow_anonymous_writes: false,
        no_ui,
        embedder: None,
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

#[tokio::test]
async fn serve_root_serves_studio_html_with_security_headers() {
    let db_path = temp_db_path("root_headers");
    let (base, lock, handle) = spawn_ui_server(db_path.clone(), None, false).await;

    let url = format!("{base}/");
    let (status, ct, nosniff, xfo, refpol, csp, body) = tokio::task::spawn_blocking(move || {
        let resp = ureq::get(&url).call().unwrap();
        (
            resp.status(),
            resp.header("content-type").unwrap_or("").to_string(),
            resp.header("x-content-type-options").unwrap_or("").to_string(),
            resp.header("x-frame-options").unwrap_or("").to_string(),
            resp.header("referrer-policy").unwrap_or("").to_string(),
            resp.header("content-security-policy").unwrap_or("").to_string(),
            resp.into_string().unwrap(),
        )
    })
    .await
    .unwrap();

    assert_eq!(status, 200);
    assert!(ct.starts_with("text/html"));
    assert_eq!(nosniff, "nosniff");
    assert_eq!(xfo, "DENY");
    assert_eq!(refpol, "no-referrer");
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("connect-src 'self'"));
    assert!(!body.contains("<script src=\"http"));
    assert!(!body.contains("<link rel=\"stylesheet\" href=\"http"));
    assert!(!body.contains("innerHTML"));
    assert!(!body.contains("outerHTML"));
    assert!(!body.contains("document.write"));
    assert!(!body.contains("insertAdjacentHTML"));
    assert!(body.contains("YoonDB Studio"));

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_no_ui_returns_404_on_root() {
    let db_path = temp_db_path("no_ui");
    let (base, lock, handle) = spawn_ui_server(db_path.clone(), None, true).await;

    let u_root = format!("{base}/");
    let root_res = tokio::task::spawn_blocking(move || ureq::get(&u_root).call())
        .await
        .unwrap();
    match root_res {
        Err(ureq::Error::Status(404, _)) => {}
        other => panic!("expected 404 on / with --no-ui, got: {other:?}"),
    }

    let u_health = format!("{base}/health");
    let health: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&u_health).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(health["ui_enabled"], false);
    assert_eq!(health["auth_required"], false);

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_nodes_lists_and_filters_committed_cards() {
    let db_path = temp_db_path("nodes_filter");
    let (base, lock, handle) = spawn_ui_server(db_path.clone(), None, false).await;

    let u1 = format!("{base}/v1/commit");
    tokio::task::spawn_blocking(move || {
        ureq::post(&u1)
            .set("X-YoonDB-Actor-Id", "user:pm-kim")
            .set("X-YoonDB-Actor-Type", "user")
            .send_json(json!({
                "branch": "main",
                "upsert_nodes": [{
                    "id": "c-email-1",
                    "node_type": "constraint",
                    "project": "default",
                    "title": "Email Tone",
                    "content": "Keep customer emails polite and concise.",
                    "tags": ["email", "tone"],
                    "metadata": { "compact_text": "Polite concise emails.", "priority": 2 }
                }]
            }))
            .unwrap();
    })
    .await
    .unwrap();

    let u2 = format!("{base}/v1/commit");
    tokio::task::spawn_blocking(move || {
        ureq::post(&u2)
            .send_json(json!({
                "branch": "main",
                "actor_id": "claude-code:sonnet-4",
                "actor_type": "agent",
                "upsert_nodes": [{
                    "id": "ap-ticket-1",
                    "node_type": "antipattern",
                    "project": "default",
                    "title": "No Internal IDs",
                    "content": "Never expose internal ticket numbers.",
                    "tags": ["privacy"],
                    "metadata": { "priority": 1 }
                }]
            }))
            .unwrap();
    })
    .await
    .unwrap();

    // All nodes (priority DESC)
    let u_all = format!("{base}/v1/nodes");
    let all: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&u_all).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    let arr = all.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["id"], "c-email-1");
    assert_eq!(arr[0]["kind"], "constraint");
    assert_eq!(arr[0]["compact_text"], "Polite concise emails.");
    assert_eq!(arr[0]["actor_id"], "user:pm-kim");
    assert_eq!(arr[1]["id"], "ap-ticket-1");
    assert_eq!(arr[1]["actor_id"], "claude-code:sonnet-4");

    // kind filter
    let u_kind = format!("{base}/v1/nodes?kind=antipattern");
    let by_kind: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&u_kind).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(by_kind.as_array().unwrap().len(), 1);
    assert_eq!(by_kind[0]["id"], "ap-ticket-1");

    // q filter (case-insensitive substring)
    let u_q = format!("{base}/v1/nodes?q=POLITE");
    let by_q: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&u_q).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(by_q.as_array().unwrap().len(), 1);
    assert_eq!(by_q[0]["id"], "c-email-1");

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_api_key_allows_ui_shell_but_protects_nodes_api() {
    let db_path = temp_db_path("auth_ui");
    let (base, lock, handle) =
        spawn_ui_server(db_path.clone(), Some("ui-secret-key".to_string()), false).await;

    let u_root = format!("{base}/");
    let root = tokio::task::spawn_blocking(move || ureq::get(&u_root).call())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root.status(), 200);

    let u_health = format!("{base}/health");
    let health: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&u_health).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(health["auth_required"], true);
    assert_eq!(health["ui_enabled"], true);

    let u_nodes_no = format!("{base}/v1/nodes");
    let no_auth = tokio::task::spawn_blocking(move || ureq::get(&u_nodes_no).call())
        .await
        .unwrap();
    match no_auth {
        Err(ureq::Error::Status(401, _)) => {}
        other => panic!("expected 401 without bearer token, got: {other:?}"),
    }

    let u_nodes_ok = format!("{base}/v1/nodes");
    let with_auth = tokio::task::spawn_blocking(move || {
        ureq::get(&u_nodes_ok)
            .set("Authorization", "Bearer ui-secret-key")
            .call()
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(with_auth.status(), 200);

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}
