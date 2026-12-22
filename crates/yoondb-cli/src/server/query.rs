use std::collections::BTreeMap;
use std::collections::HashMap;
use std::time::Instant;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use yoondb_core::NODE_STATUS_ACTIVE;
use yoondb_core::NODE_STATUS_ARCHIVED;
use yoondb_core::NODE_STATUS_PROPOSED;
use yoondb_core::Node;
use yoondb_core::effective_node_status;

use super::{AppState};
use super::nodes::{node_to_api_json};

#[derive(Deserialize, Default)]
pub(super) struct StructuredQueryRequest {
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    min_priority: Option<i64>,
    #[serde(default)]
    max_priority: Option<i64>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Default, serde::Serialize)]
struct ParsedQueryDsl {
    status: String,
    kinds: Vec<String>,
    tags: Vec<String>,
    tag_groups: Vec<Vec<String>>,
    actor: Option<String>,
    id_pattern: Option<String>,
    min_priority: Option<i64>,
    max_priority: Option<i64>,
    exact_priority: Option<i64>,
    sort: String,
    limit: usize,
    text_terms: Vec<String>,
}

fn split_dsl_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn normalize_kind_alias(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "r" | "rule" | "constraint" => Some("constraint"),
        "x" | "avoid" | "antipattern" => Some("antipattern"),
        "e" | "example" | "exemplar" => Some("exemplar"),
        "c" | "core" | "fact" => Some("fact"),
        "decision" => Some("decision"),
        "artifact" => Some("artifact"),
        "vibe" => Some("vibe"),
        "note" => Some("note"),
        _ => None,
    }
}

fn wildcard_match_ci(pattern: &str, value: &str) -> bool {
    let p = pattern.to_ascii_lowercase();
    let v = value.to_ascii_lowercase();
    if !p.contains('*') {
        return v == p || v.contains(&p);
    }
    let parts: Vec<&str> = p.split('*').collect();
    let mut pos = 0usize;
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            if !v.starts_with(part) {
                return false;
            }
            pos = part.len();
        } else if idx == parts.len() - 1 {
            if !v[pos..].ends_with(part) {
                return false;
            }
            return true;
        } else if let Some(found) = v[pos..].find(part) {
            pos += found + part.len();
        } else {
            return false;
        }
    }
    true
}

