use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde_json::Value;
use serde_json::json;
use yoondb_core::ActorContext;
use yoondb_core::ActorType;
use yoondb_core::AuditRecord;
use yoondb_core::QueryIr;
use yoondb_core::render_diff_capsule;
use yoondb_core::render_snapshot_capsule;
use yoondb_core::rfc3339_utc_now;

use crate::mcp::tool_definitions;
use crate::recall::{RecallArgs, recall};

use super::actor::{header_str, resolve_actor_context};
use super::commit::{HttpCommitRequest, execute_commit};
use super::compile::{HttpCompileRequest, execute_compile};
use super::embedding::embed_query;
use super::{AppState, MAX_MCP_SESSIONS, McpSessionEntry};

const MCP_SESSION_HEADER: &str = "mcp-session-id";
static MCP_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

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

pub(super) async fn handle_mcp_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Some(sid) = header_str(&headers, MCP_SESSION_HEADER) {
        let mut guard = state.mcp_sessions.write().await;
        guard.remove(sid);
    }
    StatusCode::NO_CONTENT.into_response()
}

pub(super) async fn handle_mcp(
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
            let semantic_text = args
                .get("semantic_text")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(ToOwned::to_owned);
            let mut ir: QueryIr = serde_json::from_value(args)
                .map_err(|e| (Some(-32602), format!("invalid arguments: {e}")))?;
            if let Some(text) = semantic_text.filter(|_| ir.semantic_vector.is_none()) {
                match embed_query(state, &text).await {
                    Some((model_id, vector)) => {
                        ir.semantic_vector = Some(vector);
                        ir.model_id = Some(model_id);
                    }
                    // 임베딩할 수 없으면 질문을 무시하지 않고 단어로 찾는다.
                    None if ir.lexical.is_none() => ir.lexical = Some(text),
                    None => {}
                }
            }
            let db = state.db.read().await;
            let hits = db.query(&ir).map_err(|e| (None, e.to_string()))?;
            serde_json::to_string_pretty(&hits).map_err(|e| (None, e.to_string()))
        }
        "recall" => {
            let parsed: RecallArgs = serde_json::from_value(args)
                .map_err(|e| (Some(-32602), format!("invalid arguments: {e}")))?;
            parsed.validate().map_err(|e| (None, e))?;
            let embedded = embed_query(state, &parsed.query).await;
            let found = {
                let db = state.db.read().await;
                recall(&db, &parsed, embedded)
            }
            .map_err(|e| (None, e))?;
            let actor = resolve_actor_context(
                None, None, None, headers, mcp_client_info, "mcp-http", false, true,
            )
            .map_err(|e| (None, e))?;
            let _ = state.audit.log(&AuditRecord {
                ts: rfc3339_utc_now(),
                op: "recall".to_string(),
                transport: actor.transport,
                actor_id: actor.actor_id,
                actor_type: actor.actor_type,
                session_id: actor.session_id,
                node_count: found.node_ids.len(),
                node_ids: found.node_ids,
                prefix_hash: None,
                status: "ok".to_string(),
                error: None,
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
            });
            Ok(found.text)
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
