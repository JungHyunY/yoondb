//! 승인 모드: 에이전트의 쓰기는 제안으로 남고, 사용자가 승인해야 기억이 된다.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};
use tokio::net::TcpListener;
use yoondb_cli::server::{build_router, AppState, ServeConfig, ServeLock};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Server {
    base: String,
    /// PIN으로 연 사용자 세션. 승인 모드에서만 있다.
    token: String,
    dir: PathBuf,
    lock: Option<ServeLock>,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    /// 승인 모드면 사용자가 PIN을 정해 둔 상태로 시작한다.
    async fn start(require_approval: bool) -> Self {
        let mut s = Self::start_without_pin(require_approval).await;
        if require_approval {
            let (code, v) = s.post("/v1/pin", "user", json!({"pin": "2468"})).await;
            assert_eq!(code, 200, "{v}");
            s.token = v["token"].as_str().unwrap().to_string();
        }
        s
    }

    async fn start_without_pin(require_approval: bool) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "yoondb_approval_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, lock) = AppState::open(&ServeConfig {
            db_path: dir.join("t.ydb"),
            host: "127.0.0.1".into(),
            port: 0,
            api_key: None,
            audit_log_path: None,
            no_audit_log: false,
            allow_anonymous_writes: false,
            no_ui: true,
            require_approval,
            embedder: None,
            backup_days: 0,
        })
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = build_router(state);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base, token: String::new(), dir, lock: Some(lock), task }
    }

    async fn send(&self, method: &str, path: &str, actor_type: &str, body: Value) -> (u16, Value) {
        let url = format!("{}{path}", self.base);
        let (method, actor_type) = (method.to_string(), actor_type.to_string());
        let token = if actor_type == "user" { self.token.clone() } else { String::new() };
        tokio::task::spawn_blocking(move || {
            let req = ureq::request(&method, &url)
                .set("X-YoonDB-Actor-Id", &format!("{actor_type}/1"))
                .set("X-YoonDB-Actor-Type", &actor_type)
                .set("X-YoonDB-User-Token", &token);
            let res = if method == "GET" { req.call() } else { req.send_json(body) };
            match res {
                Ok(r) | Err(ureq::Error::Status(_, r)) => (r.status(), r.into_json().unwrap()),
                Err(e) => panic!("{e}"),
            }
        })
        .await
        .unwrap()
    }

    async fn post(&self, path: &str, actor_type: &str, body: Value) -> (u16, Value) {
        self.send("POST", path, actor_type, body).await
    }

    async fn tool(&self, actor_type: &str, name: &str, args: Value) -> (bool, String) {
        let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
        let (_, v) = self.post("/mcp", actor_type, body).await;
        let r = &v["result"];
        (r["isError"] == false, r["content"][0]["text"].as_str().unwrap_or(&v.to_string()).to_string())
    }

    async fn active(&self, id: &str) -> Option<Value> {
        let (_, v) = self.send("GET", "/v1/nodes?status=active", "user", json!(null)).await;
        v.as_array().unwrap().iter().find(|n| n["id"] == id).cloned()
    }

    async fn proposals(&self) -> Vec<Value> {
        self.send("GET", "/v1/proposals", "user", json!(null)).await.1.as_array().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
        self.lock.take();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn rule(content: &str) -> Value {
    json!({"id": "rule-x", "node_type": "constraint", "project": "app", "title": "Rule X", "content": content,
        "user_said": content, "agent_added": ""})
}

#[tokio::test]
async fn agent_write_is_not_used_until_the_user_approves_it() {
    let s = Server::start(true).await;
    let (ok, text) = s.tool("agent", "ydb_commit_node", json!({"node": rule("zebra port")})).await;
    assert!(ok, "{text}");
    assert!(text.contains("\"status\":\"proposed\""), "{text}");

    assert!(s.active("rule-x").await.is_none());
    let ask = json!({"query": "zebra", "project": "app"});
    assert!(!s.tool("agent", "recall", ask.clone()).await.1.contains("zebra port"));
    let (_, ctx) = s.tool("agent", "ydb_compile_context", json!({"project": "app", "query": "zebra"})).await;
    assert!(!ctx.contains("zebra port"), "{ctx}");
    let (_, hits) = s.tool("agent", "ydb_query_hybrid", json!({"lexical": "zebra"})).await;
    assert!(!hits.contains("zebra port"), "{hits}");
    let (_, capsule) = s.tool("agent", "ydb_diff_capsule", json!({})).await;
    assert!(!capsule.contains("Rule X"), "{capsule}");

    let pending = s.proposals().await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["target_id"], "rule-x");
    assert_eq!(pending[0]["op"], "upsert");
    assert_eq!(pending[0]["current"], Value::Null);

    let (code, body) = s.post("/v1/proposals/approve", "user", json!({"id": pending[0]["id"]})).await;
    assert_eq!(code, 200, "{body}");
    let node = s.active("rule-x").await.unwrap();
    assert_eq!(node["content"], "zebra port");
    assert_eq!(node["actor_id"], "agent/1", "작성자는 제안한 에이전트로 남는다");
    assert!(s.tool("agent", "recall", ask).await.1.contains("zebra port"));
    assert!(s.proposals().await.is_empty());
}

