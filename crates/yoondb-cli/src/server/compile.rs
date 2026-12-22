use std::collections::HashMap;
use std::time::Instant;

use axum::Json;
use axum::extract::Query;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use yoondb_core::ActorContext;
use yoondb_core::ActorType;
use yoondb_core::AuditRecord;
use yoondb_core::CompileRequest;
use yoondb_core::rfc3339_utc_now;

use crate::mcp::McpConfig;

use super::actor::{resolve_actor_context};
use super::{AppState};

#[derive(Deserialize)]
pub(super) struct HttpCompileRequest {
    #[serde(flatten)]
    pub(super) req: CompileRequest,
    #[serde(default)]
    pub(super) semantic_text: Option<String>,
    #[serde(default)]
    pub(super) actor_id: Option<String>,
    #[serde(default)]
    pub(super) actor_type: Option<ActorType>,
    #[serde(default)]
    pub(super) session_id: Option<String>,
}

pub(super) async fn execute_compile(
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

pub(super) async fn handle_compile(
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

pub(super) async fn handle_audit(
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
