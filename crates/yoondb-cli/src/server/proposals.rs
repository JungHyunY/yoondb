//! 쓰기 승인: 사람이 아닌 작성자의 쓰기를 제안으로 저장하고, 사람이 승인하거나 거절한다.
//!
//! `actor_type`은 호출자가 스스로 밝히는 값이므로, 사용자라고 밝힌 요청은 `pin` 모듈이 따로 확인한다.

use std::collections::BTreeMap;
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
use yoondb_core::Node;
use yoondb_core::PROPOSAL_ID_PREFIX;
use yoondb_core::Proposal;
use yoondb_core::ProposalOp;
use yoondb_core::TxMutation;
use yoondb_core::YoonDb;
use yoondb_core::is_proposal;
use yoondb_core::rfc3339_utc_now;

use crate::mcp::{AGENT_ADDED, USER_SAID, require_origin};

use super::AppState;
use super::actor::resolve_actor_context;
use super::commit::{default_branch, now_ms};
use super::nodes::node_to_api_json;
use super::pin::unconfirmed_user;

/// MCP로 들어온 쓰기는 작성자를 뭐라고 밝히든 에이전트의 쓰기다.
pub(super) fn needs_approval(state: &AppState, actor: &ActorContext) -> bool {
    state.require_approval
        && !(actor.transport == "http" && actor.actor_type == ActorType::User)
}

/// 활성 항목을 바로 바꾸는 REST 경로에서 막아야 하는 요청이면 이유를 돌려준다.
pub(super) fn direct_change_error(
    state: &AppState,
    actor: &ActorContext,
    id: &str,
) -> Option<(StatusCode, String)> {
    if id.starts_with(PROPOSAL_ID_PREFIX) {
        return Some((
            StatusCode::BAD_REQUEST,
            format!("'{id}' is a proposal: use /v1/proposals/approve or /v1/proposals/reject"),
        ));
    }
    needs_approval(state, actor).then(|| {
        (
            StatusCode::FORBIDDEN,
            "approval is required: propose the change with /v1/commit or ydb_commit_node instead"
                .to_string(),
        )
    })
}

/// 쓰기 요청을 제안 노드로 바꾼다. 같은 작성자가 같은 대상을 다시 제안하면 이전 제안을 대체한다.
pub(super) fn to_proposals(
    db: &YoonDb,
    branch: &str,
    mutations: Vec<TxMutation>,
    actor: &ActorContext,
    ts_rfc3339: &str,
) -> Result<Vec<Node>, String> {
    let current = branch_nodes(db, branch)?;
    let now = now_ms();
    mutations
        .into_iter()
        .map(|m| {
            let proposal = match m {
                TxMutation::UpsertNode(node) if node.id.starts_with(PROPOSAL_ID_PREFIX) => {
                    return Err(format!("ids starting with '{PROPOSAL_ID_PREFIX}' are reserved"));
                }
                TxMutation::UpsertNode(node) => {
                    require_origin(&node)?;
                    let existing = current.get(&node.id);
                    Proposal::upsert(node, existing)
                }
                TxMutation::DeleteNode(id) => match current.get(&id) {
                    Some(node) if !is_proposal(node) => Proposal::delete(node),
                    _ => return Err(format!("node not found: {id}")),
                },
                TxMutation::UpsertEdge(_) | TxMutation::DeleteEdge(_) => {
                    return Err("edges cannot be proposed: commit the nodes without edges".to_string());
                }
            };
            Ok(proposal.into_node(actor, ts_rfc3339, now))
        })
        .collect()
}

fn branch_nodes(db: &YoonDb, branch: &str) -> Result<BTreeMap<String, Node>, String> {
    if branch == "main" && db.branches().is_empty() {
        return Ok(BTreeMap::new());
    }
    db.snapshot_branch(branch)
        .map(|snap| snap.nodes.into_iter().collect())
        .map_err(|e| e.to_string())
}

fn target_changed(proposal: &Proposal, current: Option<&Node>) -> bool {
    current.map(|n| n.updated_at_ms) != proposal.base_updated_at_ms
}

pub(super) async fn handle_list_proposals(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let branch = params.get("branch").map_or("main", String::as_str);
    let nodes = match branch_nodes(&*state.db.read().await, branch) {
        Ok(nodes) => nodes,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response(),
    };
    let mut pending: Vec<(&Node, Proposal)> = nodes
        .values()
        .filter_map(|n| Proposal::from_node(n).map(|p| (n, p)))
        .collect();
    pending.sort_by_key(|(n, _)| std::cmp::Reverse(n.updated_at_ms));
    let items: Vec<Value> = pending
        .into_iter()
        .map(|(node, proposal)| {
            let current = nodes.get(&proposal.target_id);
            let mut item = node_to_api_json(node);
            item["project"] = json!(node.project);
            item["op"] = json!(proposal.op);
            for field in [USER_SAID, AGENT_ADDED] {
                item[field] = json!(proposal.node.as_ref().and_then(|n| n.metadata.get(field)));
            }
            item["target_id"] = json!(proposal.target_id);
            item["target_changed"] = json!(target_changed(&proposal, current));
            item["current"] = json!(current.map(node_to_api_json));
            item
        })
        .collect();
    (StatusCode::OK, Json(items)).into_response()
}

