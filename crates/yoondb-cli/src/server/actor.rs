use std::str::FromStr;

use axum::http::HeaderMap;
use yoondb_core::ActorContext;
use yoondb_core::ActorType;

pub const MISSING_ACTOR_ID_MSG: &str =
    "actor_id is required for write operations (pass body.actor_id, X-YoonDB-Actor-Id header, or MCP clientInfo)";

pub(super) fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn resolve_actor_context(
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
