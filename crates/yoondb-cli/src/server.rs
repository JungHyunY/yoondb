use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::RwLock;
use yoondb_core::{
    default_audit_log_path, default_lock_path, effective_node_status, is_node_archived,
    preserve_creation_metadata, render_diff_capsule, render_snapshot_capsule, rfc3339_utc_now,
    stamp_archive_metadata, stamp_restore_metadata, ActorContext, ActorType, AuditLogger,
    AuditRecord, CompileRequest, Edge, EmbedStatus, Node, NodeStatus, NodeType, QueryIr,
    TxMutation, YoonDb, NODE_STATUS_ACTIVE, NODE_STATUS_ARCHIVED,
};

use crate::mcp::{tool_definitions, EmbedderSpec, McpConfig};

pub const MISSING_ACTOR_ID_MSG: &str =
    "actor_id is required for write operations (pass body.actor_id, X-YoonDB-Actor-Id header, or MCP clientInfo)";

pub struct ServeLock {
    file: File,
    path: PathBuf,
}

impl ServeLock {
    pub fn acquire(db_path: &Path) -> Result<Self, String> {
        let lock_path = default_lock_path(db_path);
        if let Some(parent) = lock_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create lock directory: {e}"))?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("failed to open lock file {}: {e}", lock_path.display()))?;
        fs2::FileExt::try_lock_exclusive(&file).map_err(|_| {
            format!(
                "database lock already held at {} (another `yoondb serve` instance is running)",
                lock_path.display()
            )
        })?;
        Ok(Self {
            file,
            path: lock_path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ServeLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

/// Non-blocking check for direct CLI access: errors with `--endpoint` guidance if `yoondb serve` owns the DB.
pub fn check_not_served(db_path: &Path) -> Result<(), String> {
    let lock_path = default_lock_path(db_path);
    if !lock_path.exists() {
        return Ok(());
    }
    let file = match OpenOptions::new().read(true).write(true).open(&lock_path) {
        Ok(f) => f,
        Err(_) => return Ok(()),
    };
    match fs2::FileExt::try_lock_exclusive(&file) {
        Ok(()) => {
            let _ = fs2::FileExt::unlock(&file);
            Ok(())
        }
        Err(_) => Err(
            "Database is currently served by `yoondb serve`; pass `--endpoint http://127.0.0.1:4100` to connect"
                .to_string(),
        ),
    }
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim();
    if h.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    false
}

pub fn validate_bind_security(host: &str, api_key: Option<&str>) -> Result<(), String> {
    if !is_loopback_host(host) && api_key.map(str::trim).unwrap_or("").is_empty() {
        return Err(format!(
            "refusing to bind non-loopback host '{host}' without --api-key (or YOONDB_API_KEY)"
        ));
    }
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub const STUDIO_HTML: &str = include_str!("../assets/studio.html");
pub const STUDIO_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:";

#[derive(Debug, Clone)]
pub struct ServeConfig {
    pub db_path: PathBuf,
    pub host: String,
    pub port: u16,
    pub api_key: Option<String>,
    pub audit_log_path: Option<PathBuf>,
    pub no_audit_log: bool,
    pub allow_anonymous_writes: bool,
    pub no_ui: bool,
    pub embedder: Option<EmbedderSpec>,
}

pub const MAX_MCP_SESSIONS: usize = 512;
const MCP_SESSION_HEADER: &str = "mcp-session-id";
static MCP_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct McpSessionEntry {
    pub client_info: String,
    pub last_used: Instant,
}

fn generate_mcp_session_id() -> String {
    let seq = MCP_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let mixed = nanos ^ (pid.rotate_left(17)) ^ (seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    format!("{mixed:016x}{seq:08x}")
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<RwLock<YoonDb>>,
    pub db_path: PathBuf,
    pub audit: AuditLogger,
    pub api_key: Option<String>,
    pub allow_anonymous_writes: bool,
    pub no_ui: bool,
    pub embedder: Option<EmbedderSpec>,
    pub mcp_sessions: Arc<RwLock<HashMap<String, McpSessionEntry>>>,
}

impl AppState {
    pub fn open(cfg: &ServeConfig) -> Result<(Self, ServeLock), String> {
        validate_bind_security(&cfg.host, cfg.api_key.as_deref())?;
        let lock = ServeLock::acquire(&cfg.db_path)?;
        let db = YoonDb::open(&cfg.db_path).map_err(|e| format!("failed to open db: {e}"))?;
        let audit = if cfg.no_audit_log {
            AuditLogger::disabled()
        } else {
            let p = cfg
                .audit_log_path
                .clone()
                .unwrap_or_else(|| default_audit_log_path(&cfg.db_path));
            AuditLogger::open(&p)
                .map_err(|e| format!("failed to open audit log {}: {e}", p.display()))?
        };
        let state = Self {
            db: Arc::new(RwLock::new(db)),
            db_path: cfg.db_path.clone(),
            audit,
            api_key: cfg.api_key.clone().filter(|s| !s.trim().is_empty()),
            allow_anonymous_writes: cfg.allow_anonymous_writes,
            no_ui: cfg.no_ui,
            embedder: cfg.embedder.clone(),
            mcp_sessions: Arc::new(RwLock::new(HashMap::new())),
        };
        Ok((state, lock))
    }
}

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/v1/commit", post(handle_commit))
        .route("/v1/compile", post(handle_compile))
        .route("/v1/nodes", get(handle_nodes))
        .route("/v1/nodes/{id}", put(handle_update_node))
        .route("/v1/nodes/{id}/archive", post(handle_archive_node))
        .route("/v1/nodes/{id}/restore", post(handle_restore_node))
        .route("/v1/audit", get(handle_audit))
        .route("/mcp", post(handle_mcp).delete(handle_mcp_delete))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            bearer_auth_middleware,
        ));

    let mut router = Router::new()
        .route("/health", get(handle_health))
        .merge(protected);

    if !state.no_ui {
        router = router
            .route("/", get(handle_studio_ui))
            .route("/index.html", get(handle_studio_ui));
    }

    router.with_state(state)
}

pub async fn run_server(cfg: ServeConfig) -> Result<(), String> {
    let (state, _lock) = AppState::open(&cfg)?;
    let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port)
        .parse()
        .map_err(|e| format!("invalid bind address {}:{}: {e}", cfg.host, cfg.port))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("failed to bind {addr}: {e}"))?;
    let app = build_router(state);
    eprintln!(
        "yoondb serve listening on http://{addr} (db={}, require_actor_id={})",
        cfg.db_path.display(),
        !cfg.allow_anonymous_writes
    );
    if !cfg.no_ui {
        eprintln!("Web UI: http://{addr}/");
    }
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| format!("server error: {e}"))?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

async fn bearer_auth_middleware(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if let Some(expected_key) = &state.api_key {
        let provided = req
            .headers()
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")));
        match provided {
            Some(token) if constant_time_eq(token.trim().as_bytes(), expected_key.as_bytes()) => {}
            _ => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "unauthorized: invalid or missing Bearer token" })),
                )
                    .into_response();
            }
        }
    }
    next.run(req).await
}