fn parse_structured_query(req: &StructuredQueryRequest) -> Result<ParsedQueryDsl, String> {
    let mut out = ParsedQueryDsl {
        status: NODE_STATUS_ACTIVE.to_string(),
        sort: "priority:desc".to_string(),
        limit: 100,
        ..Default::default()
    };

    if let Some(raw) = req.query.as_deref() {
        for tok in split_dsl_tokens(raw) {
            let low = tok.to_ascii_lowercase();
            if let Some(rest) = low.strip_prefix("status:") {
                if !matches!(rest, "active" | "archived" | "proposed" | "all") {
                    return Err(format!("invalid status '{rest}': expected active, archived, proposed, or all"));
                }
                out.status = rest.to_string();
            } else if let Some(rest) = tok.get(5..).filter(|_| low.starts_with("kind:")) {
                for part in rest.split(',').filter(|s| !s.trim().is_empty()) {
                    let norm = normalize_kind_alias(part)
                        .ok_or_else(|| format!("invalid kind alias '{part}'"))?;
                    if !out.kinds.contains(&norm.to_string()) {
                        out.kinds.push(norm.to_string());
                    }
                }
            } else if let Some(rest) = tok.get(4..).filter(|_| low.starts_with("tag:")) {
                let grp: Vec<String> = rest
                    .split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !grp.is_empty() {
                    for g in &grp {
                        if !out.tags.contains(g) {
                            out.tags.push(g.clone());
                        }
                    }
                    out.tag_groups.push(grp);
                }
            } else if let Some(rest) = tok.get(6..).filter(|_| low.starts_with("actor:")) {
                let cleaned = rest.trim();
                if !cleaned.is_empty() {
                    out.actor = Some(cleaned.to_string());
                }
            } else if let Some(rest) = tok.get(3..).filter(|_| low.starts_with("id:")) {
                let cleaned = rest.trim();
                if !cleaned.is_empty() {
                    out.id_pattern = Some(cleaned.to_string());
                }
            } else if let Some(rest) = low.strip_prefix("priority>=") {
                let n: i64 = rest
                    .parse()
                    .map_err(|_| format!("invalid priority>= value '{rest}'"))?;
                out.min_priority = Some(out.min_priority.map_or(n, |cur| cur.max(n)));
            } else if let Some(rest) = low.strip_prefix("priority<=") {
                let n: i64 = rest
                    .parse()
                    .map_err(|_| format!("invalid priority<= value '{rest}'"))?;
                out.max_priority = Some(out.max_priority.map_or(n, |cur| cur.min(n)));
            } else if let Some(rest) = low.strip_prefix("priority>") {
                let n: i64 = rest
                    .parse()
                    .map_err(|_| format!("invalid priority> value '{rest}'"))?;
                let bound = n.saturating_add(1);
                out.min_priority = Some(out.min_priority.map_or(bound, |cur| cur.max(bound)));
            } else if let Some(rest) = low.strip_prefix("priority<") {
                let n: i64 = rest
                    .parse()
                    .map_err(|_| format!("invalid priority< value '{rest}'"))?;
                let bound = n.saturating_sub(1);
                out.max_priority = Some(out.max_priority.map_or(bound, |cur| cur.min(bound)));
            } else if let Some(rest) = low.strip_prefix("priority=") {
                let n: i64 = rest
                    .parse()
                    .map_err(|_| format!("invalid priority= value '{rest}'"))?;
                out.exact_priority = Some(n);
            } else if let Some(rest) = low.strip_prefix("sort:") {
                let mut sp = rest.splitn(2, ':');
                let field = sp.next().unwrap_or("");
                let dir = sp.next().unwrap_or("desc");
                if !matches!(field, "priority" | "updated" | "id" | "kind" | "status") {
                    return Err(format!("invalid sort field '{field}'"));
                }
                if !matches!(dir, "asc" | "desc") {
                    return Err(format!("invalid sort direction '{dir}': expected asc or desc"));
                }
                out.sort = format!("{field}:{dir}");
            } else if let Some(rest) = low.strip_prefix("limit:") {
                let n: usize = rest
                    .parse()
                    .map_err(|_| format!("invalid limit value '{rest}'"))?;
                if n == 0 || n > 500 {
                    return Err(format!("limit must be between 1 and 500 (got {n})"));
                }
                out.limit = n;
            } else {
                out.text_terms.push(low);
            }
        }
    }

    if let Some(st) = req.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let low = st.to_ascii_lowercase();
        if !matches!(low.as_str(), "active" | "archived" | "proposed" | "all") {
            return Err(format!("invalid status '{st}': expected active, archived, proposed, or all"));
        }
        out.status = low;
    }
    if let Some(k) = req.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        for part in k.split(',').filter(|s| !s.trim().is_empty()) {
            let norm = normalize_kind_alias(part)
                .ok_or_else(|| format!("invalid kind alias '{part}'"))?;
            if !out.kinds.contains(&norm.to_string()) {
                out.kinds.push(norm.to_string());
            }
        }
    }
    if let Some(tags) = &req.tags {
        for t in tags {
            let low = t.trim().to_ascii_lowercase();
            if !low.is_empty() {
                if !out.tags.contains(&low) {
                    out.tags.push(low.clone());
                }
                out.tag_groups.push(vec![low]);
            }
        }
    }
    if let Some(actor) = req.actor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        out.actor = Some(actor.to_string());
    }
    if let Some(min_p) = req.min_priority {
        out.min_priority = Some(out.min_priority.map_or(min_p, |cur| cur.max(min_p)));
    }
    if let Some(max_p) = req.max_priority {
        out.max_priority = Some(out.max_priority.map_or(max_p, |cur| cur.min(max_p)));
    }
    if let Some(s) = req.sort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let low = s.to_ascii_lowercase();
        let mut sp = low.splitn(2, ':');
        let field = sp.next().unwrap_or("");
        let dir = sp.next().unwrap_or("desc");
        if !matches!(field, "priority" | "updated" | "id" | "kind" | "status") {
            return Err(format!("invalid sort field '{field}'"));
        }
        if !matches!(dir, "asc" | "desc") {
            return Err(format!("invalid sort direction '{dir}': expected asc or desc"));
        }
        out.sort = format!("{field}:{dir}");
    }
    if let Some(n) = req.limit {
        if n == 0 || n > 500 {
            return Err(format!("limit must be between 1 and 500 (got {n})"));
        }
        out.limit = n;
    }
    Ok(out)
}

