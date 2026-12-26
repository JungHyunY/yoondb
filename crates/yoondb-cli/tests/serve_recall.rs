//! recall 도구와 자동 임베딩. 가짜 Ollama 서버로 켜짐/꺼짐/일부 실패를 재현한다.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use yoondb_cli::mcp::EmbedderSpec;
use yoondb_cli::server::{build_router, spawn_auto_embed, AppState, ServeConfig, ServeLock};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// "animal" 계열과 "money" 계열을 서로 다른 축에 놓는다. "poison"이 든 글은 항상 실패한다.
async fn fake_embed(State(up): State<Arc<AtomicBool>>, Json(req): Json<Value>) -> (StatusCode, Json<Value>) {
    let inputs: Vec<String> = serde_json::from_value(req["input"].clone()).unwrap();
    if !up.load(Ordering::SeqCst) || inputs.iter().any(|t| t.contains("poison")) {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "down"})));
    }
    let vectors: Vec<[f32; 2]> = inputs
        .iter()
        .map(|t| if ["dog", "puppy"].iter().any(|w| t.contains(w)) { [1.0, 0.1] } else { [0.1, 1.0] })
        .collect();
    (StatusCode::OK, Json(json!({"embeddings": vectors})))
}

struct Server {
    base: String,
    dir: PathBuf,
    lock: Option<ServeLock>,
    state: AppState,
    up: Arc<AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Server {
    async fn start(up: bool) -> Self {
        let up = Arc::new(AtomicBool::new(up));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ollama = format!("http://{}", l.local_addr().unwrap());
        let fake = Router::new().route("/api/embed", post(fake_embed)).with_state(up.clone());
        let mut tasks = vec![tokio::spawn(async move {
            let _ = axum::serve(l, fake).await;
        })];
        let dir = std::env::temp_dir().join(format!(
            "yoondb_recall_srv_{}_{}",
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
            no_audit_log: true,
            allow_anonymous_writes: true,
            no_ui: true,
            require_approval: false,
            embedder: Some(EmbedderSpec::Ollama { base_url: ollama, model: "m".into() }),
            backup_days: 0,
        })
        .unwrap();
        tasks.extend(spawn_auto_embed(state.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = build_router(state.clone());
        tasks.push(tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        }));
        Self { base, dir, lock: Some(lock), state, up, tasks }
    }

    async fn tool(&self, name: &str, args: Value) -> (bool, String) {
        let url = format!("{}/mcp", self.base);
        let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
        let v: Value = tokio::task::spawn_blocking(move || ureq::post(&url).send_json(body).unwrap().into_json().unwrap())
            .await
            .unwrap();
        let r = &v["result"];
        (r["isError"] == false, r["content"][0]["text"].as_str().unwrap_or(&v.to_string()).to_string())
    }

    async fn save(&self, id: &str, project: &str, content: &str) {
        let node = json!({"id": id, "node_type": "fact", "project": project, "title": id, "content": content});
        assert!(self.tool("ydb_commit_node", json!({"node": node})).await.0);
    }

    async fn wait_until_pending_is(&self, n: usize) {
        let start = Instant::now();
        loop {
            let left = self.state.db.read().await.pending_embeddings("main", "m", 100).unwrap().len();
            if left == n {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "still pending: {left}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
        self.lock.take();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn position(text: &str, id: &str) -> usize {
    text.find(&format!("[{id}]")).unwrap_or_else(|| panic!("{id} missing: {text}"))
}

#[tokio::test]
async fn saved_entries_are_embedded_and_found_by_meaning() {
    let s = Server::start(true).await;
    s.save("fact-pet", "*", "the dog sleeps").await;
    s.save("fact-pay", "*", "invoice rules for what we owe").await;
    s.wait_until_pending_is(0).await;
    // "puppy"는 어느 항목에도 없고, 나머지 단어는 돈 항목과만 겹친다.
    let (ok, text) = s.tool("recall", json!({"query": "rules for what puppy"})).await;
    assert!(ok, "{text}");
    assert!(position(&text, "fact-pet") < position(&text, "fact-pay"), "{text}");
}

#[tokio::test]
async fn recall_covers_shared_and_current_project_entries_only() {
    let s = Server::start(true).await;
    s.save("fact-shared", "*", "dog one").await;
    s.save("fact-app", "app", "dog two").await;
    s.save("fact-other", "other", "dog three").await;
    let (_, text) = s.tool("recall", json!({"query": "dog", "project": "app"})).await;
    position(&text, "fact-shared");
    position(&text, "fact-app");
    assert!(!text.contains("fact-other"), "{text}");
}

#[tokio::test]
async fn recall_explains_bad_input() {
    let s = Server::start(true).await;
    s.save("fact-shared", "*", "dog one").await;
    let (ok, text) = s.tool("recall", json!({"project": "app"})).await;
    assert!(!ok && text.contains("query is required"), "{text}");
    let (ok, text) = s.tool("recall", json!({"query": "dog", "project": "typo"})).await;
    assert!(ok && text.contains("\"typo\" has no entries"), "{text}");
    position(&text, "fact-shared");
}

#[tokio::test]
async fn word_search_still_works_while_the_embedding_server_is_down() {
    let s = Server::start(false).await;
    s.save("fact-pet", "*", "the dog sleeps").await;
    s.save("fact-pay", "*", "invoice").await;
    let (ok, text) = s.tool("recall", json!({"query": "dog"})).await;
    assert!(ok, "{text}");
    position(&text, "fact-pet");
    let (ok, hits) = s.tool("ydb_query_hybrid", json!({"semantic_text": "dog"})).await;
    assert!(ok && hits.contains("fact-pet") && !hits.contains("fact-pay"), "{hits}");
}

#[tokio::test]
async fn one_failing_entry_does_not_block_the_others() {
    let s = Server::start(true).await;
    s.up.store(true, Ordering::SeqCst);
    let nodes: Vec<Value> = ["a-poison", "b-dog", "c-money"]
        .iter()
        .map(|id| json!({"id": id, "node_type": "fact", "title": id, "content": id, "project": "*"}))
        .collect();
    s.tool("ydb_commit", json!({"upsert_nodes": nodes})).await;
    s.wait_until_pending_is(1).await;
}