async fn handle_studio_ui() -> Response {
    (
        StatusCode::OK,
        [
            (
                axum::http::header::CONTENT_TYPE,
                "text/html; charset=utf-8",
            ),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (axum::http::header::X_FRAME_OPTIONS, "DENY"),
            (axum::http::header::REFERRER_POLICY, "no-referrer"),
            (axum::http::header::CONTENT_SECURITY_POLICY, STUDIO_CSP),
        ],
        STUDIO_HTML,
    )
        .into_response()
}

async fn handle_health(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "db": state.db_path.display().to_string(),
        "require_actor_id": !state.allow_anonymous_writes,
        "auth_required": state.api_key.is_some(),
        "ui_enabled": !state.no_ui,
    }))
}

fn node_to_api_json(node: &Node) -> Value {
    let kind_str = serde_json::to_value(node.node_type)
        .ok()
        .and_then(|v| v.as_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "note".to_string());
    let status_str = effective_node_status(node);
    let priority = node
        .metadata
        .get("priority")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let compact_text = node
        .metadata
        .get("compact_text")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let actor_id = node
        .metadata
        .get("actor_id")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let actor_type = node
        .metadata
        .get("actor_type")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let committed_at = node
        .metadata
        .get("committed_at")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let created_by = node
        .metadata
        .get("created_by")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let created_at = node
        .metadata
        .get("created_at")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let archived_at = node
        .metadata
        .get("archived_at")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);
    let archived_by = node
        .metadata
        .get("archived_by")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);

    json!({
        "id": node.id,
        "kind": kind_str,
        "status": status_str,
        "title": node.title,
        "content": node.content,
        "tags": node.tags,
        "priority": priority,
        "compact_text": compact_text,
        "actor_id": actor_id,
        "actor_type": actor_type,
        "committed_at": committed_at,
        "created_by": created_by,
        "created_at": created_at,
        "archived_at": archived_at,
        "archived_by": archived_by,
    })
}

