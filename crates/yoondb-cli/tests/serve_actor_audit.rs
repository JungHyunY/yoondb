use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};
use tokio::net::TcpListener;
use yoondb_cli::server::{build_router, check_not_served, AppState, ServeConfig};
use yoondb_core::{default_audit_log_path, read_audit_file, YoonDb};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_db_path(label: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "yoondb_serve_test_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("test.ydb")
}

fn cleanup(db_path: &PathBuf) {
    if let Some(parent) = db_path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

async fn spawn_test_server(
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

#[tokio::test]
async fn serve_rejects_commit_without_actor_id() {
    let db_path = temp_db_path("reject_missing");
    let (base, lock, handle) = spawn_test_server(db_path.clone(), None).await;

    let url = format!("{base}/v1/commit");
    let body = json!({
        "branch": "main",
        "message": "missing actor",
        "upsert_nodes": [{
            "id": "n-missing",
            "node_type": "fact",
            "project": "demo",
            "title": "No Actor",
            "content": "Should be rejected"
        }]
    });
    let res = tokio::task::spawn_blocking(move || ureq::post(&url).send_json(body))
        .await
        .unwrap();

    match res {
        Err(ureq::Error::Status(code, resp)) => {
            assert_eq!(code, 400);
            let txt = resp.into_string().unwrap();
            assert!(txt.contains("actor_id is required"), "unexpected body: {txt}");
        }
        other => panic!("expected HTTP 400, got: {other:?}"),
    }

    let audit_path = default_audit_log_path(&db_path);
    let entries = read_audit_file(&audit_path, 10, None, None).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].op, "commit");
    assert_eq!(entries[0].status, "error");
    assert!(entries[0].error.as_deref().unwrap().contains("actor_id is required"));

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_commit_stamps_metadata_and_audit_log() {
    let db_path = temp_db_path("stamp_meta");
    let (base, lock, handle) = spawn_test_server(db_path.clone(), None).await;

    // 1. Header actor_id + preserves existing metadata.compact_text
    let u1 = format!("{base}/v1/commit");
    let b1 = json!({
        "branch": "main",
        "message": "via header",
        "upsert_nodes": [{
            "id": "n-header",
            "node_type": "constraint",
            "project": "demo",
            "title": "Header Rule",
            "content": "Use UTC timestamps.",
            "metadata": { "compact_text": "Use UTC only." }
        }]
    });
    let r1 = tokio::task::spawn_blocking(move || {
        ureq::post(&u1)
            .set("X-YoonDB-Actor-Id", "gemini-cli:2.5-pro")
            .set("X-YoonDB-Actor-Type", "agent")
            .set("X-YoonDB-Session-Id", "sess-hdr-1")
            .send_json(b1)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(r1.status(), 200);

    // 2. Body actor_id overrides header actor_id
    let u2 = format!("{base}/v1/commit");
    let b2 = json!({
        "branch": "main",
        "message": "via body",
        "actor_id": "claude-code:sonnet-4",
        "actor_type": "model",
        "upsert_nodes": [{
            "id": "n-body",
            "node_type": "fact",
            "project": "demo",
            "title": "Body Rule",
            "content": "Body overrides header."
        }]
    });
    let r2 = tokio::task::spawn_blocking(move || {
        ureq::post(&u2)
            .set("X-YoonDB-Actor-Id", "should-be-overridden")
            .send_json(b2)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(r2.status(), 200);

    // Verify audit via HTTP
    let ua = format!("{base}/v1/audit?limit=10");
    let audit_json: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&ua).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    let arr = audit_json.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["actor_id"], "claude-code:sonnet-4");
    assert_eq!(arr[0]["actor_type"], "model");
    assert_eq!(arr[1]["actor_id"], "gemini-cli:2.5-pro");
    assert_eq!(arr[1]["session_id"], "sess-hdr-1");

    // Shut down server and inspect persisted node metadata directly
    handle.abort();
    let _ = handle.await;
    drop(lock);

    let db = YoonDb::open(&db_path).unwrap();
    let snap = db.snapshot_branch("main").unwrap();
    let n1 = snap.nodes.get("n-header").unwrap();
    assert_eq!(n1.metadata["compact_text"], "Use UTC only.");
    assert_eq!(n1.metadata["actor_id"], "gemini-cli:2.5-pro");
    assert_eq!(n1.metadata["actor_type"], "agent");
    assert_eq!(n1.metadata["session_id"], "sess-hdr-1");
    assert!(n1.metadata["committed_at"].as_str().unwrap().ends_with('Z'));

    let n2 = snap.nodes.get("n-body").unwrap();
    assert_eq!(n2.metadata["actor_id"], "claude-code:sonnet-4");
    assert_eq!(n2.metadata["actor_type"], "model");

    cleanup(&db_path);
}

#[tokio::test]
async fn serve_concurrent_readers_and_writers() {
    let db_path = temp_db_path("concurrent");
    let (base, lock, handle) = spawn_test_server(db_path.clone(), None).await;

    let mut tasks = Vec::new();
    for i in 0..8 {
        let u = format!("{base}/v1/compile");
        tasks.push(tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                ureq::post(&u)
                    .set("X-YoonDB-Actor-Id", &format!("reader:{i}"))
                    .send_json(json!({ "project": "demo", "query": "rule" }))
            })
            .await
            .unwrap()
            .unwrap();
            assert_eq!(res.status(), 200);
        }));
    }
    for i in 0..4 {
        let u = format!("{base}/v1/commit");
        tasks.push(tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                ureq::post(&u).send_json(json!({
                    "branch": "main",
                    "actor_id": format!("writer:{i}"),
                    "actor_type": "agent",
                    "upsert_nodes": [{
                        "id": format!("cw-{i}"),
                        "node_type": "fact",
                        "project": "demo",
                        "title": format!("Rule {i}"),
                        "content": format!("Content for rule {i}")
                    }]
                }))
            })
            .await
            .unwrap()
            .unwrap();
            assert_eq!(res.status(), 200);
        }));
    }

    for t in tasks {
        t.await.unwrap();
    }

    let audit_path = default_audit_log_path(&db_path);
    let entries = read_audit_file(&audit_path, 100, None, None).unwrap();
    assert_eq!(entries.len(), 12);
    assert!(entries.iter().all(|e| e.status == "ok"));

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_mcp_http_records_agent_id() {
    let db_path = temp_db_path("mcp_http");
    let (base, lock, handle) = spawn_test_server(db_path.clone(), None).await;
    let url = format!("{base}/mcp");

    // 1. initialize with clientInfo and capture Mcp-Session-Id
    let u1 = url.clone();
    let (session_id, init_resp): (String, Value) = tokio::task::spawn_blocking(move || {
        let resp = ureq::post(&u1)
            .send_json(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "clientInfo": { "name": "claude-code", "version": "1.2.3" }
                }
            }))
            .unwrap();
        let sid = resp
            .header("mcp-session-id")
            .expect("missing Mcp-Session-Id header")
            .to_string();
        (sid, resp.into_json().unwrap())
    })
    .await
    .unwrap();
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "yoondb");

    // 2. ydb_commit_node uses session's clientInfo as fallback actor_id
    let u2 = url.clone();
    let sid2 = session_id.clone();
    let commit_resp: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&u2)
            .set("Mcp-Session-Id", &sid2)
            .send_json(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "ydb_commit_node",
                    "arguments": {
                        "branch": "main",
                        "node": {
                            "id": "mcp-n1",
                            "node_type": "fact",
                            "project": "demo",
                            "title": "MCP Node",
                            "content": "Written via Streamable HTTP MCP"
                        }
                    }
                }
            }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(commit_resp["result"]["isError"], false);

    // 3. ydb_compile_context over MCP HTTP
    let u3 = url.clone();
    let sid3 = session_id.clone();
    let compile_resp: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&u3)
            .set("Mcp-Session-Id", &sid3)
            .send_json(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "ydb_compile_context",
                    "arguments": { "project": "demo", "query": "MCP", "profile": "compact" }
                }
            }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(compile_resp["result"]["isError"], false);

    let audit_path = default_audit_log_path(&db_path);
    let entries = read_audit_file(&audit_path, 10, None, None).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e.actor_id == "claude-code/1.2.3"));
    assert!(entries.iter().all(|e| e.transport == "mcp-http"));

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_exclusive_file_lock_blocks_second_instance() {
    let db_path = temp_db_path("lock");
    let cfg = ServeConfig {
        db_path: db_path.clone(),
        host: "127.0.0.1".to_string(),
        port: 0,
        api_key: None,
        audit_log_path: None,
        no_audit_log: false,
        allow_anonymous_writes: false,
        no_ui: false,
        require_approval: false,
        embedder: None,
        backup_days: 0,
    };
    let (_state, lock) = AppState::open(&cfg).expect("first instance succeeds");

    let second = AppState::open(&cfg);
    match second {
        Err(e) => assert!(e.contains("database lock already held"), "unexpected: {e}"),
        Ok(_) => panic!("second instance should be blocked"),
    }

    let direct = check_not_served(&db_path);
    assert!(direct.is_err());
    assert!(direct.unwrap_err().contains("--endpoint"));

    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_non_loopback_requires_api_key() {
    let db_path = temp_db_path("non_loopback");
    let no_key_cfg = ServeConfig {
        db_path: db_path.clone(),
        host: "0.0.0.0".to_string(),
        port: 4100,
        api_key: None,
        audit_log_path: None,
        no_audit_log: false,
        allow_anonymous_writes: false,
        no_ui: false,
        require_approval: false,
        embedder: None,
        backup_days: 0,
    };
    let err = AppState::open(&no_key_cfg).err().expect("must refuse 0.0.0.0 without key");
    assert!(err.contains("without --api-key"));

    // With API key configured, Bearer auth is enforced on /v1/* while /health stays open
    let (base, lock, handle) =
        spawn_test_server(db_path.clone(), Some("secret-token-123".to_string())).await;

    let uh = format!("{base}/health");
    let health = tokio::task::spawn_blocking(move || ureq::get(&uh).call())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(health.status(), 200);

    let ua_no = format!("{base}/v1/audit");
    let unauth = tokio::task::spawn_blocking(move || ureq::get(&ua_no).call())
        .await
        .unwrap();
    match unauth {
        Err(ureq::Error::Status(401, _)) => {}
        other => panic!("expected 401, got {other:?}"),
    }

    let ua_ok = format!("{base}/v1/audit");
    let authed = tokio::task::spawn_blocking(move || {
        ureq::get(&ua_ok)
            .set("Authorization", "Bearer secret-token-123")
            .call()
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(authed.status(), 200);

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}

#[tokio::test]
async fn serve_mcp_http_isolates_concurrent_sessions() {
    let db_path = temp_db_path("mcp_isolate");
    let (base, lock, handle) = spawn_test_server(db_path.clone(), None).await;
    let url = format!("{base}/mcp");

    // Initialize client A (cursor/1.0)
    let ua = url.clone();
    let sid_a = tokio::task::spawn_blocking(move || {
        ureq::post(&ua)
            .send_json(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "clientInfo": { "name": "cursor", "version": "1.0" } }
            }))
            .unwrap()
            .header("mcp-session-id")
            .unwrap()
            .to_string()
    })
    .await
    .unwrap();

    // Initialize client B (n8n/2.0) AFTER A
    let ub = url.clone();
    let sid_b = tokio::task::spawn_blocking(move || {
        ureq::post(&ub)
            .send_json(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "initialize",
                "params": { "clientInfo": { "name": "n8n", "version": "2.0" } }
            }))
            .unwrap()
            .header("mcp-session-id")
            .unwrap()
            .to_string()
    })
    .await
    .unwrap();
    assert_ne!(sid_a, sid_b);

    // Client A commits with sid_a -> must be attributed to cursor/1.0
    let uca = url.clone();
    let sa = sid_a.clone();
    let resp_a: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&uca)
            .set("Mcp-Session-Id", &sa)
            .send_json(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "ydb_commit_node",
                    "arguments": {
                        "branch": "main",
                        "node": { "id": "node-a", "node_type": "fact", "project": "iso", "title": "A", "content": "From A" }
                    }
                }
            }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(resp_a["result"]["isError"], false);

    // Client B commits with sid_b -> must be attributed to n8n/2.0
    let ucb = url.clone();
    let sb = sid_b.clone();
    let resp_b: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&ucb)
            .set("Mcp-Session-Id", &sb)
            .send_json(json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "ydb_commit_node",
                    "arguments": {
                        "branch": "main",
                        "node": { "id": "node-b", "node_type": "fact", "project": "iso", "title": "B", "content": "From B" }
                    }
                }
            }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(resp_b["result"]["isError"], false);

    // Request WITHOUT Mcp-Session-Id and WITHOUT actor_id must NOT inherit B's clientInfo
    let u_anon = url.clone();
    let resp_anon: Value = tokio::task::spawn_blocking(move || {
        ureq::post(&u_anon)
            .send_json(json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "ydb_commit_node",
                    "arguments": {
                        "branch": "main",
                        "node": { "id": "node-x", "node_type": "fact", "project": "iso", "title": "X", "content": "No session" }
                    }
                }
            }))
            .unwrap()
            .into_json()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(resp_anon["error"]["code"], -32602);

    // Verify DELETE /mcp clears session cleanly
    let u_del = url.clone();
    let sa_del = sid_a.clone();
    let del_status = tokio::task::spawn_blocking(move || {
        ureq::request("DELETE", &u_del)
            .set("Mcp-Session-Id", &sa_del)
            .call()
            .unwrap()
            .status()
    })
    .await
    .unwrap();
    assert_eq!(del_status, 204);

    // Verify audit records
    let u_audit = format!("{base}/v1/audit?limit=10");
    let entries: Value = tokio::task::spawn_blocking(move || {
        ureq::get(&u_audit).call().unwrap().into_json().unwrap()
    })
    .await
    .unwrap();
    let arr = entries.as_array().unwrap();
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["status"], "error");
    assert_eq!(arr[1]["actor_id"], "n8n/2.0");
    assert_eq!(arr[2]["actor_id"], "cursor/1.0");

    handle.abort();
    let _ = handle.await;
    drop(lock);

    let db = YoonDb::open(&db_path).unwrap();
    let snap = db.snapshot_branch("main").unwrap();
    assert_eq!(snap.nodes.get("node-a").unwrap().metadata["actor_id"], "cursor/1.0");
    assert_eq!(snap.nodes.get("node-b").unwrap().metadata["actor_id"], "n8n/2.0");

    cleanup(&db_path);
}

#[tokio::test]
async fn serve_rejects_non_json_content_type_on_commit() {
    let db_path = temp_db_path("non_json_ct");
    let (base, lock, handle) = spawn_test_server(db_path.clone(), None).await;

    let url = format!("{base}/v1/commit");
    let res = tokio::task::spawn_blocking(move || {
        ureq::post(&url)
            .set("Content-Type", "text/plain")
            .set("X-YoonDB-Actor-Id", "user:csrf-test")
            .send_string(r#"{"branch":"main","upsert_nodes":[]}"#)
    })
    .await
    .unwrap();

    match res {
        Err(ureq::Error::Status(code, _)) => assert!(code == 415 || code == 400, "unexpected HTTP {code}"),
        other => panic!("expected 415/400 for text/plain, got: {other:?}"),
    }

    handle.abort();
    drop(lock);
    cleanup(&db_path);
}
