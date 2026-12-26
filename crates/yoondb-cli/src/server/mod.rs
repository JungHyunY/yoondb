//! `yoondb serve`: 단일 포트 REST + Streamable HTTP MCP + Studio UI 서버.

mod actor;
mod commit;
mod compile;
mod embedding;
mod lock;
mod mcp_http;
mod nodes;
mod pin;
mod proposals;
mod query;
mod security;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::middleware;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::get;
use axum::routing::post;
use axum::routing::put;
use serde_json::Value;
use serde_json::json;
use tokio::sync::RwLock;
use yoondb_core::AuditLogger;
use yoondb_core::YoonDb;
use yoondb_core::default_audit_log_path;
use yoondb_core::rfc3339_utc_now;

use crate::maintenance::daily_backup;
use crate::mcp::EmbedderSpec;

use self::commit::{handle_commit, handle_compact};
use self::compile::{handle_audit, handle_compile};
use self::mcp_http::{handle_mcp, handle_mcp_delete};
use self::nodes::{handle_archive_node, handle_nodes, handle_restore_node, handle_update_node};
use self::pin::{UserPin, handle_set_pin, handle_unlock};
use self::proposals::{handle_approve, handle_list_proposals, handle_reject};
use self::query::{handle_query, handle_stats};
use self::security::{bearer_auth_middleware};

pub use self::actor::{MISSING_ACTOR_ID_MSG};
pub use self::embedding::{EmbedState, spawn_auto_embed};
pub use self::lock::{ServeLock, check_not_served};
pub use self::security::{is_loopback_host, validate_bind_security};

pub const STUDIO_HTML: &str = include_str!("../../assets/studio.html");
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
    /// 사람이 아닌 작성자의 쓰기를 승인 전까지 제안으로 보관한다.
    pub require_approval: bool,
    pub embedder: Option<EmbedderSpec>,
    /// 하루 한 번 만드는 백업을 며칠치 남길지. 0이면 만들지 않는다.
    pub backup_days: usize,
}

const BACKUP_CHECK: Duration = Duration::from_secs(3600);
pub const MAX_MCP_SESSIONS: usize = 512;
#[derive(Debug, Clone)]
pub struct McpSessionEntry {
    pub client_info: String,
    pub last_used: Instant,
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<RwLock<YoonDb>>,
    pub db_path: PathBuf,
    pub audit: AuditLogger,
    pub api_key: Option<String>,
    pub allow_anonymous_writes: bool,
    pub no_ui: bool,
    /// 사람이 아닌 작성자의 쓰기를 승인 전까지 제안으로 보관한다.
    pub require_approval: bool,
    pub pin: Arc<UserPin>,
    pub embedder: Option<EmbedderSpec>,
    pub embed: Arc<EmbedState>,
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
            require_approval: cfg.require_approval,
            pin: Arc::new(UserPin::load(&cfg.db_path)?),
            embedder: cfg.embedder.clone(),
            embed: Arc::new(EmbedState::default()),
            mcp_sessions: Arc::new(RwLock::new(HashMap::new())),
        };
        Ok((state, lock))
    }
}

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/v1/commit", post(handle_commit))
        .route("/v1/compile", post(handle_compile))
        .route("/v1/query", post(handle_query))
        .route("/v1/stats", get(handle_stats))
        .route("/v1/compact", post(handle_compact))
        .route("/v1/nodes", get(handle_nodes))
        .route("/v1/nodes/{id}", put(handle_update_node))
        .route("/v1/nodes/{id}/archive", post(handle_archive_node))
        .route("/v1/nodes/{id}/restore", post(handle_restore_node))
        .route("/v1/proposals", get(handle_list_proposals))
        .route("/v1/proposals/approve", post(handle_approve))
        .route("/v1/proposals/reject", post(handle_reject))
        .route("/v1/pin", post(handle_set_pin))
        .route("/v1/pin/unlock", post(handle_unlock))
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
    spawn_auto_embed(state.clone());
    spawn_daily_backup(state.clone(), cfg.backup_days);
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

/// 켤 때 한 번, 그 뒤로 한 시간마다 그날 백업이 있는지 확인한다.
fn spawn_daily_backup(state: AppState, keep: usize) {
    if keep == 0 {
        return;
    }
    tokio::spawn(async move {
        loop {
            let today = &rfc3339_utc_now()[..10];
            let made = daily_backup(&mut *state.db.write().await, &state.db_path, today, keep);
            if let Err(e) = made {
                eprintln!("{e}");
            }
            tokio::time::sleep(BACKUP_CHECK).await;
        }
    });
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
        "require_approval": state.require_approval,
        "pin_set": state.pin.is_set(),
        "embed_model": state.embedder.as_ref().map(EmbedderSpec::model),
    }))
}
