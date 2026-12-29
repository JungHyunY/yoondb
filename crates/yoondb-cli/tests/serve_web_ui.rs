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
        backup_days: 0,
        require_approval: false,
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

#[tokio::test]
async fn serve_update_node_modifies_content_preserves_created_by_and_audits() {
    let db_path = temp_db_path("update_node");
    let (base, lock, handle) = spawn_ui_server(db_path.clone(), None, false).await;

    // Seed node as user:author
    let uc = format!("{base}/v1/commit");
    tokio::task::spawn_blocking(move || {
        ureq::post(&uc)
            .set("X-YoonDB-Actor-Id", "user:author")
            .set("X-YoonDB-Actor-Type", "user")
            .send_json(json!({
                "branch": "main",
                "upsert_nodes": [{
                    "id": "c-upd-1",
                    "node_type": "constraint",
                    "project": "default",
                    "title": "Initial",
                    "content": "Initial rule text.",
                    "tags": ["v1"],
                    "metadata": { "compact_text": "Initial summary.", "priority": 1 }
                }]
            }))
            .unwrap();
    })
    .await
    .unwrap();

    // Missing actor_id -> 400
    let u_bad = format!("{base}/v1/nodes/c-upd-1");
    let bad = tokio::task::spawn_blocking(move || {
        ureq::put(&u_bad).send_json(json!({ "content": "No actor" }))
    })
    .await
    .unwrap();
    match bad {
        Err(ureq::Error::Status(400, _)) => {}
        other => panic!("expected 400 without actor_id, got {other:?}"),
    }

    // Non-existent id -> 404
    let u_404 = format!("{base}/v1/nodes/does-not-exist");
    let not_found = tokio::task::spawn_blocking(move || {
        ureq::put(&u_404)
            .set("X-YoonDB-Actor-Id", "user:editor")
            .send_json(json!({ "content": "Ghost" }))
    })
    .await
    .unwrap();
    match not_found {
        Err(ureq::Error::Status(404, _)) => {}
        other => panic!("expected 404, got {other:?}"),
    }

    // Valid update as user:editor
    let u_ok = format!("{base}/v1/nodes/c-upd-1");
    let updated: Value = tokio::task::spawn_blocking(move || {
        ureq::put(&u_ok)
            .set("X-YoonDB-Actor-Id", "user:editor")
            .set("X-YoonDB-Actor-Type", "user")
            .send_json(json!({
                "content": "Updated rule text.",
                "compact_text": "Updated summary.",
                "tags": ["v2"],
                "priority": 2
            }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();

    assert_eq!(updated["id"], "c-upd-1");
    assert_eq!(updated["content"], "Updated rule text.");
    assert_eq!(updated["compact_text"], "Updated summary.");
    assert_eq!(updated["priority"], 2);
    assert_eq!(updated["actor_id"], "user:editor");
    assert_eq!(updated["created_by"], "user:author");
    assert!(updated["created_at"].as_str().unwrap().ends_with('Z'));

    // Verify audit contains op="update"
    let u_audit = format!("{base}/v1/audit?op=update&limit=10");
    let audits: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&u_audit).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    let arr = audits.as_array().unwrap();
    assert!(arr.iter().any(|r| r["status"] == "ok" && r["actor_id"] == "user:editor"));
    assert!(arr.iter().any(|r| r["status"] == "error"));

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_archive_and_restore_node_affects_compile_and_is_idempotent() {
    let db_path = temp_db_path("archive_restore");
    let (base, lock, handle) = spawn_ui_server(db_path.clone(), None, false).await;

    let uc = format!("{base}/v1/commit");
    tokio::task::spawn_blocking(move || {
        ureq::post(&uc)
            .set("X-YoonDB-Actor-Id", "user:owner")
            .send_json(json!({
                "branch": "main",
                "upsert_nodes": [{
                    "id": "c-toggle",
                    "node_type": "constraint",
                    "project": "default",
                    "title": "Toggle",
                    "content": "Include me only when active."
                }]
            }))
            .unwrap();
    })
    .await
    .unwrap();

    // Archive #1 -> changed: true
    let ua1 = format!("{base}/v1/nodes/c-toggle/archive");
    let a1: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&ua1)
            .set("X-YoonDB-Actor-Id", "user:reviewer")
            .send_json(json!({ "reason": "obsolete" }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(a1["status"], "archived");
    assert_eq!(a1["changed"], true);

    // Archive #2 -> idempotent changed: false
    let ua2 = format!("{base}/v1/nodes/c-toggle/archive");
    let a2: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&ua2)
            .set("X-YoonDB-Actor-Id", "user:reviewer")
            .send_json(json!({}))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(a2["status"], "archived");
    assert_eq!(a2["changed"], false);

    // Default GET /v1/nodes excludes archived
    let un_act = format!("{base}/v1/nodes");
    let act: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&un_act).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(act.as_array().unwrap().len(), 0);

    // GET /v1/nodes?status=archived returns it
    let un_arch = format!("{base}/v1/nodes?status=archived");
    let arch_list: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&un_arch).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(arch_list.as_array().unwrap().len(), 1);
    assert_eq!(arch_list[0]["status"], "archived");
    assert_eq!(arch_list[0]["archived_by"], "user:reviewer");

    // Compile excludes archived
    let ucomp1 = format!("{base}/v1/compile");
    let comp1: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&ucomp1)
            .send_json(json!({ "profile": "compact" }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(!comp1["included_ids"].as_array().unwrap().contains(&json!("c-toggle")));

    // Restore #1 -> changed: true
    let ur1 = format!("{base}/v1/nodes/c-toggle/restore");
    let r1: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&ur1)
            .set("X-YoonDB-Actor-Id", "user:owner")
            .send_json(json!({}))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(r1["status"], "active");
    assert_eq!(r1["changed"], true);

    // Restore #2 -> idempotent changed: false
    let ur2 = format!("{base}/v1/nodes/c-toggle/restore");
    let r2: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&ur2)
            .set("X-YoonDB-Actor-Id", "user:owner")
            .send_json(json!({}))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(r2["changed"], false);

    // Compile includes restored node again
    let ucomp2 = format!("{base}/v1/compile");
    let comp2: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&ucomp2)
            .send_json(json!({ "profile": "compact" }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(comp2["included_ids"].as_array().unwrap().contains(&json!("c-toggle")));

    // Audit records both archive and restore
    let u_audit = format!("{base}/v1/audit?limit=20");
    let audits: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&u_audit).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    let ops: Vec<&str> = audits
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["op"].as_str())
        .collect();
    assert!(ops.contains(&"archive"));
    assert!(ops.contains(&"restore"));

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_nodes_status_filter_validates_query() {
    let db_path = temp_db_path("status_filter");
    let (base, lock, handle) = spawn_ui_server(db_path.clone(), None, false).await;

    let uc = format!("{base}/v1/commit");
    tokio::task::spawn_blocking(move || {
        ureq::post(&uc)
            .set("X-YoonDB-Actor-Id", "user:a")
            .send_json(json!({
                "branch": "main",
                "upsert_nodes": [
                    { "id": "n-act", "node_type": "fact", "project": "default", "title": "A", "content": "Active node" },
                    { "id": "n-arc", "node_type": "fact", "project": "default", "title": "B", "content": "To archive" }
                ]
            }))
            .unwrap();
    })
    .await
    .unwrap();

    let ua = format!("{base}/v1/nodes/n-arc/archive");
    tokio::task::spawn_blocking(move || {
        ureq::post(&ua)
            .set("X-YoonDB-Actor-Id", "user:a")
            .send_json(json!({}))
            .unwrap();
    })
    .await
    .unwrap();

    for (qs, expected_len) in [("active", 1), ("archived", 1), ("all", 2)] {
        let u = format!("{base}/v1/nodes?status={qs}");
        let v: Value = tokio::task::spawn_blocking(move || {
            ureq::get(&u).call().unwrap().into_json().unwrap()
        })
        .await
        .unwrap();
        assert_eq!(v.as_array().unwrap().len(), expected_len, "status={qs}");
    }

    let u_bad = format!("{base}/v1/nodes?status=bogus");
    let bad = tokio::task::spawn_blocking(move || ureq::get(&u_bad).call())
        .await
        .unwrap();
    match bad {
        Err(ureq::Error::Status(400, _)) => {}
        other => panic!("expected 400 on invalid status, got {other:?}"),
    }

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_update_archive_restore_enforce_json_and_auth() {
    let db_path = temp_db_path("enforce_json_auth");
    let (base, lock, handle) =
        spawn_ui_server(db_path.clone(), Some("k-secret".to_string()), false).await;

    // Seed node with auth
    let uc = format!("{base}/v1/commit");
    tokio::task::spawn_blocking(move || {
        ureq::post(&uc)
            .set("Authorization", "Bearer k-secret")
            .set("X-YoonDB-Actor-Id", "user:a")
            .send_json(json!({
                "branch": "main",
                "upsert_nodes": [{ "id": "n1", "node_type": "fact", "project": "default", "title": "T", "content": "C" }]
            }))
            .unwrap();
    })
    .await
    .unwrap();

    // Unauthenticated PUT -> 401
    let u1 = format!("{base}/v1/nodes/n1");
    let r1 = tokio::task::spawn_blocking(move || {
        ureq::put(&u1).set("X-YoonDB-Actor-Id", "user:a").send_json(json!({ "content": "X" }))
    })
    .await
    .unwrap();
    match r1 {
        Err(ureq::Error::Status(401, _)) => {}
        other => panic!("expected 401, got {other:?}"),
    }

    // Wrong Content-Type -> 415/400
    let u2 = format!("{base}/v1/nodes/n1/archive");
    let r2 = tokio::task::spawn_blocking(move || {
        ureq::post(&u2)
            .set("Authorization", "Bearer k-secret")
            .set("Content-Type", "text/plain")
            .set("X-YoonDB-Actor-Id", "user:a")
            .send_string("{}")
    })
    .await
    .unwrap();
    match r2 {
        Err(ureq::Error::Status(code, _)) => assert!(code == 415 || code == 400, "got {code}"),
        other => panic!("expected 415/400, got {other:?}"),
    }

    // Authorized JSON archive -> 200
    let u3 = format!("{base}/v1/nodes/n1/archive");
    let r3 = tokio::task::spawn_blocking(move || {
        ureq::post(&u3)
            .set("Authorization", "Bearer k-secret")
            .set("X-YoonDB-Actor-Id", "user:a")
            .send_json(json!({}))
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(r3.status(), 200);

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[test]
fn studio_html_supports_edit_archive_restore_without_xss_or_cdn() {
    let html = include_str!("../assets/studio.html");
    for forbidden in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "window.confirm",
        "http://",
        "https://",
    ] {
        assert!(!html.contains(forbidden), "forbidden token in studio.html: {forbidden}");
    }
    assert!(html.contains("/archive"));
    assert!(html.contains("/restore"));
    assert!(html.contains("\"PUT\""));
    assert!(html.contains("confirmArchiveBtn"));
}

#[tokio::test]
async fn serve_links_lists_stored_edges_and_names_written_in_the_text() {
    let db_path = temp_db_path("links");
    let (base, lock, handle) = spawn_ui_server(db_path.clone(), None, false).await;
    let node = |id: &str, project: &str, content: &str| {
        json!({ "id": id, "node_type": "fact", "project": project, "title": id, "content": content, "user_said": "", "agent_added": "x" })
    };
    let commit = json!({
        "actor_id": "tester",
        "actor_type": "user",
        "upsert_nodes": [
            node("fact-a", "app", "fact-b를 따른다. shop.web과 app도 있다"),
            node("fact-b", "app", "fact-gone, fact-bb, shopping"),
            node("fact-c", "shop.web", "My Tool 1과 같이 쓴다"),
            node("fact-d", "My Tool", "")
        ],
        "upsert_edges": [{ "id": "e1", "from_node_id": "fact-b", "to_node_id": "fact-c", "edge_type": "depends_on", "metadata": {} }]
    });
    let links: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&format!("{base}/v1/commit")).send_json(commit).unwrap();
        ureq::get(&format!("{base}/v1/links")).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    let found: Vec<[&str; 3]> =
        links.as_array().unwrap().iter().map(|l| [&l["from"], &l["to"], &l["kind"]].map(|v| v.as_str().unwrap())).collect();
    assert_eq!(
        found,
        [
            ["fact-a", "fact-b", "mentions"],
            ["fact-a", "shop.web", "mentions_project"],
            ["fact-b", "fact-c", "depends_on"],
            ["fact-c", "My Tool", "mentions_project"],
        ]
    );
    handle.abort();
    drop(lock);
    cleanup(&db_path);
}
