use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Serialize;
use serde_json::json;
use yoondb_core::EdgeType;
use yoondb_core::NODE_STATUS_ACTIVE;
use yoondb_core::Node;
use yoondb_core::Snapshot;
use yoondb_core::effective_node_status;

use super::AppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum LinkKind {
    SupersededBy,
    DependsOn,
    RelatedTo,
    DerivedFrom,
    /// 글에 다른 항목의 id가 나온다.
    Mentions,
    /// 글에 다른 프로젝트의 이름이 나온다. `to`가 프로젝트 이름이다.
    MentionsProject,
}

impl From<EdgeType> for LinkKind {
    fn from(edge: EdgeType) -> Self {
        match edge {
            EdgeType::SupersededBy => Self::SupersededBy,
            EdgeType::DependsOn => Self::DependsOn,
            EdgeType::RelatedTo => Self::RelatedTo,
            EdgeType::DerivedFrom => Self::DerivedFrom,
        }
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Link {
    from: String,
    to: String,
    kind: LinkKind,
}

/// 쓰는 중인 항목 사이의 연결: 저장된 연결과, 글에 이름이 나온 항목과 프로젝트.
fn links_of(snapshot: &Snapshot) -> BTreeSet<Link> {
    let nodes: HashMap<&str, &Node> = snapshot
        .nodes
        .values()
        .filter(|node| effective_node_status(node) == NODE_STATUS_ACTIVE)
        .map(|node| (node.id.as_str(), node))
        .collect();
    let projects: HashSet<&str> = nodes.values().map(|node| node.project.as_str()).filter(|p| !p.is_empty() && *p != "*").collect();
    let spaced: Vec<&str> = projects.iter().copied().filter(|p| !p.chars().all(is_name_char)).collect();
    let link = |from: &str, to: &str, kind| Link { from: from.to_string(), to: to.to_string(), kind };

    let mut links: BTreeSet<Link> = snapshot
        .edges
        .values()
        .filter(|edge| nodes.contains_key(edge.from_node_id.as_str()) && nodes.contains_key(edge.to_node_id.as_str()))
        .map(|edge| link(&edge.from_node_id, &edge.to_node_id, edge.edge_type.into()))
        .collect();
    for node in nodes.values() {
        let text = format!("{}\n{}", node.title, node.content);
        for name in names_in(&text) {
            if name != node.id && nodes.contains_key(name) {
                links.insert(link(&node.id, name, LinkKind::Mentions));
            }
            if name != node.project && projects.contains(name) {
                links.insert(link(&node.id, name, LinkKind::MentionsProject));
            }
        }
        for project in spaced.iter().filter(|p| **p != node.project && text.contains(**p)) {
            links.insert(link(&node.id, project, LinkKind::MentionsProject));
        }
    }
    links
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
}

fn names_in(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c| !is_name_char(c)).map(|word| word.trim_end_matches(['.', '-', '_'])).filter(|word| !word.is_empty())
}

pub(super) async fn handle_links(State(state): State<AppState>) -> Response {
    let snapshot = {
        let db = state.db.read().await;
        if db.branches().is_empty() {
            return (StatusCode::OK, Json(json!([]))).into_response();
        }
        db.snapshot_branch("main")
    };
    match snapshot {
        Ok(snapshot) => (StatusCode::OK, Json(links_of(&snapshot))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e.to_string() }))).into_response(),
    }
}