async fn handle_nodes(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let branch = params
        .get("branch")
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("main");
    let status_filter = params
        .get("status")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| NODE_STATUS_ACTIVE.to_string());
    if !matches!(
        status_filter.as_str(),
        NODE_STATUS_ACTIVE | NODE_STATUS_ARCHIVED | "all"
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("invalid status filter '{status_filter}': expected active, archived, or all") })),
        )
            .into_response();
    }
    let kind_filter = params
        .get("kind")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let q_filter = params
        .get("q")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100)
        .min(500);

    let snap_res = {
        let db = state.db.read().await;
        if branch == "main" && db.branches().is_empty() {
            Ok(None)
        } else {
            db.snapshot_branch(branch).map(Some)
        }
    };

    let snap_opt = match snap_res {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let Some(snap) = snap_opt else {
        return (StatusCode::OK, Json(json!([]))).into_response();
    };

    let mut items: Vec<(i64, u64, String, Value)> = Vec::new();
    for node in snap.nodes.into_values() {
        let eff_status = effective_node_status(&node);
        if status_filter != "all" && eff_status != status_filter.as_str() {
            continue;
        }
        let kind_str = serde_json::to_value(node.node_type)
            .ok()
            .and_then(|v| v.as_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "note".to_string());
        if let Some(ref kf) = kind_filter {
            if kind_str.to_ascii_lowercase() != *kf {
                continue;
            }
        }
        let compact_text = node
            .metadata
            .get("compact_text")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        if let Some(ref qf) = q_filter {
            let hay_title = node.title.to_ascii_lowercase();
            let hay_content = node.content.to_ascii_lowercase();
            let hay_summary = compact_text
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let hay_tags = node.tags.join(" ").to_ascii_lowercase();
            if !hay_title.contains(qf)
                && !hay_content.contains(qf)
                && !hay_summary.contains(qf)
                && !hay_tags.contains(qf)
            {
                continue;
            }
        }
        let priority = node
            .metadata
            .get("priority")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let val = node_to_api_json(&node);
        items.push((priority, node.updated_at_ms, node.id, val));
    }

    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)));
    let out: Vec<Value> = items.into_iter().take(limit).map(|(_, _, _, v)| v).collect();
    (StatusCode::OK, Json(out)).into_response()
}

#[derive(Deserialize)]
struct UpdateNodeRequest {
    #[serde(default = "default_branch")]
    branch: String,
    #[serde(default)]
    kind: Option<NodeType>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    priority: Option<i64>,
    #[serde(default)]
    compact_text: Option<String>,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    actor_type: Option<ActorType>,
    #[serde(default)]
    session_id: Option<String>,
}

