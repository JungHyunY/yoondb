use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use axum::Json;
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
use yoondb_core::Edge;
use yoondb_core::EmbedStatus;
use yoondb_core::Node;
use yoondb_core::NodeStatus;
use yoondb_core::NodeType;
use yoondb_core::TxMutation;
use yoondb_core::rfc3339_utc_now;

use crate::maintenance::run_compact;

use super::actor::{header_str, resolve_actor_context};
use super::proposals::{needs_approval, to_proposals};
use super::{AppState};

pub(super) fn default_branch() -> String {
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
pub(super) struct HttpCommitRequest {
    #[serde(default = "default_branch")]
    pub(super) branch: String,
    #[serde(default)]
    pub(super) message: String,
    #[serde(default)]
    pub(super) actor_id: Option<String>,
    #[serde(default)]
    pub(super) actor_type: Option<ActorType>,
    #[serde(default)]
    pub(super) session_id: Option<String>,
    #[serde(default)]
    pub(super) upsert_nodes: Vec<HttpNodeArg>,
    #[serde(default)]
    pub(super) delete_nodes: Vec<String>,
    #[serde(default)]
    pub(super) upsert_edges: Vec<Edge>,
    #[serde(default)]
    pub(super) delete_edges: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct HttpNodeArg {
    pub(super) id: String,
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

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(super) async fn execute_commit(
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
    let proposing = needs_approval(state, &actor);
    let mut proposal_ids = Vec::new();
    let res = {
        let mut db = state.db.write().await;
        let mutations = if proposing {
            to_proposals(&db, &parsed.branch, mutations, &actor, &ts_rfc3339).map(|nodes| {
                proposal_ids = nodes.iter().map(|n| n.id.clone()).collect();
                nodes.into_iter().map(TxMutation::UpsertNode).collect()
            })
        } else {
            Ok(mutations)
        };
        mutations.and_then(|m| {
            db.commit(&parsed.branch, parsed.message, m)
                .map_err(|e| e.to_string())
        })
    };
    state.embed.wake();
    let op = if proposing { "propose" } else { "commit" };
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;

    match res {
        Ok(commit_id) => {
            let _ = state.audit.log(&AuditRecord {
                ts: ts_rfc3339,
                op: op.to_string(),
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
            if proposing {
                return Ok(json!({
                    "commit_id": commit_id,
                    "branch": parsed.branch,
                    "status": "proposed",
                    "proposal_ids": proposal_ids,
                    "message": "Saved as a proposal. It is not used until the user approves it. Do not submit it again.",
                }));
            }
            Ok(json!({
                "commit_id": commit_id,
                "branch": parsed.branch,
                "node_ids": node_ids,
                "actor_id": actor.actor_id,
                "actor_type": actor.actor_type.as_str(),
            }))
        }
        Err(err_msg) => {
            let _ = state.audit.log(&AuditRecord {
                ts: ts_rfc3339,
                op: op.to_string(),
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

pub(super) async fn handle_commit(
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
pub(super) struct HttpCompactRequest {
    #[serde(default)]
    drop_history: bool,
    #[serde(default)]
    no_backup: bool,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    actor_type: Option<ActorType>,
    #[serde(default)]
    session_id: Option<String>,
}

/// 컴팩션은 파일 전체를 다시 쓰는 쓰기 작업이므로 커밋과 같은 actor 규칙과 감사 로그를 적용한다.
pub(super) async fn handle_compact(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(parsed): Json<HttpCompactRequest>,
) -> Response {
    let started = Instant::now();
    let actor = resolve_actor_context(
        parsed.actor_id.as_deref(),
        parsed.actor_type,
        parsed.session_id.as_deref(),
        &headers,
        None,
        "http",
        true,
        state.allow_anonymous_writes,
    );

    let (actor, outcome) = match actor {
        Ok(actor) => {
            let outcome = {
                let mut db = state.db.write().await;
                run_compact(&mut db, &state.db_path, parsed.drop_history, !parsed.no_backup)
            };
            (actor, outcome)
        }
        Err(err_msg) => (
            ActorContext {
                actor_id: "<missing>".to_string(),
                actor_type: ActorType::Unknown,
                session_id: header_str(&headers, "x-yoondb-session-id").map(ToOwned::to_owned),
                transport: "http".to_string(),
            },
            Err(err_msg),
        ),
    };
    let rejected_actor = actor.actor_id == "<missing>";

    let _ = state.audit.log(&AuditRecord {
        ts: rfc3339_utc_now(),
        op: if parsed.drop_history {
            "compact_drop_history".to_string()
        } else {
            "compact".to_string()
        },
        transport: actor.transport.clone(),
        actor_id: actor.actor_id.clone(),
        actor_type: actor.actor_type,
        session_id: actor.session_id.clone(),
        node_ids: Vec::new(),
        node_count: 0,
        prefix_hash: None,
        status: if outcome.is_ok() { "ok" } else { "error" }.to_string(),
        error: outcome.as_ref().err().cloned(),
        latency_ms: started.elapsed().as_secs_f64() * 1000.0,
    });

    match outcome {
        Ok(mut val) => {
            val["actor_id"] = json!(actor.actor_id);
            (StatusCode::OK, Json(val)).into_response()
        }
        Err(err) => {
            let code = if rejected_actor {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (code, Json(json!({ "error": err }))).into_response()
        }
    }
}