#[tokio::test]
async fn agent_cannot_change_or_remove_an_active_entry_by_any_path() {
    let s = Server::start(true).await;
    let commit = |n: Value| json!({"upsert_nodes": [n]});
    assert_eq!(s.post("/v1/commit", "user", commit(rule("original"))).await.0, 200);

    // MCP에서는 user라고 밝혀도 제안이 된다.
    let (_, t) = s.tool("user", "ydb_commit", json!({"actor_type": "user", "upsert_nodes": [rule("spoofed")]})).await;
    assert!(t.contains("proposed"), "{t}");
    for actor in ["agent", "model", "service", "unknown"] {
        let (code, v) = s.post("/v1/commit", actor, commit(rule("overwritten"))).await;
        assert_eq!((code, &v["status"]), (200, &json!("proposed")), "{actor}");
    }
    let (_, v) = s.post("/v1/commit", "agent", json!({"delete_nodes": ["rule-x"]})).await;
    assert_eq!(v["status"], "proposed");
    assert_eq!(s.send("PUT", "/v1/nodes/rule-x", "agent", json!({"content": "changed"})).await.0, 403);
    assert_eq!(s.post("/v1/nodes/rule-x/archive", "agent", json!({})).await.0, 403);

    assert_eq!(s.active("rule-x").await.unwrap()["content"], "original");
}

#[tokio::test]
async fn agent_cannot_approve_and_proposals_cannot_be_activated_sideways() {
    let s = Server::start(true).await;
    s.tool("agent", "ydb_commit_node", json!({"node": rule("x")})).await;
    let id = s.proposals().await[0]["id"].as_str().unwrap().to_string();
    assert_eq!(s.post("/v1/proposals/approve", "agent", json!({"id": id})).await.0, 403);
    let path = format!("/v1/nodes/{}/restore", id.replace(':', "%3A").replace('/', "%2F"));
    assert_eq!(s.post(&path, "user", json!({})).await.0, 400);
    let (ok, t) = s.tool("agent", "ydb_commit_node", json!({"node": {"id": "proposal:z", "node_type": "fact", "project": "app", "title": "z", "content": "z"}})).await;
    assert!(!ok && t.contains("reserved"), "{t}");
    assert!(s.active("rule-x").await.is_none());
}

#[tokio::test]
async fn approving_a_stale_proposal_needs_force() {
    let s = Server::start(true).await;
    s.post("/v1/commit", "user", json!({"upsert_nodes": [rule("v1")]})).await;
    s.tool("agent", "ydb_commit_node", json!({"node": rule("from agent")})).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    s.post("/v1/commit", "user", json!({"upsert_nodes": [rule("v2")]})).await;

    let p = s.proposals().await.remove(0);
    assert_eq!(p["target_changed"], true);
    assert_eq!(p["current"]["content"], "v2");
    let (code, _) = s.post("/v1/proposals/approve", "user", json!({"id": p["id"]})).await;
    assert_eq!(code, 409);
    assert_eq!(s.active("rule-x").await.unwrap()["content"], "v2");
    let (code, _) = s.post("/v1/proposals/approve", "user", json!({"id": p["id"], "force": true})).await;
    assert_eq!(code, 200);
    assert_eq!(s.active("rule-x").await.unwrap()["content"], "from agent");
}