async fn handle_update_node(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Json(parsed): Json<UpdateNodeRequest>,
) -> Response {
    let started = Instant::now();
    let actor = match resolve_actor_context(
        parsed.actor_id.as_deref(),
        parsed.actor_type,
        parsed.session_id.as_deref(),
        &headers,
        None,
        "http",
        true,
        state.allow_anonymous_writes,
    ) {
        Ok(a) => a,
        Err(err_msg) => {
            let _ = state.audit.log(&AuditRecord {
                ts: rfc3339_utc_now(),
                op: "update".to_string(),
                transport: "http".to_string(),
                actor_id: "<missing>".to_string(),
                actor_type: ActorType::Unknown,
                session_id: header_str(&headers, "x-yoondb-session-id").map(ToOwned::to_owned),
                node_ids: vec![id],
                node_count: 1,
                prefix_hash: None,
                status: "error".to_string(),
                error: Some(err_msg.clone()),
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
            });
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err_msg }))).into_response();
        }
    };

    let ts_rfc3339 = rfc3339_utc_now();
    let updated_ms = now_ms();
    let result = {
        let mut db = state.db.write().await;
        let existing = match db.snapshot_branch(&parsed.branch) {
            Ok(snap) => snap.nodes.get(&id).cloned(),
            Err(_) => None,
        };
        let Some(prev_node) = existing else {
            let err_msg = format!("node not found: {id}");
            let _ = state.audit.log(&AuditRecord {
                ts: ts_rfc3339,
                op: "update".to_string(),
                transport: actor.transport.clone(),
                actor_id: actor.actor_id.clone(),
                actor_type: actor.actor_type,
                session_id: actor.session_id.clone(),
                node_ids: vec![id],
                node_count: 0,
                prefix_hash: None,
                status: "error".to_string(),
                error: Some(err_msg.clone()),
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
            });
            return (StatusCode::NOT_FOUND, Json(json!({ "error": err_msg }))).into_response();
        };

        let mut node = prev_node.clone();
        if let Some(k) = parsed.kind {
            node.node_type = k;
        }
        if let Some(t) = parsed.title {
            node.title = t;
        }
        if let Some(c) = parsed.content {
            node.content = c;
        }
        if let Some(tags) = parsed.tags {
            node.tags = tags;
        }
        if !node.metadata.is_object() {
            node.metadata = json!({});
        }
        if let Some(obj) = node.metadata.as_object_mut() {
            if let Some(p) = parsed.priority {
                obj.insert("priority".to_string(), json!(p));
            }
            if let Some(ct) = parsed.compact_text {
                if ct.trim().is_empty() {
                    obj.remove("compact_text");
                } else {
                    obj.insert("compact_text".to_string(), Value::String(ct.trim().to_string()));
                }
            }
        }
        preserve_creation_metadata(&prev_node.metadata, &mut node);
        actor.stamp_node_metadata(&mut node, &ts_rfc3339);
        node.updated_at_ms = updated_ms;
        node.embed_status = EmbedStatus::Pending;

        let commit_res = db.commit(
            &parsed.branch,
            format!("update node {id}"),
            vec![TxMutation::UpsertNode(node.clone())],
        );
        commit_res.map(|_| node)
    };

    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    match result {
        Ok(updated_node) => {
            let _ = state.audit.log(&AuditRecord {
                ts: ts_rfc3339,
                op: "update".to_string(),
                transport: actor.transport.clone(),
                actor_id: actor.actor_id.clone(),
                actor_type: actor.actor_type,
                session_id: actor.session_id.clone(),
                node_ids: vec![id],
                node_count: 1,
                prefix_hash: None,
                status: "ok".to_string(),
                error: None,
                latency_ms,
            });
            (StatusCode::OK, Json(node_to_api_json(&updated_node))).into_response()
        }
        Err(e) => {
            let err_msg = e.to_string();
            let _ = state.audit.log(&AuditRecord {
                ts: ts_rfc3339,
                op: "update".to_string(),
                transport: actor.transport.clone(),
                actor_id: actor.actor_id.clone(),
                actor_type: actor.actor_type,
                session_id: actor.session_id.clone(),
                node_ids: vec![id],
                node_count: 0,
                prefix_hash: None,
                status: "error".to_string(),
                error: Some(err_msg.clone()),
                latency_ms,
            });
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err_msg })),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize, Default)]
struct ArchiveRestoreRequest {
    #[serde(default = "default_branch")]
    branch: String,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    actor_type: Option<ActorType>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

async fn handle_archive_node(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Json(parsed): Json<ArchiveRestoreRequest>,
) -> Response {
    handle_status_transition(state, id, headers, parsed, true).await
}

async fn handle_restore_node(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Json(parsed): Json<ArchiveRestoreRequest>,
) -> Response {
    handle_status_transition(state, id, headers, parsed, false).await
}

async fn handle_status_transition(
    state: AppState,
    id: String,
    headers: HeaderMap,
    parsed: ArchiveRestoreRequest,
    to_archived: bool,
) -> Response {
    let started = Instant::now();
    let op_name = if to_archived { "archive" } else { "restore" };
    let target_status = if to_archived {
        NODE_STATUS_ARCHIVED
    } else {
        NODE_STATUS_ACTIVE
    };

    let actor = match resolve_actor_context(
        parsed.actor_id.as_deref(),
        parsed.actor_type,
        parsed.session_id.as_deref(),
        &headers,
        None,
        "http",
        true,
        state.allow_anonymous_writes,
    ) {
        Ok(a) => a,
        Err(err_msg) => {
            let _ = state.audit.log(&AuditRecord {
                ts: rfc3339_utc_now(),
                op: op_name.to_string(),
                transport: "http".to_string(),
                actor_id: "<missing>".to_string(),
                actor_type: ActorType::Unknown,
                session_id: header_str(&headers, "x-yoondb-session-id").map(ToOwned::to_owned),
                node_ids: vec![id],
                node_count: 1,
                prefix_hash: None,
                status: "error".to_string(),
                error: Some(err_msg.clone()),
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
            });
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err_msg }))).into_response();
        }
    };

    let ts_rfc3339 = rfc3339_utc_now();
    let updated_ms = now_ms();

    let transition_res = {
        let mut db = state.db.write().await;
        let existing = match db.snapshot_branch(&parsed.branch) {
            Ok(snap) => snap.nodes.get(&id).cloned(),
            Err(_) => None,
        };
        let Some(mut node) = existing else {
            let err_msg = format!("node not found: {id}");
            let _ = state.audit.log(&AuditRecord {
                ts: ts_rfc3339,
                op: op_name.to_string(),
                transport: actor.transport.clone(),
                actor_id: actor.actor_id.clone(),
                actor_type: actor.actor_type,
                session_id: actor.session_id.clone(),
                node_ids: vec![id],
                node_count: 0,
                prefix_hash: None,
                status: "error".to_string(),
                error: Some(err_msg.clone()),
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
            });
            return (StatusCode::NOT_FOUND, Json(json!({ "error": err_msg }))).into_response();
        };

        let already_archived = node.status == NodeStatus::Archived || is_node_archived(&node.metadata);
        if (to_archived && already_archived) || (!to_archived && !already_archived) {
            Ok(false)
        } else {
            if to_archived {
                stamp_archive_metadata(&mut node, &actor, &ts_rfc3339, parsed.reason.as_deref());
            } else {
                stamp_restore_metadata(&mut node, &actor, &ts_rfc3339);
            }
            node.updated_at_ms = updated_ms;
            db.commit(
                &parsed.branch,
                format!("{op_name} node {id}"),
                vec![TxMutation::UpsertNode(node)],
            )
            .map(|_| true)
        }
    };

    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    match transition_res {
        Ok(changed) => {
            if changed {
                let _ = state.audit.log(&AuditRecord {
                    ts: ts_rfc3339,
                    op: op_name.to_string(),
                    transport: actor.transport.clone(),
                    actor_id: actor.actor_id.clone(),
                    actor_type: actor.actor_type,
                    session_id: actor.session_id.clone(),
                    node_ids: vec![id.clone()],
                    node_count: 1,
                    prefix_hash: None,
                    status: "ok".to_string(),
                    error: None,
                    latency_ms,
                });
            }
            (
                StatusCode::OK,
                Json(json!({
                    "id": id,
                    "status": target_status,
                    "changed": changed,
                    "actor_id": actor.actor_id,
                })),
            )
                .into_response()
        }
        Err(e) => {
            let err_msg = e.to_string();
            let _ = state.audit.log(&AuditRecord {
                ts: ts_rfc3339,
                op: op_name.to_string(),
                transport: actor.transport.clone(),
                actor_id: actor.actor_id.clone(),
                actor_type: actor.actor_type,
                session_id: actor.session_id.clone(),
                node_ids: vec![id],
                node_count: 0,
                prefix_hash: None,
                status: "error".to_string(),
                error: Some(err_msg.clone()),
                latency_ms,
            });
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err_msg })),
            )
                .into_response()
        }
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn resolve_actor_context(
    body_actor_id: Option<&str>,
    body_actor_type: Option<ActorType>,
    body_session_id: Option<&str>,
    headers: &HeaderMap,
    mcp_client_info: Option<&str>,
    transport: &str,
    required: bool,
    allow_anonymous: bool,
) -> Result<ActorContext, String> {
    let hdr_actor_id = header_str(headers, "x-yoondb-actor-id");
    let hdr_actor_type = header_str(headers, "x-yoondb-actor-type")
        .and_then(|s| ActorType::from_str(s).ok());
    let hdr_session_id = header_str(headers, "x-yoondb-session-id");
    let env_actor_id = std::env::var("YOONDB_ACTOR_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let raw_id = body_actor_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(hdr_actor_id)
        .or(mcp_client_info.map(str::trim).filter(|s| !s.is_empty()))
        .or(env_actor_id.as_deref());

    let actor_type = body_actor_type
        .or(hdr_actor_type)
        .unwrap_or(ActorType::Unknown);
    let session_id = body_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(hdr_session_id)
        .map(ToOwned::to_owned);

    match raw_id {
        Some(id) => ActorContext::new(id, actor_type, session_id, transport),
        None if !required || allow_anonymous => {
            ActorContext::new("anonymous", actor_type, session_id, transport)
        }
        None => Err(MISSING_ACTOR_ID_MSG.to_string()),
    }
}

fn default_branch() -> String {
    "main".to_string()
}
fn default_node_type() -> NodeType {
    NodeType::Note
}
fn default_node_status() -> NodeStatus {
    NodeStatus::Active
}
fn default_project() -> String {
    "default".to_string()
}

#[derive(Deserialize)]
struct HttpCommitRequest {
    #[serde(default = "default_branch")]
    branch: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    actor_type: Option<ActorType>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    upsert_nodes: Vec<HttpNodeArg>,
    #[serde(default)]
    delete_nodes: Vec<String>,
    #[serde(default)]
    upsert_edges: Vec<Edge>,
    #[serde(default)]
    delete_edges: Vec<String>,
}

#[derive(Deserialize)]
struct HttpNodeArg {
    id: String,
    #[serde(default = "default_node_type")]
    node_type: NodeType,
    #[serde(default = "default_node_status")]
    status: NodeStatus,
    #[serde(default = "default_project")]
    project: String,
    title: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    metadata: Option<Value>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn execute_commit(
    state: &AppState,
    parsed: HttpCommitRequest,
    actor: ActorContext,
    started: Instant,
) -> Result<Value, String> {
    let ts_rfc3339 = rfc3339_utc_now();
    let updated_ms = now_ms();
    let mut node_ids = Vec::with_capacity(parsed.upsert_nodes.len());
    let mut mutations = Vec::new();

    for n in parsed.upsert_nodes {
        node_ids.push(n.id.clone());
        let mut node = Node {
            id: n.id,
            node_type: n.node_type,
            status: n.status,
            project: n.project,
            title: n.title,
            content: n.content,
            tags: n.tags,
            metadata: n.metadata.unwrap_or_else(|| json!({})),
            embed_status: EmbedStatus::Pending,
            updated_at_ms: updated_ms,
        };
        actor.stamp_node_metadata(&mut node, &ts_rfc3339);
        mutations.push(TxMutation::UpsertNode(node));
    }
    for id in parsed.delete_nodes {
        mutations.push(TxMutation::DeleteNode(id));
    }
    for e in parsed.upsert_edges {
        mutations.push(TxMutation::UpsertEdge(e));
    }
    for id in parsed.delete_edges {
        mutations.push(TxMutation::DeleteEdge(id));
    }

    let node_count = node_ids.len();
    let res = {
        let mut db = state.db.write().await;
        db.commit(&parsed.branch, parsed.message, mutations)
    };
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;

    match res {
        Ok(commit_id) => {
            let _ = state.audit.log(&AuditRecord {
                ts: ts_rfc3339,
                op: "commit".to_string(),
                transport: actor.transport.clone(),
                actor_id: actor.actor_id.clone(),
                actor_type: actor.actor_type,
                session_id: actor.session_id.clone(),
                node_ids: node_ids.clone(),
                node_count,
                prefix_hash: None,
                status: "ok".to_string(),
                error: None,
                latency_ms,
            });
            Ok(json!({
                "commit_id": commit_id,
                "branch": parsed.branch,
                "node_ids": node_ids,
                "actor_id": actor.actor_id,
                "actor_type": actor.actor_type.as_str(),
            }))
        }
        Err(e) => {
            let err_msg = e.to_string();
            let _ = state.audit.log(&AuditRecord {
                ts: ts_rfc3339,
                op: "commit".to_string(),
                transport: actor.transport.clone(),
                actor_id: actor.actor_id.clone(),
                actor_type: actor.actor_type,
                session_id: actor.session_id.clone(),
                node_ids,
                node_count,
                prefix_hash: None,
                status: "error".to_string(),
                error: Some(err_msg.clone()),
                latency_ms,
            });
            Err(err_msg)
        }
    }
}

async fn handle_commit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(parsed): Json<HttpCommitRequest>,
) -> Response {
    let started = Instant::now();
    let actor = match resolve_actor_context(
        parsed.actor_id.as_deref(),
        parsed.actor_type,
        parsed.session_id.as_deref(),
        &headers,
        None,
        "http",
        true,
        state.allow_anonymous_writes,
    ) {
        Ok(a) => a,
        Err(err_msg) => {
            let _ = state.audit.log(&AuditRecord {
                ts: rfc3339_utc_now(),
                op: "commit".to_string(),
                transport: "http".to_string(),
                actor_id: "<missing>".to_string(),
                actor_type: ActorType::Unknown,
                session_id: header_str(&headers, "x-yoondb-session-id").map(ToOwned::to_owned),
                node_ids: parsed.upsert_nodes.iter().map(|n| n.id.clone()).collect(),
                node_count: parsed.upsert_nodes.len(),
                prefix_hash: None,
                status: "error".to_string(),
                error: Some(err_msg.clone()),
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
            });
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err_msg }))).into_response();
        }
    };

    match execute_commit(&state, parsed, actor, started).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct HttpCompileRequest {
    #[serde(flatten)]
    req: CompileRequest,
    #[serde(default)]
    semantic_text: Option<String>,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    actor_type: Option<ActorType>,
    #[serde(default)]
    session_id: Option<String>,
}

