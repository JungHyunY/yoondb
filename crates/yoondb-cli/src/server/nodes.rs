use std::collections::BTreeMap;
use std::collections::HashMap;
use std::time::Instant;

use axum::Json;
use axum::extract::Path as AxumPath;
use axum::extract::Query;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use yoondb_core::ActorType;
use yoondb_core::AuditRecord;
use yoondb_core::EmbedStatus;
use yoondb_core::NODE_STATUS_ACTIVE;
use yoondb_core::NODE_STATUS_ARCHIVED;
use yoondb_core::NODE_STATUS_PROPOSED;
use yoondb_core::Node;
use yoondb_core::NodeStatus;
use yoondb_core::NodeType;
use yoondb_core::TxMutation;
use yoondb_core::effective_node_status;
use yoondb_core::is_node_archived;
use yoondb_core::node_priority;
use yoondb_core::preserve_creation_metadata;
use yoondb_core::rfc3339_utc_now;
use yoondb_core::stamp_archive_metadata;
use yoondb_core::stamp_restore_metadata;

use super::actor::{header_str, resolve_actor_context};
use super::commit::{default_branch, now_ms};
use super::proposals::direct_change_error;
use super::{AppState};

/// 훅은 모든 항목을 봐야 흔한 단어와 작업별 규칙을 바르게 고른다.
pub(crate) const MAX_LISTED: usize = 100_000;

pub(super) fn node_to_api_json(node: &Node) -> Value {
    let kind_str = serde_json::to_value(node.node_type)
        .ok()
        .and_then(|v| v.as_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "note".to_string());
    let status_str = effective_node_status(node);
    let priority = node_priority(node);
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

    let mut raw_meta: BTreeMap<String, String> = BTreeMap::new();
    if let Some(obj) = node.metadata.as_object() {
        for (k, v) in obj {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            raw_meta.insert(k.clone(), s);
        }
    }

    json!({
        "id": node.id,
        "project": node.project,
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
        "archived_by": archived_by,
        "archived_at": archived_at,
        "metadata": raw_meta,
    })
}

/// 글과 분류만. 항목이 많을 때 훅이 빨리 읽게 한다.
fn node_to_brief_json(node: &Node) -> Value {
    json!({
        "id": node.id,
        "project": node.project,
        "kind": node.node_type,
        "title": node.title,
        "content": node.content,
        "tags": node.tags,
    })
}

pub(super) async fn handle_nodes(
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
        NODE_STATUS_ACTIVE | NODE_STATUS_ARCHIVED | NODE_STATUS_PROPOSED | "all"
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("invalid status filter '{status_filter}': expected active, archived, proposed, or all") })),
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
        .min(MAX_LISTED);

    let to_json = if params.get("brief").is_some_and(|v| v == "true") { node_to_brief_json } else { node_to_api_json };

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

    let mut items: Vec<(i64, Node)> = Vec::new();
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
        let priority = node_priority(&node);
        items.push((priority, node));
    }

    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.updated_at_ms.cmp(&a.1.updated_at_ms)).then_with(|| a.1.id.cmp(&b.1.id)));
    let out: Vec<Value> = items.iter().take(limit).map(|(_, node)| to_json(node)).collect();
    (StatusCode::OK, Json(out)).into_response()
}

#[derive(Deserialize)]
pub(super) struct UpdateNodeRequest {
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

pub(super) async fn handle_update_node(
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

    if let Some((code, err_msg)) = direct_change_error(&state, &actor, &id) {
        return (code, Json(json!({ "error": err_msg }))).into_response();
    }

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
    state.embed.wake();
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
pub(super) struct ArchiveRestoreRequest {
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

pub(super) async fn handle_archive_node(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Json(parsed): Json<ArchiveRestoreRequest>,
) -> Response {
    handle_status_transition(state, id, headers, parsed, true).await
}

pub(super) async fn handle_restore_node(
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

    if let Some((code, err_msg)) = direct_change_error(&state, &actor, &id) {
        return (code, Json(json!({ "error": err_msg }))).into_response();
    }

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
    state.embed.wake();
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