pub(super) async fn handle_query(
    State(state): State<AppState>,
    Json(req): Json<StructuredQueryRequest>,
) -> Response {
    let started = Instant::now();
    let parsed = match parse_structured_query(&req) {
        Ok(p) => p,
        Err(msg) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response();
        }
    };
    let branch = req
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("main");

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

    let mut matched: Vec<Node> = Vec::new();
    if let Some(snap) = snap_opt {
        for node in snap.nodes.into_values() {
            let eff_status = effective_node_status(&node);
            if parsed.status != "all" && eff_status != parsed.status.as_str() {
                continue;
            }
            let kind_str = serde_json::to_value(node.node_type)
                .ok()
                .and_then(|v| v.as_str().map(ToOwned::to_owned))
                .unwrap_or_else(|| "note".to_string());
            if !parsed.kinds.is_empty() && !parsed.kinds.contains(&kind_str) {
                continue;
            }
            if !parsed.tag_groups.is_empty() {
                let node_tags_low: Vec<String> = node
                    .tags
                    .iter()
                    .map(|t| t.to_ascii_lowercase())
                    .collect();
                let all_groups_match = parsed
                    .tag_groups
                    .iter()
                    .all(|grp| grp.iter().any(|t| node_tags_low.contains(t)));
                if !all_groups_match {
                    continue;
                }
            }
            if let Some(ref actor_pat) = parsed.actor {
                let a1 = node
                    .metadata
                    .get("actor_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let a2 = node
                    .metadata
                    .get("created_by")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !wildcard_match_ci(actor_pat, a1) && !wildcard_match_ci(actor_pat, a2) {
                    continue;
                }
            }
            if let Some(ref id_pat) = parsed.id_pattern {
                if !wildcard_match_ci(id_pat, &node.id) {
                    continue;
                }
            }
            let prio = node
                .metadata
                .get("priority")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if let Some(eq_p) = parsed.exact_priority {
                if prio != eq_p {
                    continue;
                }
            }
            if let Some(min_p) = parsed.min_priority {
                if prio < min_p {
                    continue;
                }
            }
            if let Some(max_p) = parsed.max_priority {
                if prio > max_p {
                    continue;
                }
            }
            if !parsed.text_terms.is_empty() {
                let ct = node
                    .metadata
                    .get("compact_text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let hay = format!(
                    "{} {} {} {} {}",
                    node.id,
                    node.title,
                    node.content,
                    ct,
                    node.tags.join(" ")
                )
                .to_ascii_lowercase();
                if !parsed.text_terms.iter().all(|term| hay.contains(term)) {
                    continue;
                }
            }
            matched.push(node);
        }
    }

    let mut sp = parsed.sort.splitn(2, ':');
    let sort_field = sp.next().unwrap_or("priority");
    let sort_asc = sp.next().unwrap_or("desc") == "asc";
    matched.sort_by(|a, b| {
        let ord = match sort_field {
            "updated" => {
                let ca = a.metadata.get("committed_at").and_then(|v| v.as_str()).unwrap_or("");
                let cb = b.metadata.get("committed_at").and_then(|v| v.as_str()).unwrap_or("");
                ca.cmp(cb).then_with(|| a.updated_at_ms.cmp(&b.updated_at_ms))
            }
            "id" => a.id.cmp(&b.id),
            "kind" => format!("{:?}", a.node_type).cmp(&format!("{:?}", b.node_type)),
            "status" => effective_node_status(a).cmp(effective_node_status(b)),
            _ => {
                let pa = a.metadata.get("priority").and_then(|v| v.as_i64()).unwrap_or(0);
                let pb = b.metadata.get("priority").and_then(|v| v.as_i64()).unwrap_or(0);
                pa.cmp(&pb)
            }
        };
        let directed = if sort_asc { ord } else { ord.reverse() };
        directed.then_with(|| a.id.cmp(&b.id))
    });

    let total_matched = matched.len();
    let rows: Vec<Value> = matched
        .into_iter()
        .take(parsed.limit)
        .map(|n| node_to_api_json(&n))
        .collect();
    let returned = rows.len();
    let query_ms = (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;

    (
        StatusCode::OK,
        Json(json!({
            "rows": rows,
            "total_matched": total_matched,
            "returned": returned,
            "query_ms": query_ms,
            "parsed": {
                "status": parsed.status,
                "kinds": parsed.kinds,
                "tags": parsed.tags,
                "actor": parsed.actor,
                "sort": parsed.sort,
                "limit": parsed.limit,
                "text_terms": parsed.text_terms,
            }
        })),
    )
        .into_response()
}

pub(super) async fn handle_stats(State(state): State<AppState>) -> Response {
    let db_file = state
        .db_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("memory.ydb")
        .to_string();
    let db_size_bytes = std::fs::metadata(&state.db_path)
        .map(|m| m.len())
        .unwrap_or(0);

    let audit_log_enabled = state.audit.path().is_some();
    let audit_log_size_bytes = state
        .audit
        .path()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    let audit_entry_count = state
        .audit
        .read_recent(10_000, None, None)
        .map(|v| v.len())
        .unwrap_or(0);

    let (branches, snap_opt) = {
        let db = state.db.read().await;
        let mut br: Vec<String> = db.branches().keys().cloned().collect();
        if br.is_empty() {
            br.push("main".to_string());
        }
        let snap = if db.branches().is_empty() {
            None
        } else {
            db.snapshot_branch("main").ok()
        };
        (br, snap)
    };

    let mut total_nodes = 0usize;
    let mut active_nodes = 0usize;
    let mut archived_nodes = 0usize;
    let mut proposed_nodes = 0usize;
    let mut counts_by_kind: BTreeMap<String, usize> = BTreeMap::new();
    let mut actor_counts: HashMap<String, usize> = HashMap::new();

    if let Some(snap) = snap_opt {
        for node in snap.nodes.into_values() {
            total_nodes += 1;
            let eff = effective_node_status(&node);
            if eff == NODE_STATUS_ARCHIVED {
                archived_nodes += 1;
            } else if eff == NODE_STATUS_PROPOSED {
                proposed_nodes += 1;
            } else {
                active_nodes += 1;
                let k = serde_json::to_value(node.node_type)
                    .ok()
                    .and_then(|v| v.as_str().map(ToOwned::to_owned))
                    .unwrap_or_else(|| "note".to_string());
                *counts_by_kind.entry(k).or_insert(0) += 1;
            }
            let aid = node
                .metadata
                .get("actor_id")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            *actor_counts.entry(aid).or_insert(0) += 1;
        }
    }

    let mut counts_by_actor: Vec<(String, usize)> = actor_counts.into_iter().collect();
    counts_by_actor.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let actor_json: Vec<Value> = counts_by_actor
        .into_iter()
        .take(20)
        .map(|(actor_id, count)| json!({ "actor_id": actor_id, "count": count }))
        .collect();

    let schema = json!([
        { "category": "node_kind", "key": "constraint", "alias": "R:", "description": "Must-follow rule always prioritized in context compilation" },
        { "category": "node_kind", "key": "antipattern", "alias": "X:", "description": "Prohibition or known pitfall (subject to max_per_tag diversity cap)" },
        { "category": "node_kind", "key": "exemplar", "alias": "E:", "description": "Few-shot input => output example pair" },
        { "category": "node_kind", "key": "fact", "alias": "C:", "description": "Background fact or core domain context" },
        { "category": "metadata", "key": "status", "alias": "active|archived|proposed", "description": "Archived and proposed nodes are excluded from compile_context by default" },
        { "category": "metadata", "key": "compact_text", "alias": "string", "description": "One-line summary preferred by the compact (en_dense) profile" },
        { "category": "metadata", "key": "priority", "alias": "integer", "description": "Higher values sort first in deterministic prefix ordering" },
        { "category": "metadata", "key": "actor_id", "alias": "string", "description": "Identifier of the agent, model, or user that last modified the node" },
        { "category": "metadata", "key": "actor_type", "alias": "enum", "description": "agent | model | user | service | unknown" },
        { "category": "metadata", "key": "committed_at", "alias": "RFC 3339", "description": "UTC timestamp of the latest revision" },
        { "category": "metadata", "key": "created_by", "alias": "string", "description": "Original creator preserved across updates and archive/restore" },
        { "category": "metadata", "key": "created_at", "alias": "RFC 3339", "description": "Original creation timestamp preserved across updates" },
        { "category": "metadata", "key": "archived_by", "alias": "string", "description": "Actor that archived the node (removed on restore)" },
        { "category": "metadata", "key": "archived_at", "alias": "RFC 3339", "description": "UTC timestamp when archived (removed on restore)" }
    ]);

    (
        StatusCode::OK,
        Json(json!({
            "db_file": db_file,
            "db_size_bytes": db_size_bytes,
            "audit_log_enabled": audit_log_enabled,
            "audit_log_size_bytes": audit_log_size_bytes,
            "audit_entry_count": audit_entry_count,
            "branch": "main",
            "branches": branches,
            "total_nodes": total_nodes,
            "active_nodes": active_nodes,
            "archived_nodes": archived_nodes,
            "proposed_nodes": proposed_nodes,
            "counts_by_kind": counts_by_kind,
            "counts_by_actor": actor_json,
            "schema": schema,
        })),
    )
        .into_response()
}