async fn execute_compile(
    state: &AppState,
    mut parsed: HttpCompileRequest,
    actor: ActorContext,
    started: Instant,
) -> Result<Value, String> {
    let mut degraded_offline = false;
    if let Some(sem_text) = parsed.semantic_text.as_deref().filter(|s| !s.trim().is_empty()) {
        if parsed.req.query_vector.is_none() {
            if let Some(spec) = state.embedder.clone() {
                let db_path = state.db_path.clone();
                let text = sem_text.to_string();
                let embed_res = tokio::task::spawn_blocking(move || {
                    let cfg = McpConfig {
                        db_path,
                        embedder: Some(spec),
                    };
                    let provider = cfg.build_provider()?;
                    let model_id = provider.model_id().to_string();
                    let vecs = provider.embed_batch(&[text]).ok()?;
                    vecs.into_iter().next().map(|v| (model_id, v))
                })
                .await;
                match embed_res {
                    Ok(Some((model_id, vec))) => {
                        parsed.req.query_vector = Some(vec);
                        parsed.req.model_id = Some(model_id);
                    }
                    _ => degraded_offline = true,
                }
            } else {
                degraded_offline = true;
            }
        }
    }

    let res = {
        let db = state.db.read().await;
        db.compile_context(&parsed.req)
    };
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    let ts = rfc3339_utc_now();

    match res {
        Ok(mut compiled) => {
            if degraded_offline {
                compiled.degraded_offline = true;
            }
            let _ = state.audit.log(&AuditRecord {
                ts,
                op: "compile".to_string(),
                transport: actor.transport.clone(),
                actor_id: actor.actor_id.clone(),
                actor_type: actor.actor_type,
                session_id: actor.session_id.clone(),
                node_ids: compiled.included_ids.clone(),
                node_count: compiled.included_ids.len(),
                prefix_hash: Some(compiled.stats.prefix_hash.clone()),
                status: "ok".to_string(),
                error: None,
                latency_ms,
            });
            serde_json::to_value(compiled).map_err(|e| e.to_string())
        }
        Err(e) => {
            let err_msg = e.to_string();
            let _ = state.audit.log(&AuditRecord {
                ts,
                op: "compile".to_string(),
                transport: actor.transport.clone(),
                actor_id: actor.actor_id.clone(),
                actor_type: actor.actor_type,
                session_id: actor.session_id.clone(),
                node_ids: Vec::new(),
                node_count: 0,
                prefix_hash: None,
                status: "error".to_string(),
                error: Some(err_msg.clone()),
                latency_ms,
            });
            Err(err_msg)
        }
    }
}