#[derive(Deserialize)]
pub(super) struct ReviewRequest {
    id: String,
    #[serde(default = "default_branch")]
    branch: String,
    /// 제안 이후 대상이 바뀌었어도 승인한다.
    #[serde(default)]
    force: bool,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    actor_type: Option<ActorType>,
    #[serde(default)]
    session_id: Option<String>,
}

pub(super) async fn handle_approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ReviewRequest>,
) -> Response {
    review(state, headers, req, true).await
}

pub(super) async fn handle_reject(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ReviewRequest>,
) -> Response {
    review(state, headers, req, false).await
}

async fn review(state: AppState, headers: HeaderMap, req: ReviewRequest, approve: bool) -> Response {
    let started = Instant::now();
    let op = if approve { "approve" } else { "reject" };
    let ts = rfc3339_utc_now();
    let actor = resolve_actor_context(
        req.actor_id.as_deref(),
        req.actor_type,
        req.session_id.as_deref(),
        &headers,
        None,
        "http",
        true,
        state.allow_anonymous_writes,
    );
    if let Some(denied) = actor.as_ref().ok().and_then(|a| unconfirmed_user(&state, &headers, a)) {
        return denied;
    }
    let (actor, outcome) = match actor {
        Ok(actor) => {
            let outcome = if actor.actor_type == ActorType::User {
                apply_review(&state, &req, &actor, &ts, approve).await
            } else {
                Err((
                    StatusCode::FORBIDDEN,
                    "only actor_type 'user' can review proposals".to_string(),
                ))
            };
            (actor, outcome)
        }
        Err(e) => (
            ActorContext {
                actor_id: "<missing>".to_string(),
                actor_type: ActorType::Unknown,
                session_id: None,
                transport: "http".to_string(),
            },
            Err((StatusCode::BAD_REQUEST, e)),
        ),
    };

    let _ = state.audit.log(&AuditRecord {
        ts,
        op: op.to_string(),
        transport: actor.transport.clone(),
        actor_id: actor.actor_id.clone(),
        actor_type: actor.actor_type,
        session_id: actor.session_id.clone(),
        node_ids: vec![outcome.as_ref().map_or(&req.id, |target| target).clone()],
        node_count: usize::from(outcome.is_ok()),
        prefix_hash: None,
        status: if outcome.is_ok() { "ok" } else { "error" }.to_string(),
        error: outcome.as_ref().err().map(|(_, e)| e.clone()),
        latency_ms: started.elapsed().as_secs_f64() * 1000.0,
    });

    match outcome {
        Ok(target_id) => (
            StatusCode::OK,
            Json(json!({ "id": req.id, "target_id": target_id, "result": op })),
        )
            .into_response(),
        Err((code, e)) => (code, Json(json!({ "error": e }))).into_response(),
    }
}

/// 승인 결과 저장과 제안 제거를 한 커밋으로 처리한다. 대상 ID를 돌려준다.
async fn apply_review(
    state: &AppState,
    req: &ReviewRequest,
    actor: &ActorContext,
    ts: &str,
    approve: bool,
) -> Result<String, (StatusCode, String)> {
    let internal = |e: String| (StatusCode::INTERNAL_SERVER_ERROR, e);
    let mut db = state.db.write().await;
    let mut nodes =
        branch_nodes(&db, &req.branch).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let proposal = nodes
        .get(&req.id)
        .and_then(Proposal::from_node)
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("proposal not found: {}", req.id)))?;
    let target_id = proposal.target_id.clone();
    let mut mutations = vec![TxMutation::DeleteNode(req.id.clone())];

    if approve {
        let current = nodes.remove(&target_id);
        if !req.force && target_changed(&proposal, current.as_ref()) {
            return Err((
                StatusCode::CONFLICT,
                format!("'{target_id}' changed after this proposal was made: review it again, then approve with force"),
            ));
        }
        match (proposal.op, proposal.node) {
            (ProposalOp::Upsert, Some(mut node)) => {
                node.updated_at_ms = now_ms();
                if let Some(meta) = node.metadata.as_object_mut() {
                    meta.insert("approved_by".to_string(), json!(actor.actor_id));
                    meta.insert("approved_at".to_string(), json!(ts));
                }
                mutations.push(TxMutation::UpsertNode(node));
            }
            (ProposalOp::Upsert, None) => {
                return Err(internal(format!("proposal has no content: {}", req.id)));
            }
            (ProposalOp::Delete, _) if current.is_some() => {
                mutations.push(TxMutation::DeleteNode(target_id.clone()));
            }
            (ProposalOp::Delete, _) => {}
        }
    }

    let verb = if approve { "approve" } else { "reject" };
    db.commit(&req.branch, format!("{verb} proposal for {target_id}"), mutations)
        .map_err(|e| internal(e.to_string()))?;
    drop(db);
    state.embed.wake();
    Ok(target_id)
}