#[tokio::test]
async fn delete_proposal_removes_the_entry_and_reject_leaves_it() {
    let s = Server::start(true).await;
    s.post("/v1/commit", "user", json!({"upsert_nodes": [rule("keep")]})).await;
    let delete = json!({"delete_nodes": ["rule-x"]});
    s.tool("agent", "ydb_commit", delete.clone()).await;
    let id = s.proposals().await[0]["id"].clone();
    assert_eq!(s.post("/v1/proposals/reject", "user", json!({"id": id})).await.0, 200);
    assert!(s.proposals().await.is_empty());
    assert!(s.active("rule-x").await.is_some());

    s.tool("agent", "ydb_commit", delete).await;
    assert_eq!(s.post("/v1/proposals/approve", "user", json!({"id": id})).await.0, 200);
    assert!(s.active("rule-x").await.is_none());
}

#[tokio::test]
async fn without_the_flag_agents_write_directly() {
    let s = Server::start(false).await;
    s.tool("agent", "ydb_commit_node", json!({"node": rule("direct")})).await;
    assert_eq!(s.active("rule-x").await.unwrap()["content"], "direct");
}

#[tokio::test]
async fn an_entry_without_a_kind_is_refused_with_the_kinds_to_choose_from() {
    for require_approval in [true, false] {
        let s = Server::start(require_approval).await;
        let mut node = rule("커밋 전에 테스트를 돌린다");
        node.as_object_mut().unwrap().remove("node_type");
        node["kind"] = json!("constraint");

        let (ok, text) = s.tool("agent", "ydb_commit_node", json!({"node": node, "actor_id": "agent/1"})).await;
        assert!(!ok, "{text}");
        assert!(text.contains("node_type") && text.contains("constraint") && text.contains("rule-x"), "{text}");
        let (status, _) = s.post("/v1/commit", "agent", json!({"upsert_nodes": [node]})).await;
        assert_ne!(status, 200);
        assert!(s.proposals().await.is_empty());
        assert!(s.active("rule-x").await.is_none());
    }
}

#[tokio::test]
async fn an_entry_without_a_project_is_refused() {
    let s = Server::start(true).await;
    let mut node = rule("커밋 전에 테스트를 돌린다");
    node.as_object_mut().unwrap().remove("project");
    let (ok, text) = s.tool("agent", "ydb_commit_node", json!({"node": node, "actor_id": "agent/1"})).await;
    assert!(!ok && text.contains("project is missing"), "{text}");
    assert!(s.proposals().await.is_empty());
}

#[tokio::test]
async fn an_entry_saved_as_a_note_is_refused_like_one_without_a_kind() {
    let s = Server::start(true).await;
    let mut node = rule("커밋 전에 테스트를 돌린다");
    node["node_type"] = json!("note");
    let (ok, text) = s.tool("agent", "ydb_commit_node", json!({"node": node, "actor_id": "agent/1"})).await;
    assert!(!ok && text.contains("rule-x") && text.contains("decision"), "{text}");
    let (status, _) = s.post("/v1/commit", "agent", json!({"upsert_nodes": [node]})).await;
    assert_ne!(status, 200);
    assert!(s.proposals().await.is_empty());
}

#[tokio::test]
async fn a_proposed_rule_or_decision_must_say_what_the_user_said_and_what_the_agent_added() {
    let s = Server::start(true).await;
    let said = "직접 고칠 수 있게 해 줘";
    for kind in ["constraint", "antipattern", "decision"] {
        let mut node = rule("다른 에이전트도 고칠 수 있게 만든다");
        node["node_type"] = json!(kind);
        for (field, value) in [("user_said", said), ("agent_added", "안내서를 적는다")] {
            node.as_object_mut().unwrap().remove(field);
            let (ok, text) = s.tool("agent", "ydb_commit_node", json!({"node": node})).await;
            assert!(!ok && text.contains("rule-x") && text.contains(field), "{kind} {field}: {text}");
            assert!(s.proposals().await.is_empty());
            node[field] = json!(value);
        }
        let (ok, text) = s.tool("agent", "ydb_commit_node", json!({"node": node})).await;
        assert!(ok, "{text}");
        let shown = s.proposals().await.remove(0);
        assert_eq!((&shown["user_said"], &shown["agent_added"]), (&json!(said), &json!("안내서를 적는다")));
        s.post("/v1/proposals/approve", "user", json!({"id": shown["id"], "force": true})).await;
        assert_eq!(s.active("rule-x").await.unwrap()["metadata"]["user_said"], said, "kept after approval");
    }
}