async fn handle_compile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(parsed): Json<HttpCompileRequest>,
) -> Response {
    let started = Instant::now();
    let actor = resolve_actor_context(
        parsed.actor_id.as_deref(),
        parsed.actor_type,
        parsed.session_id.as_deref(),
        &headers,
        None,
        "http",
        false,
        true,
    )
    .unwrap_or_else(|_| ActorContext {
        actor_id: "anonymous".to_string(),
        actor_type: ActorType::Unknown,
        session_id: None,
        transport: "http".to_string(),
    });

    match execute_compile(&state, parsed, actor, started).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
    }
}

async fn handle_audit(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50)
        .min(1000);
    let actor_id = params.get("actor_id").map(String::as_str);
    let op = params.get("op").map(String::as_str);

    match state.audit.read_recent(limit, actor_id, op) {
        Ok(records) => (StatusCode::OK, Json(records)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_mcp_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Some(sid) = header_str(&headers, MCP_SESSION_HEADER) {
        let mut guard = state.mcp_sessions.write().await;
        guard.remove(sid);
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn handle_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> Response {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req
        .get("method")
        .and_then(|m| m.as_str())
        .unwrap_or_default();
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    let mut issued_session_id: Option<String> = None;

    let resp = match method {
        "initialize" => {
            let sid = generate_mcp_session_id();
            if let Some(ci) = params.get("clientInfo").and_then(|v| v.as_object()) {
                let name = ci
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let ver = ci
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if !name.is_empty() {
                    let info = if ver.is_empty() {
                        name.to_string()
                    } else {
                        format!("{name}/{ver}")
                    };
                    let mut guard = state.mcp_sessions.write().await;
                    if guard.len() >= MAX_MCP_SESSIONS {
                        if let Some(oldest_key) = guard
                            .iter()
                            .min_by_key(|(_, entry)| entry.last_used)
                            .map(|(k, _)| k.clone())
                        {
                            guard.remove(&oldest_key);
                        }
                    }
                    guard.insert(
                        sid.clone(),
                        McpSessionEntry {
                            client_info: info,
                            last_used: Instant::now(),
                        },
                    );
                }
            }
            issued_session_id = Some(sid);
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "yoondb", "version": env!("CARGO_PKG_VERSION") }
                }
            })
        }
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        }),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let stored_client = if let Some(sid) = header_str(&headers, MCP_SESSION_HEADER) {
                let mut guard = state.mcp_sessions.write().await;
                guard.get_mut(sid).map(|entry| {
                    entry.last_used = Instant::now();
                    entry.client_info.clone()
                })
            } else {
                None
            };
            match dispatch_mcp_http(&state, name, args, &headers, stored_client.as_deref()).await {
                Ok(text) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }
                }),
                Err((Some(code), err_msg)) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": code, "message": err_msg }
                }),
                Err((None, err_msg)) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": err_msg }],
                        "isError": true
                    }
                }),
            }
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not found: {other}") }
        }),
    };

    if let Some(sid) = issued_session_id {
        if let Ok(hdr_val) = axum::http::HeaderValue::from_str(&sid) {
            return (
                StatusCode::OK,
                [(
                    axum::http::header::HeaderName::from_static(MCP_SESSION_HEADER),
                    hdr_val,
                )],
                Json(resp),
            )
                .into_response();
        }
    }
    (StatusCode::OK, Json(resp)).into_response()
}

async fn dispatch_mcp_http(
    state: &AppState,
    name: &str,
    args: Value,
    headers: &HeaderMap,
    mcp_client_info: Option<&str>,
) -> Result<String, (Option<i64>, String)> {
    let started = Instant::now();
    match name {
        "ydb_commit" | "ydb_commit_node" => {
            let normalized = if name == "ydb_commit_node" {
                let branch = args
                    .get("branch")
                    .cloned()
                    .unwrap_or_else(|| json!("main"));
                let message = args
                    .get("message")
                    .cloned()
                    .unwrap_or_else(|| json!(""));
                let actor_id = args.get("actor_id").cloned();
                let actor_type = args.get("actor_type").cloned();
                let session_id = args.get("session_id").cloned();
                let node_obj = args
                    .get("node")
                    .cloned()
                    .unwrap_or_else(|| args.clone());
                let mut payload = json!({
                    "branch": branch,
                    "message": message,
                    "upsert_nodes": [node_obj],
                });
                if let Some(m) = payload.as_object_mut() {
                    if let Some(v) = actor_id {
                        m.insert("actor_id".to_string(), v);
                    }
                    if let Some(v) = actor_type {
                        m.insert("actor_type".to_string(), v);
                    }
                    if let Some(v) = session_id {
                        m.insert("session_id".to_string(), v);
                    }
                }
                payload
            } else {
                args
            };

            let parsed: HttpCommitRequest = serde_json::from_value(normalized)
                .map_err(|e| (Some(-32602), format!("invalid arguments: {e}")))?;

            let actor = match resolve_actor_context(
                parsed.actor_id.as_deref(),
                parsed.actor_type,
                parsed.session_id.as_deref(),
                headers,
                mcp_client_info,
                "mcp-http",
                true,
                state.allow_anonymous_writes,
            ) {
                Ok(a) => a,
                Err(err_msg) => {
                    let _ = state.audit.log(&AuditRecord {
                        ts: rfc3339_utc_now(),
                        op: "commit".to_string(),
                        transport: "mcp-http".to_string(),
                        actor_id: "<missing>".to_string(),
                        actor_type: ActorType::Unknown,
                        session_id: header_str(headers, "x-yoondb-session-id")
                            .map(ToOwned::to_owned),
                        node_ids: parsed.upsert_nodes.iter().map(|n| n.id.clone()).collect(),
                        node_count: parsed.upsert_nodes.len(),
                        prefix_hash: None,
                        status: "error".to_string(),
                        error: Some(err_msg.clone()),
                        latency_ms: started.elapsed().as_secs_f64() * 1000.0,
                    });
                    return Err((Some(-32602), err_msg));
                }
            };

            let val = execute_commit(state, parsed, actor, started)
                .await
                .map_err(|e| (None, e))?;
            Ok(val.to_string())
        }
        "ydb_compile_context" => {
            let parsed: HttpCompileRequest = serde_json::from_value(args)
                .map_err(|e| (Some(-32602), format!("invalid arguments: {e}")))?;
            let actor = resolve_actor_context(
                parsed.actor_id.as_deref(),
                parsed.actor_type,
                parsed.session_id.as_deref(),
                headers,
                mcp_client_info,
                "mcp-http",
                false,
                true,
            )
            .unwrap_or_else(|_| ActorContext {
                actor_id: "anonymous".to_string(),
                actor_type: ActorType::Unknown,
                session_id: None,
                transport: "mcp-http".to_string(),
            });
            let val = execute_compile(state, parsed, actor, started)
                .await
                .map_err(|e| (None, e))?;
            serde_json::to_string_pretty(&val).map_err(|e| (None, e.to_string()))
        }
        "ydb_query_hybrid" => {
            let ir: QueryIr = serde_json::from_value(args)
                .map_err(|e| (Some(-32602), format!("invalid arguments: {e}")))?;
            let db = state.db.read().await;
            let hits = db.query(&ir).map_err(|e| (None, e.to_string()))?;
            serde_json::to_string_pretty(&hits).map_err(|e| (None, e.to_string()))
        }
        "ydb_branch" => {
            let new_branch = args
                .get("new_branch")
                .and_then(|v| v.as_str())
                .ok_or_else(|| (Some(-32602), "new_branch is required".to_string()))?;
            let from_commit = args
                .get("from_commit")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| (Some(-32602), "from_commit is required".to_string()))?;
            let mut db = state.db.write().await;
            let commit_id = db
                .create_branch(new_branch, from_commit)
                .map_err(|e| (None, e.to_string()))?;
            Ok(json!({ "branch": new_branch, "commit_id": commit_id }).to_string())
        }
        "ydb_diff_capsule" => {
            let db = state.db.read().await;
            let from_c = args.get("from_commit").and_then(|v| v.as_u64());
            let to_c = args.get("to_commit").and_then(|v| v.as_u64());
            match (from_c, to_c) {
                (Some(f), Some(t)) => {
                    let diff = db.diff(f, t).map_err(|e| (None, e.to_string()))?;
                    Ok(render_diff_capsule(&diff))
                }
                _ => {
                    let branch = args
                        .get("branch")
                        .and_then(|v| v.as_str())
                        .unwrap_or("main");
                    let snap = db
                        .snapshot_branch(branch)
                        .map_err(|e| (None, e.to_string()))?;
                    Ok(render_snapshot_capsule(branch, &snap))
                }
            }
        }
        other => Err((Some(-32601), format!("unknown tool: {other}"))),
    }
}