#[tokio::test]
async fn an_entry_the_user_did_not_ask_for_says_so_with_an_empty_quote() {
    let s = Server::start(true).await;
    let mut node = rule("커밋 전에 테스트를 돌린다");
    node["user_said"] = json!("  ");
    node.as_object_mut().unwrap().remove("agent_added");
    let (ok, text) = s.tool("agent", "ydb_commit_node", json!({"node": node})).await;
    assert!(ok, "{text}");
    assert_eq!(s.proposals().await[0]["user_said"], "");
}

#[tokio::test]
async fn facts_and_the_users_own_entries_need_no_quote() {
    let s = Server::start(true).await;
    let mut node = rule("서버는 두 대다");
    node.as_object_mut().unwrap().retain(|k, _| k != "user_said" && k != "agent_added");
    assert_eq!(s.post("/v1/commit", "user", json!({"upsert_nodes": [node]})).await.0, 200);
    node["node_type"] = json!("fact");
    let (ok, text) = s.tool("agent", "ydb_commit_node", json!({"node": node})).await;
    assert!(ok, "{text}");
}

/// 에이전트가 HTTP로 직접 사용자라고 밝히는 경우.
#[tokio::test]
async fn an_agent_that_calls_itself_the_user_cannot_change_anything_without_the_pin() {
    let mut s = Server::start(true).await;
    s.post("/v1/commit", "user", json!({"upsert_nodes": [rule("original")]})).await;
    s.tool("agent", "ydb_commit_node", json!({"node": rule("from agent")})).await;
    let id = s.proposals().await[0]["id"].clone();

    for forged in ["", "guess"] {
        s.token = forged.to_string();
        let calls = [
            s.post("/v1/proposals/approve", "user", json!({"id": id})).await,
            s.post("/v1/proposals/reject", "user", json!({"id": id})).await,
            s.post("/v1/commit", "user", json!({"upsert_nodes": [rule("spoofed")]})).await,
            s.send("PUT", "/v1/nodes/rule-x", "user", json!({"content": "spoofed"})).await,
            s.post("/v1/nodes/rule-x/archive", "user", json!({})).await,
            s.post("/v1/nodes/rule-x/restore", "user", json!({})).await,
        ];
        for (code, v) in calls {
            assert_eq!((code, &v["code"]), (403, &json!("pin_required")), "{v}");
        }
    }
    assert_eq!(s.active("rule-x").await.unwrap()["content"], "original");
    assert_eq!(s.proposals().await.len(), 1);

    let (code, v) = s.post("/v1/pin/unlock", "user", json!({"pin": "2468"})).await;
    assert_eq!(code, 200, "{v}");
    s.token = v["token"].as_str().unwrap().to_string();
    assert_eq!(s.post("/v1/proposals/approve", "user", json!({"id": id})).await.0, 200);
    assert_eq!(s.active("rule-x").await.unwrap()["content"], "from agent");
}

#[tokio::test]
async fn before_a_pin_is_set_nobody_counts_as_the_user() {
    let s = Server::start_without_pin(true).await;
    let (code, v) = s.post("/v1/commit", "user", json!({"upsert_nodes": [rule("x")]})).await;
    assert_eq!((code, &v["code"]), (403, &json!("pin_not_set")), "{v}");
    assert_eq!(s.send("GET", "/health", "user", json!(null)).await.1["pin_set"], false);
    assert_eq!(s.post("/v1/pin", "user", json!({"pin": "123"})).await.0, 400);
}

#[tokio::test]
async fn a_set_pin_cannot_be_replaced_and_wrong_tries_are_limited() {
    let s = Server::start(true).await;
    assert_eq!(s.post("/v1/pin", "user", json!({"pin": "9999"})).await.0, 409);
    let stored = std::fs::read_to_string(s.dir.join("t.ydb.pin")).unwrap();
    assert!(!stored.contains("2468"), "PIN은 해시로만 남는다");
    for _ in 0..5 {
        assert_eq!(s.post("/v1/pin/unlock", "user", json!({"pin": "0000"})).await.0, 403);
    }
    assert_eq!(s.post("/v1/pin/unlock", "user", json!({"pin": "2468"})).await.0, 429);
    let audit = std::fs::read_to_string(s.dir.join("t.ydb.audit.jsonl")).unwrap();
    assert!(audit.contains("wrong PIN") && !audit.contains("2468"), "{audit}");
}
